use super::*;

mod acp;
pub use acp::{runtime_acp_write_key, set_runtime_acp_json_key};

#[derive(Debug, Clone, Serialize)]
pub struct ConfigSchemaEntry {
    pub key: &'static str,
    pub kind: &'static str,
    pub description: &'static str,
    pub default: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_values: Vec<&'static str>,
}

fn ensure_decision_local_onnx(config: &mut HolonConfigFile) -> &mut DecisionLocalOnnxConfigFile {
    config
        .decision
        .local_onnx
        .get_or_insert_with(DecisionLocalOnnxConfigFile::default)
}

fn ensure_decision_tools(config: &mut HolonConfigFile) -> &mut DecisionToolsConfigFile {
    config
        .decision
        .tools
        .get_or_insert_with(DecisionToolsConfigFile::default)
}

fn clear_decision_tools_field<F>(config: &mut HolonConfigFile, clear: F)
where
    F: FnOnce(&mut DecisionToolsConfigFile),
{
    if let Some(tools) = config.decision.tools.as_mut() {
        clear(tools);
        if tools.is_empty() {
            config.decision.tools = None;
        }
    }
}

fn clear_decision_local_onnx_field<F>(config: &mut HolonConfigFile, clear: F)
where
    F: FnOnce(&mut DecisionLocalOnnxConfigFile),
{
    if let Some(local_onnx) = config.decision.local_onnx.as_mut() {
        clear(local_onnx);
        if local_onnx.is_empty() {
            config.decision.local_onnx = None;
        }
    }
}

fn parse_optional_session_ttl(key: &str, raw_value: &str) -> Result<Option<u64>> {
    let value = raw_value.trim();
    if value.eq_ignore_ascii_case("null") || value == "0" {
        return Ok(None);
    }
    value
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0)
        .map(Some)
        .ok_or_else(|| anyhow!("{key} expects a positive integer or null"))
}

pub fn config_schema() -> Vec<ConfigSchemaEntry> {
    vec![
        ConfigSchemaEntry {
            key: "runtime.timezone",
            kind: "string",
            description: "Default IANA timezone for runtime clock samples.",
            default: json!("UTC"),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "tailscale_serve_desired_enabled",
            kind: "boolean",
            description: "Desired Tailscale Serve state; changing this setting alone does not change the external Serve rule.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "auth.mode",
            kind: "string",
            description: "Authentication mode. Changes are persisted and require restart.",
            default: json!("local"),
            allowed_values: vec!["local", "oidc"],
        },
        ConfigSchemaEntry {
            key: "auth",
            kind: "object",
            description: "Whole auth section, written atomically via `holon config set auth --file <path>` (or an equivalent JSON value): the complete section is validated before it replaces the persisted auth, so the config never passes through an invalid local/oidc combination.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "auth.oidc.issuer_url",
            kind: "string",
            description: "OIDC issuer URL.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "auth.oidc.client_id",
            kind: "string",
            description: "OIDC client identifier.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "auth.oidc.client_secret_env",
            kind: "string",
            description: "Environment variable containing the OIDC client secret.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "auth.oidc.redirect_uri",
            kind: "string",
            description: "OIDC callback redirect URI.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "auth.session.absolute_ttl_seconds",
            kind: "positive_integer_or_null",
            description: "Absolute authentication session lifetime in seconds; null means unlimited.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "auth.session.idle_ttl_seconds",
            kind: "positive_integer",
            description: "Idle authentication session lifetime in seconds.",
            default: json!(SessionPolicy::default().idle_ttl_seconds),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "api.cors.enabled",
            kind: "boolean",
            description: "Enable CORS responses on the HTTP/control API. Enabled by default for localhost/loopback browser origins.",
            default: json!(true),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "api.cors.allowed_origins",
            kind: "string_list",
            description: "Additional browser origins for HTTP/control API CORS. Localhost/loopback origins are allowed by default; wildcard is rejected when credentials are enabled.",
            default: json!([]),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "api.cors.allowed_methods",
            kind: "string_list",
            description: "HTTP methods allowed by CORS preflight responses.",
            default: json!(default_api_cors_allowed_methods()),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "api.cors.allowed_headers",
            kind: "string_list",
            description: "HTTP request headers allowed by CORS preflight responses.",
            default: json!(default_api_cors_allowed_headers()),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "api.cors.allow_credentials",
            kind: "boolean",
            description: "Allow credentialed browser CORS requests. Cannot be combined with wildcard origins.",
            default: json!(false),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "api.cors.max_age_seconds",
            kind: "positive_integer",
            description: "Seconds browsers may cache successful CORS preflight responses.",
            default: json!(600),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "api.csrf.trusted_origins",
            kind: "string_list",
            description: "Exact HTTP origins that enable and restrict cookie-authenticated unsafe requests. An empty list disables the Origin guard; same-origin requests are always trusted; wildcard is not allowed.",
            default: json!([]),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "api.prompt.attachment_max_bytes",
            kind: "positive_integer",
            description: "Maximum decoded bytes per prompt image or file attachment. The HTTP request limit is max(32 MiB, twice this value), including Base64 and JSON. Applies to new requests after runtime config reload.",
            default: json!(DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "api.projection.max_leaders",
            kind: "positive_integer",
            description: "Maximum concurrent projection builds in the HTTP API projection gate. Additional distinct keys receive 429 projection_busy until a leader frees up.",
            default: json!(DEFAULT_API_PROJECTION_MAX_LEADERS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "api.projection.cache_ttl_ms",
            kind: "positive_integer",
            description: "Milliseconds a finished projection build is cached and served without rebuilding.",
            default: json!(DEFAULT_API_PROJECTION_CACHE_TTL_MS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "local_apps.max_asset_bytes",
            kind: "positive_integer",
            description: "Daemon-wide maximum bytes per Local App static asset. Defaults to 64 MiB; Apps cannot override it. Persisted updates apply to new requests after the existing config reload completes, or after daemon restart.",
            default: json!(DEFAULT_LOCAL_APP_MAX_ASSET_BYTES),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "local_apps.csp",
            kind: "string",
            description: "Daemon-wide complete Content-Security-Policy header for Local Apps. Unset means no platform App CSP header; Apps cannot override it. Persisted updates apply to new requests after the existing config reload completes, or after daemon restart.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.route_options",
            kind: "object",
            description: "Request options keyed by exact canonical provider@endpoint/model route. Options never propagate to other fallback candidates.",
            default: json!({}),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.default",
            kind: "model_route_ref",
            description: "Explicit default provider@endpoint/model route ref. Legacy provider/model input remains accepted. When unset, the runtime derives one from authenticated providers.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.fallbacks",
            kind: "model_route_ref_list_or_auto",
            description:
                "Ordered fallback provider@endpoint/model route refs; entries may also be the auto marker. Legacy provider/model input remains accepted. Unset or empty defaults to auto, which expands to one preferred route per authenticated provider. The provider chain is the primary (agent override or model.default) followed by these fallbacks; model.default never joins the chain as an implicit fallback.",
            default: Value::Null,
            allowed_values: vec!["auto"],
        },
        ConfigSchemaEntry {
            key: "vision.default",
            kind: "model_route_ref_or_auto",
            description:
                "Explicit provider@endpoint/model route ref for ViewImage visual observation generation. Legacy provider/model input remains accepted. Null, unset, or the legacy auto alias lets ViewImage auto-discover an authenticated image-capable provider and keeps model.fallbacks only as a compatibility candidate source.",
            default: Value::Null,
            allowed_values: vec!["auto"],
        },
        ConfigSchemaEntry {
            key: "image_generation.default",
            kind: "model_route_ref_or_auto",
            description:
                "Provider@endpoint/model route ref for GenerateImage. Legacy provider/model input and the legacy auto alias remain accepted. Null or unset selects the first configured turn model that supports image_generation.",
            default: Value::Null,
            allowed_values: vec!["auto"],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.transport",
            kind: "enum",
            description: "Legacy shortcut for providers.<id>.endpoints.default.transport.",
            default: Value::Null,
            allowed_values: vec![
                "openai_codex_responses",
                "openai_responses",
                "openai_chat_completions",
                "anthropic_messages",
                "gemini_generate_content",
                "ai_evaluation_model",
            ],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.base_url",
            kind: "string",
            description: "Legacy shortcut for providers.<id>.endpoints.default.base_url.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.discovery.kind",
            kind: "enum",
            description: "Provider-level model discovery default for every endpoint. `disabled` opts out of the transport default discovery instead of falling back to it.",
            default: Value::Null,
            allowed_values: vec!["openai_models", "disabled"],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.discovery.path",
            kind: "string",
            description: "Model list path for discovery kind openai_models, relative to the effective endpoint base_url (for example /models or /v1/models). Absolute URLs, query templates and request bodies are rejected. Setting it creates the discovery entry; unsetting either discovery key removes it.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.discovery.decoder",
            kind: "enum",
            description: "Optional decoder for discovery kind openai_models. Omit to keep the historical OpenAI-compatible decoder; `magpie` selects the Magpie payload mapping. `ollama` is not configurable here.",
            default: Value::Null,
            allowed_values: ModelDiscoveryDecoder::CONFIG_ALLOWED
                .iter()
                .copied()
                .map(ModelDiscoveryDecoder::as_str)
                .collect(),
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.discovery.kind",
            kind: "enum",
            description: "Endpoint-level discovery override. Wins over the provider-level default.",
            default: Value::Null,
            allowed_values: vec!["openai_models", "disabled"],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.discovery.path",
            kind: "string",
            description: "Endpoint-level model list path relative to this endpoint base_url.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.discovery.decoder",
            kind: "enum",
            description: "Endpoint-level optional decoder override. Omit to inherit the provider-level discovery decoder.",
            default: Value::Null,
            allowed_values: ModelDiscoveryDecoder::CONFIG_ALLOWED
                .iter()
                .copied()
                .map(ModelDiscoveryDecoder::as_str)
                .collect(),
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.transport",
            kind: "enum",
            description: "Model provider transport for a named endpoint. The default endpoint is also addressable through providers.<id>.transport.",
            default: Value::Null,
            allowed_values: vec![
                "openai_codex_responses",
                "openai_responses",
                "openai_chat_completions",
                "anthropic_messages",
                "gemini_generate_content",
                "ai_evaluation_model",
            ],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.base_url",
            kind: "string",
            description: "Model provider API base URL for a named endpoint. The default endpoint is also addressable through providers.<id>.base_url.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.auth.source",
            kind: "enum",
            description: "Credential source for a named provider endpoint.",
            default: Value::Null,
            allowed_values: vec![
                "env",
                "external_cli",
                "credential_profile",
                "credential_process",
                "none",
            ],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.auth.kind",
            kind: "enum",
            description: "Credential material kind for a named provider endpoint.",
            default: Value::Null,
            allowed_values: vec![
                "api_key",
                "bearer_token",
                "oauth",
                "session_token",
                "aws_sdk",
                "none",
            ],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.auth.env",
            kind: "string",
            description: "Environment variable name used when endpoint auth.source=env.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.auth.profile",
            kind: "string",
            description: "Credential profile id used when endpoint auth.source=credential_profile.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.auth.external",
            kind: "string",
            description: "External credential provider id used when endpoint auth.source=external_cli.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.endpoints.<endpoint_id>.auth.client_id",
            kind: "string",
            description: "OAuth client id used when endpoint auth.kind=oauth requires a user-owned OAuth app (github-copilot).",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.plans.<plan_id>.endpoint",
            kind: "provider_endpoint_ref",
            description: "Named provider plan endpoint route. This is persisted routing metadata; legacy provider/model refs remain supported.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.auth.source",
            kind: "enum",
            description: "Credential source for the provider account/profile.",
            default: Value::Null,
            allowed_values: vec![
                "env",
                "external_cli",
                "credential_profile",
                "credential_process",
                "none",
            ],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.auth.kind",
            kind: "enum",
            description: "Credential material kind for the provider account/profile.",
            default: Value::Null,
            allowed_values: vec![
                "api_key",
                "bearer_token",
                "oauth",
                "session_token",
                "aws_sdk",
                "none",
            ],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.auth.env",
            kind: "string",
            description: "Environment variable name used when auth.source=env.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.auth.profile",
            kind: "string",
            description: "Credential profile id used when auth.source=credential_profile.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.auth.external",
            kind: "string",
            description: "External credential provider id used when auth.source=external_cli.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.auth.client_id",
            kind: "string",
            description: "OAuth client id used when auth.kind=oauth requires a user-owned OAuth app (github-copilot).",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "providers.<id>.cache_capabilities.cache_control",
            kind: "boolean",
            description: "Whether the Anthropic-compatible endpoint honors explicit cache_control breakpoints. Implicit-cache endpoints (deepseek, bigmodel) default to false and skip Claude-Code cache mimicry.",
            default: json!(true),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "models.catalog",
            kind: "json_object",
            description: "Per-model runtime metadata and policy keyed by provider/model ref.",
            default: json!({}),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "models.routes",
            kind: "json_object",
            description: "Exact provider@endpoint/model cache policy overrides. Missing or null cache_control inherits; setting this object replaces all route entries.",
            default: json!({}),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.unknown_fallback",
            kind: "json_object",
            description: "Explicit runtime policy fallback used for unknown models.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.unknown_fallback.context_window_tokens",
            kind: "positive_integer",
            description: "Optional fallback context window for unknown models.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.unknown_fallback.effective_context_window_percent",
            kind: "percentage_integer",
            description: "Optional usable-context percent for unknown-model fallback.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.unknown_fallback.prompt_budget_estimated_tokens",
            kind: "positive_integer",
            description: "Fallback prompt budget used when model metadata is unknown.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.unknown_fallback.compaction_trigger_estimated_tokens",
            kind: "positive_integer",
            description: "Fallback compaction trigger used when model metadata is unknown.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.unknown_fallback.compaction_keep_recent_estimated_tokens",
            kind: "positive_integer",
            description: "Fallback uncompacted recent-context budget for unknown models.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "model.unknown_fallback.runtime_max_output_tokens",
            kind: "positive_integer",
            description: "Fallback max output token budget for unknown models.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.max_output_tokens",
            kind: "positive_integer",
            description: "Default max output token budget for providers.",
            default: json!(8192),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.default_tool_output_tokens",
            kind: "positive_integer",
            description: "Default model-visible output token budget for local command tools.",
            default: json!(DEFAULT_TOOL_OUTPUT_TOKENS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.max_tool_output_tokens",
            kind: "positive_integer",
            description: "Upper model-visible output token budget for local command tools.",
            default: json!(MAX_TOOL_OUTPUT_TOKENS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.command_task_output_retention_bytes",
            kind: "positive_integer",
            description: "Maximum combined bytes retained on disk for one command task.",
            default: json!(
                CommandTaskOutputPolicy::default().retention_bytes
            ),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.command_task_output_quota_bytes",
            kind: "positive_integer",
            description: "Maximum bytes a command task may emit before it is terminated.",
            default: json!(
                CommandTaskOutputPolicy::default().execution_quota_bytes
            ),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.command_task_min_free_disk_bytes",
            kind: "nonnegative_integer",
            description: "Legacy free-space waterline. Accepted only as a compatibility input for runtime.daemon_disk_warn_free_bytes; it no longer limits command output.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.command_task_min_free_disk_percent",
            kind: "nonnegative_integer",
            description: "Legacy free-space percentage waterline. Accepted only as a compatibility input for runtime.daemon_disk_warn_free_percent; it no longer limits command output.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.inbox_acked_retention_secs",
            kind: "positive_integer",
            description: "Seconds to retain inbox entries after acknowledgement.",
            default: json!(DEFAULT_INBOX_ACKED_RETENTION_SECS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.inbox_prune_interval_secs",
            kind: "nonnegative_integer",
            description: "Seconds between daemon inbox cleanup cycles. Zero disables cleanup.",
            default: json!(DEFAULT_INBOX_PRUNE_INTERVAL_SECS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.daemon_disk_monitor_enabled",
            kind: "boolean",
            description: "Sample free space for the runtime state and command output filesystems in the daemon health loop.",
            default: json!(DEFAULT_DAEMON_DISK_MONITOR_ENABLED),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.daemon_disk_monitor_interval_secs",
            kind: "positive_integer",
            description: "Seconds between daemon disk monitor sampling cycles.",
            default: json!(DEFAULT_DAEMON_DISK_MONITOR_INTERVAL_SECS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.daemon_disk_warn_free_bytes",
            kind: "nonnegative_integer",
            description: "Low-space warning threshold in free bytes. Zero disables this component. An explicit value wins over the legacy runtime.command_task_min_free_disk_bytes key.",
            default: json!(DEFAULT_DAEMON_DISK_WARN_FREE_BYTES),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.daemon_disk_warn_free_percent",
            kind: "percentage_integer",
            description: "Low-space warning threshold as a percentage of filesystem size (0-100). Zero disables this component and wins over the legacy runtime.command_task_min_free_disk_percent key.",
            default: json!(DEFAULT_DAEMON_DISK_WARN_FREE_PERCENT),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.inbox_max_payload_bytes",
            kind: "positive_integer",
            description: "Maximum payload in bytes for built-in inbox webhooks and inbox store writes (1 through min(usize::MAX, i64::MAX)); applies after daemon restart.",
            default: json!(512 * 1024),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.prompt_budget_estimated_tokens",
            kind: "positive_integer",
            description: "Estimated token budget for one assembled context projection.",
            default: json!(4096),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.compaction_trigger_estimated_tokens",
            kind: "positive_integer",
            description: "Estimated visible-token threshold that triggers legacy message compaction fallback.",
            default: json!(2048),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.compaction_keep_recent_estimated_tokens",
            kind: "positive_integer",
            description: "Estimated visible-token budget kept un-compacted in the legacy message fallback.",
            default: json!(768),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.recent_episode_candidates",
            kind: "positive_integer",
            description: "Number of archived episodes considered for relevance ranking during prompt assembly.",
            default: json!(12),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.max_relevant_episodes",
            kind: "positive_integer",
            description: "Maximum number of archived episodes rendered into prompt context.",
            default: json!(3),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.disable_provider_fallback",
            kind: "boolean",
            description: "Disable provider/model fallback and require deterministic single-provider execution.",
            default: json!(false),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "runtime.db_readers.ordinary_max_connections",
            kind: "positive_integer",
            description: "Ordinary reader limit shared across Agents in one Host. Both reader limits must total at most 64. Connections grow on demand; changes require daemon restart.",
            default: json!(DEFAULT_ORDINARY_MAX_CONNECTIONS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.db_readers.preparation_max_connections",
            kind: "positive_integer",
            description: "Reserved preparation reader limit shared across Agents in one Host (defaults to 8; falls back to legacy 4 when omitted alongside ordinary_max_connections in 57..=60). Both reader limits must total at most 64. Connections grow on demand; changes require daemon restart.",
            default: json!(DEFAULT_PREPARATION_MAX_CONNECTIONS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.state_memory.history_per_agent_bytes", kind: "positive_integer",
            description: "Historical allocation budget per Agent; does not cap current facts, pending bodies, pins or RSS. Changes take effect when the next Host is constructed.",
            default: json!(33554432), allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.state_memory.history_host_bytes", kind: "positive_integer",
            description: "Host historical allocation budget with shared allocations counted once; not a total RSS limit. Changes take effect when the next Host is constructed.",
            default: json!(536870912), allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.state_memory.pending_per_agent_count", kind: "positive_integer",
            description: "Maximum accepted or pre-reserved pending inputs per Agent incarnation. Changes take effect when the next Host is constructed.",
            default: json!(1024), allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.state_memory.pending_per_agent_bytes", kind: "positive_integer",
            description: "Maximum accepted or pre-reserved pending body bytes per Agent incarnation. Changes take effect when the next Host is constructed.",
            default: json!(33554432), allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.state_memory.pending_host_bytes", kind: "positive_integer",
            description: "Host maximum accepted or pre-reserved pending body bytes. Changes take effect when the next Host is constructed.",
            default: json!(268435456), allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.state_memory.record_limit", kind: "positive_integer",
            description: "Maximum prepared input/evidence closure records. Changes take effect when the next Host is constructed.",
            default: json!(65536), allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.reclamation.idle_retirement_enabled", kind: "boolean",
            description: "Enable safe idle exit of supervised ephemeral runtimes. Identity and history remain retained.",
            default: json!(false), allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "runtime.reclamation.idle_grace_seconds", kind: "positive_integer",
            description: "Observed idle grace in seconds before safe idle runtime retirement (independent of subagent cleanup reminders). Does not expire identities.",
            default: json!(600), allowed_values: Vec::new(),
        },
        ConfigSchemaEntry {
            key: "runtime.reclamation.reminders_enabled", kind: "boolean",
            description: "Enable bounded daily-scanned internal reminders for supervised children continuously idle for at least 7 days (weekly repeat per child, at most one batch per parent per day). Enabled by default; set false to opt out.",
            default: json!(true), allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.enabled",
            kind: "boolean",
            description: "Enable bounded runtime SQLite retention. Disabled unless explicitly configured.",
            default: json!(false),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.audit_events_days",
            kind: "positive_integer",
            description: "Age window in days for audit event retention.",
            default: json!(DEFAULT_AUDIT_EVENTS_DAYS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.transcript_entries_days",
            kind: "positive_integer",
            description: "Age window in days for transcript entry retention.",
            default: json!(DEFAULT_TRANSCRIPT_ENTRIES_DAYS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.tool_executions_days",
            kind: "positive_integer",
            description: "Age window in days for tool execution retention.",
            default: json!(DEFAULT_TOOL_EXECUTIONS_DAYS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.audit_events_min_rows_per_scope",
            kind: "positive_integer",
            description: "Minimum audit event rows retained independently for each agent or host scope.",
            default: json!(DEFAULT_AUDIT_EVENTS_MIN_ROWS_PER_SCOPE),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.transcript_entries_min_rows",
            kind: "positive_integer",
            description: "Minimum transcript rows retained globally.",
            default: json!(DEFAULT_TRANSCRIPT_ENTRIES_MIN_ROWS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.tool_executions_min_rows",
            kind: "positive_integer",
            description: "Minimum tool execution rows retained globally.",
            default: json!(DEFAULT_TOOL_EXECUTIONS_MIN_ROWS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.usage_attempts_days",
            kind: "positive_integer",
            description: "Age window in days for the attempt-level usage ledger. Independent of the trace retention window.",
            default: json!(DEFAULT_USAGE_ATTEMPTS_DAYS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.usage_attempts_min_rows",
            kind: "positive_integer",
            description: "Minimum usage attempt rows retained globally.",
            default: json!(DEFAULT_USAGE_ATTEMPTS_MIN_ROWS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.interval_hours",
            kind: "positive_integer",
            description: "Hours between daemon retention passes while retention is enabled.",
            default: json!(DEFAULT_RETENTION_INTERVAL_HOURS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.retention.incremental_vacuum_pages",
            kind: "positive_integer",
            description: "Maximum pages requested from SQLite incremental vacuum after a retention pass.",
            default: json!(DEFAULT_INCREMENTAL_VACUUM_PAGES),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.enabled",
            kind: "boolean",
            description: "Enable the optional Decision provider integration. Disabled by default.",
            default: json!(false),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "decision.model",
            kind: "string",
            description: "Shared provider model route used by Decision; the selected model must explicitly advertise Decision capability and may choose an OpenAI-compatible, OpenAI Decisions, Cloudflare Clef, or Jev protocol.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.local_onnx.enabled",
            kind: "boolean",
            description: "Enable the local ONNX Decision provider. Disabled by default.",
            default: json!(false),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "decision.local_onnx.preset",
            default: json!("jev-selector-q4f16"),
            kind: "string",
            description: "Managed local-onnx model preset.",
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.local_onnx.model_dir",
            kind: "string",
            description: "Local filesystem directory containing the local-onnx model assets.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.local_onnx.variant",
            kind: "string",
            description: "Local-onnx model variant label.",
            default: json!("q4f16"),
            allowed_values: vec!["fp32", "fp16", "q4", "q4f16"],
        },
        ConfigSchemaEntry {
            key: "decision.local_onnx.num_threads",
            kind: "positive_integer",
            description: "Local-onnx intra-session CPU thread count.",
            default: json!(1),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.local_onnx.checksum",
            kind: "string",
            description: "Optional sha256 checksum for the local-onnx model graph.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.timeout_ms",
            kind: "positive_integer",
            description: "Decision provider deadline in milliseconds.",
            default: json!(1500),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.max_tokens",
            kind: "positive_integer",
            description: "Optional maximum output token count for Decision responses.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.concurrency",
            kind: "positive_integer",
            description: "Maximum concurrent Decision provider requests.",
            default: json!(4),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.queue_capacity",
            kind: "positive_integer",
            description: "Maximum queued Decision provider requests.",
            default: json!(32),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.tools.enabled",
            kind: "boolean",
            description: "Expose the advisory Decision tool to the agent loop. Disabled by default.",
            default: json!(false),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "decision.tools.max_calls_per_turn",
            kind: "positive_integer",
            description: "Optional maximum advisory Decision tool calls allowed in one turn. Unset means unlimited.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.tools.timeout_ms",
            kind: "positive_integer",
            description: "Advisory Decision tool timeout in milliseconds.",
            default: json!(1500),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "decision.tools.min_confidence",
            kind: "number",
            description: "Minimum confidence required for a non-abstain advisory result.",
            default: json!(0.0),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "tui.alternate_screen",
            kind: "enum",
            description: "Whether the TUI uses the terminal alternate screen buffer.",
            default: json!("auto"),
            allowed_values: vec!["auto", "always", "never"],
        },
        ConfigSchemaEntry {
            key: "web.fetch.enabled",
            kind: "boolean",
            description: "Enable the runtime-native WebFetch tool.",
            default: json!(true),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "web.fetch.max_chars",
            kind: "positive_integer",
            description: "Maximum model-visible characters returned by WebFetch.",
            default: json!(WebFetchConfig::default().max_chars),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.fetch.max_response_bytes",
            kind: "positive_integer",
            description: "Maximum response bytes read by WebFetch before truncation.",
            default: json!(WebFetchConfig::default().max_response_bytes),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.fetch.timeout_seconds",
            kind: "positive_integer",
            description: "Per-request timeout for WebFetch and managed WebSearch providers.",
            default: json!(WebFetchConfig::default().timeout_seconds),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.fetch.max_redirects",
            kind: "positive_integer",
            description: "Maximum redirect hops followed by WebFetch.",
            default: json!(WebFetchConfig::default().max_redirects),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.fetch.allowed_hosts",
            kind: "string_list",
            description: "Hosts or host:port entries allowed by WebFetch, including explicit dev loopback exceptions.",
            default: json!([]),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.fetch.denied_hosts",
            kind: "string_list",
            description: "Hosts or host:port entries blocked by WebFetch.",
            default: json!([]),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.search.enabled",
            kind: "boolean",
            description: "Enable the WebSearch provider-routed tool.",
            default: json!(true),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "web.search.builtin_provider.enabled",
            kind: "boolean",
            description: "Enable provider-declared builtin web search by default when the active model provider supports it.",
            default: json!(true),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "web.search.provider",
            kind: "string",
            description: "Default WebSearch provider id, or auto for configured routing policy.",
            default: json!("auto"),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.search.native_default",
            kind: "provider_id_or_auto",
            description:
                "Explicit override for derived native WebSearch providers: auto (default) derives one standalone native entry per authenticated model provider with a dispatchable native search capability, off disables derivation, and a concrete model provider id derives only that provider. Derived entries use the model catalog preferred route, stay out of the auto chain, and lose to explicit web.providers entries with the same id.",
            default: Value::Null,
            allowed_values: vec!["auto", "off"],
        },
        ConfigSchemaEntry {
            key: "web.search.mode",
            kind: "enum",
            description: "WebSearch routing mode: single, fallback, or aggregate.",
            default: json!("fallback"),
            allowed_values: vec!["single", "fallback", "aggregate"],
        },
        ConfigSchemaEntry {
            key: "web.search.providers",
            kind: "string_list",
            description: "Explicit WebSearch provider attempt order for auto fallback or aggregate mode.",
            default: json!([]),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.search.max_results",
            kind: "positive_integer",
            description: "Maximum number of WebSearch results returned to the model.",
            default: json!(WebSearchConfig::default().max_results),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.search.max_provider_attempts",
            kind: "positive_integer",
            description: "Maximum WebSearch providers attempted for fallback or aggregate routing.",
            default: json!(WebSearchConfig::default().max_provider_attempts),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "x_search.enabled",
            kind: "boolean",
            description: "Enable XSearch when the xAI provider has a configured credential.",
            default: json!(true),
            allowed_values: vec!["true", "false"],
        },
        ConfigSchemaEntry {
            key: "x_search.model",
            kind: "model_ref",
            description: "Optional xAI model route used by isolated XSearch requests.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "x_search.timeout_seconds",
            kind: "positive_integer",
            description: "Timeout in seconds for isolated xAI XSearch requests.",
            default: json!(crate::DEFAULT_X_SEARCH_TIMEOUT_SECONDS),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.kind",
            kind: "string",
            description: "Web provider kind: duck_duck_go, searxng, brave, google, deepseek, tencent_cloud_wsa, bocha, tavily, keenable, exa, searchapi, tapline, perplexity, firecrawl, open_ai_native, anthropic_native, gemini_native, command. DeepSeek also supports explicit remote WebFetch.",
            default: Value::Null,
            allowed_values: vec!["duck_duck_go", "searxng", "brave", "google", "deepseek", "tencent_cloud_wsa", "bocha", "tavily", "keenable", "exa", "searchapi", "tapline", "perplexity", "firecrawl", "open_ai_native", "anthropic_native", "gemini_native", "command"],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.base_url",
            kind: "string",
            description: "Optional custom base URL for the web search provider.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.capabilities",
            kind: "json_object",
            description: "Derived WebSearch provider capability metadata used for routing diagnostics.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.credential_profile",
            kind: "string",
            description: "Named credential profile to load the API key from. The profile must be of kind api_key.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.engine_id",
            kind: "string",
            description: "Engine selector. For kind=google it is the required Programmable Search engine id (`cx`) created at programmablesearchengine.google.com. For kind=zai it selects the Z.AI search engine (`search-prime`). For kind=bigmodel it selects the BigModel search engine (`search_std`, `search_pro`, `search_pro_sogou`, `search_pro_quark`). Not supported by any other kind.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.model_route",
            kind: "string",
            description: "Model route bound to a native search provider. Native search providers are callable only by an explicit WebSearch provider ID.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.command.argv",
            kind: "string_list",
            description: "Fixed command argv template for kind=command WebSearch providers. Supports {{query}} and {{max_results}} substitutions.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.output.format",
            kind: "enum",
            description: "Command provider stdout format.",
            default: json!("json"),
            allowed_values: vec!["json"],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.output.mapping.title",
            kind: "string",
            description: "JSON path used to map each command result title.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.output.mapping.url",
            kind: "string",
            description: "JSON path used to map each command result URL.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.output.mapping.snippet",
            kind: "string",
            description: "Optional JSON path used to map each command result snippet.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.output.mapping.published_at",
            kind: "string",
            description: "Optional JSON path used to map each command result publication timestamp.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.limits.timeout_ms",
            kind: "positive_integer",
            description: "Command provider execution timeout in milliseconds.",
            default: json!(WebProviderLimitsConfig::default().timeout_ms),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "web.providers.<name>.limits.max_output_bytes",
            kind: "positive_integer",
            description: "Command provider stdout byte limit.",
            default: json!(WebProviderLimitsConfig::default().max_output_bytes),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "agent_templates.remote_sources",
            kind: "json_object",
            description: "Remote AgentTemplate sources keyed by source id. Each source supports url, ref, enabled, and optional credential_profile. The credential profile must contain an api_key or bearer_token GitHub token.",
            default: json!({}),
            allowed_values: vec![],
        },
    ]
    .into_iter()
    .chain(acp::schema_entries())
    .collect()
}

pub fn get_config_key(config: &HolonConfigFile, key: &str) -> Result<Value> {
    if let Some(key) = acp::parse_key(key)? {
        return key.get(&config.runtime.acp);
    }
    match key {
        "tailscale_serve_desired_enabled" => Ok(json!(config.tailscale_serve_desired_enabled)),
        "auth" => Ok(serde_json::to_value(&config.auth)?),
        "auth.mode" => Ok(json!(config.auth.mode)),
        "auth.oidc.issuer_url" => Ok(config
            .auth
            .oidc
            .as_ref()
            .map(|oidc| json!(oidc.issuer_url))
            .unwrap_or(Value::Null)),
        "auth.oidc.client_id" => Ok(config
            .auth
            .oidc
            .as_ref()
            .map(|oidc| json!(oidc.client_id))
            .unwrap_or(Value::Null)),
        "auth.oidc.client_secret_env" => Ok(config
            .auth
            .oidc
            .as_ref()
            .and_then(|oidc| oidc.client_secret_env.as_ref())
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "auth.oidc.redirect_uri" => Ok(config
            .auth
            .oidc
            .as_ref()
            .and_then(|oidc| oidc.redirect_uri.as_ref())
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "auth.session.absolute_ttl_seconds" => Ok(config
            .auth
            .session
            .absolute_ttl_seconds
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "auth.session.idle_ttl_seconds" => Ok(config
            .auth
            .session
            .idle_ttl_seconds
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "api.cors.enabled" => Ok(config
            .api
            .cors
            .enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "api.cors.allowed_origins" => Ok(json!(config.api.cors.allowed_origins)),
        "api.cors.allowed_methods" => Ok(json!(config.api.cors.allowed_methods)),
        "api.cors.allowed_headers" => Ok(json!(config.api.cors.allowed_headers)),
        "api.cors.allow_credentials" => Ok(config
            .api
            .cors
            .allow_credentials
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "api.cors.max_age_seconds" => Ok(config
            .api
            .cors
            .max_age_seconds
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "api.csrf.trusted_origins" => Ok(json!(config.api.csrf.trusted_origins)),
        "api.prompt.attachment_max_bytes" => Ok(config
            .api
            .prompt
            .attachment_max_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "api.projection.max_leaders" => Ok(config
            .api
            .projection
            .max_leaders
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "api.projection.cache_ttl_ms" => Ok(config
            .api
            .projection
            .cache_ttl_ms
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "local_apps.max_asset_bytes" => Ok(json!(config.local_apps.max_asset_bytes)),
        "local_apps.csp" => Ok(json!(config.local_apps.csp)),
        "model.route_options" => Ok(serde_json::to_value(&config.model.route_options)?),
        "model.default" => Ok(config
            .model
            .default
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null)),
        "model.fallbacks" => Ok(Value::Array(
            config
                .model
                .fallbacks
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        )),
        "vision.default" => Ok(config
            .vision
            .default
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null)),
        "image_generation.default" => Ok(config
            .image_generation
            .default
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null)),
        "models.catalog" => Ok(serde_json::to_value(&config.models.catalog)?),
        "models.routes" => Ok(serde_json::to_value(&config.models.routes)?),
        "model.unknown_fallback" => Ok(config
            .model
            .unknown_fallback
            .as_ref()
            .map(serde_json::to_value)
            .transpose()?
            .unwrap_or(Value::Null)),
        "model.unknown_fallback.context_window_tokens" => Ok(config
            .model
            .unknown_fallback
            .as_ref()
            .and_then(|value| value.context_window_tokens)
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "model.unknown_fallback.effective_context_window_percent" => Ok(config
            .model
            .unknown_fallback
            .as_ref()
            .and_then(|value| value.effective_context_window_percent)
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "model.unknown_fallback.prompt_budget_estimated_tokens" => Ok(config
            .model
            .unknown_fallback
            .as_ref()
            .and_then(|value| value.prompt_budget_estimated_tokens)
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "model.unknown_fallback.compaction_trigger_estimated_tokens" => Ok(config
            .model
            .unknown_fallback
            .as_ref()
            .and_then(|value| value.compaction_trigger_estimated_tokens)
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "model.unknown_fallback.compaction_keep_recent_estimated_tokens" => Ok(config
            .model
            .unknown_fallback
            .as_ref()
            .and_then(|value| value.compaction_keep_recent_estimated_tokens)
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "model.unknown_fallback.runtime_max_output_tokens" => Ok(config
            .model
            .unknown_fallback
            .as_ref()
            .and_then(|value| value.runtime_max_output_tokens)
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "providers" => Ok(serde_json::to_value(&config.providers)?),
        key if key.starts_with("providers.") => get_provider_config_key(config, key),
        "runtime.timezone" => Ok(config
            .runtime
            .timezone
            .as_ref()
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.max_output_tokens" => Ok(config
            .runtime
            .max_output_tokens
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.default_tool_output_tokens" => Ok(config
            .runtime
            .default_tool_output_tokens
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.max_tool_output_tokens" => Ok(config
            .runtime
            .max_tool_output_tokens
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.command_task_output_retention_bytes" => Ok(config
            .runtime
            .command_task_output_retention_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.command_task_output_quota_bytes" => Ok(config
            .runtime
            .command_task_output_quota_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.command_task_min_free_disk_bytes" => Ok(config
            .runtime
            .command_task_min_free_disk_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.command_task_min_free_disk_percent" => Ok(config
            .runtime
            .command_task_min_free_disk_percent
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.inbox_acked_retention_secs" => {
            Ok(json!(config.runtime.inbox_acked_retention_secs))
        }
        "runtime.inbox_prune_interval_secs" => Ok(json!(config.runtime.inbox_prune_interval_secs)),
        "runtime.daemon_disk_monitor_enabled" => Ok(config
            .runtime
            .daemon_disk_monitor_enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "runtime.daemon_disk_monitor_interval_secs" => Ok(config
            .runtime
            .daemon_disk_monitor_interval_secs
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.daemon_disk_warn_free_bytes" => Ok(config
            .runtime
            .daemon_disk_warn_free_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.daemon_disk_warn_free_percent" => Ok(config
            .runtime
            .daemon_disk_warn_free_percent
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.inbox_max_payload_bytes" => Ok(json!(config.runtime.inbox_max_payload_bytes)),
        "runtime.disable_provider_fallback" => Ok(config
            .runtime
            .disable_provider_fallback
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "runtime.state_memory.history_per_agent_bytes" => Ok(config
            .runtime
            .state_memory
            .history_per_agent_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.state_memory.history_host_bytes" => Ok(config
            .runtime
            .state_memory
            .history_host_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.state_memory.pending_per_agent_count" => Ok(config
            .runtime
            .state_memory
            .pending_per_agent_count
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.state_memory.pending_per_agent_bytes" => Ok(config
            .runtime
            .state_memory
            .pending_per_agent_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.state_memory.pending_host_bytes" => Ok(config
            .runtime
            .state_memory
            .pending_host_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.state_memory.record_limit" => Ok(config
            .runtime
            .state_memory
            .record_limit
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.reclamation.idle_retirement_enabled" => Ok(config
            .runtime
            .reclamation
            .idle_retirement_enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "runtime.reclamation.reminders_enabled" => Ok(config
            .runtime
            .reclamation
            .reminders_enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "runtime.reclamation.idle_grace_seconds" => Ok(config
            .runtime
            .reclamation
            .idle_grace_seconds
            .map(|v| json!(v))
            .unwrap_or(Value::Null)),
        "runtime.db_readers.ordinary_max_connections" => Ok(config
            .runtime
            .db_readers
            .ordinary_max_connections
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.db_readers.preparation_max_connections" => Ok(config
            .runtime
            .db_readers
            .preparation_max_connections
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.enabled" => Ok(config
            .runtime
            .retention
            .enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "runtime.retention.audit_events_days" => Ok(config
            .runtime
            .retention
            .audit_events_days
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.transcript_entries_days" => Ok(config
            .runtime
            .retention
            .transcript_entries_days
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.tool_executions_days" => Ok(config
            .runtime
            .retention
            .tool_executions_days
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.audit_events_min_rows_per_scope" => Ok(config
            .runtime
            .retention
            .audit_events_min_rows_per_scope
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.transcript_entries_min_rows" => Ok(config
            .runtime
            .retention
            .transcript_entries_min_rows
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.tool_executions_min_rows" => Ok(config
            .runtime
            .retention
            .tool_executions_min_rows
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.usage_attempts_days" => Ok(config
            .runtime
            .retention
            .usage_attempts_days
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.usage_attempts_min_rows" => Ok(config
            .runtime
            .retention
            .usage_attempts_min_rows
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.interval_hours" => Ok(config
            .runtime
            .retention
            .interval_hours
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "runtime.retention.incremental_vacuum_pages" => Ok(config
            .runtime
            .retention
            .incremental_vacuum_pages
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "decision.enabled" => Ok(json!(config.decision.enabled.unwrap_or(false))),
        "decision.model" => Ok(config
            .decision
            .model
            .as_deref()
            .map(|model| json!(model))
            .unwrap_or(Value::Null)),
        "decision.local_onnx.enabled" => Ok(json!(config
            .decision
            .local_onnx
            .as_ref()
            .and_then(|local_onnx| local_onnx.enabled)
            .unwrap_or(false))),
        "decision.local_onnx.preset" => Ok(config
            .decision
            .local_onnx
            .as_ref()
            .and_then(|local_onnx| local_onnx.preset.as_deref())
            .map(|preset| json!(preset))
            .unwrap_or_else(|| json!("jev-selector-q4f16"))),
        "decision.local_onnx.model_dir" => Ok(config
            .decision
            .local_onnx
            .as_ref()
            .and_then(|local_onnx| local_onnx.model_dir.as_deref())
            .map(|model_dir| json!(model_dir))
            .unwrap_or(Value::Null)),
        "decision.local_onnx.variant" => Ok(config
            .decision
            .local_onnx
            .as_ref()
            .and_then(|local_onnx| local_onnx.variant.as_deref())
            .map(|variant| json!(variant))
            .unwrap_or_else(|| json!("q4f16"))),
        "decision.local_onnx.num_threads" => Ok(config
            .decision
            .local_onnx
            .as_ref()
            .and_then(|local_onnx| local_onnx.num_threads)
            .map(|num_threads| json!(num_threads))
            .unwrap_or_else(|| json!(1))),
        "decision.local_onnx.checksum" => Ok(config
            .decision
            .local_onnx
            .as_ref()
            .and_then(|local_onnx| local_onnx.checksum.as_deref())
            .map(|checksum| json!(checksum))
            .unwrap_or(Value::Null)),
        "decision.timeout_ms" => Ok(config
            .decision
            .timeout_ms
            .map(|value| json!(value))
            .unwrap_or_else(|| json!(1500))),
        "decision.max_tokens" => Ok(config
            .decision
            .max_tokens
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "decision.concurrency" => Ok(config
            .decision
            .concurrency
            .map(|value| json!(value))
            .unwrap_or_else(|| json!(4))),
        "decision.queue_capacity" => Ok(config
            .decision
            .queue_capacity
            .map(|value| json!(value))
            .unwrap_or_else(|| json!(32))),
        "decision.tools.enabled" => Ok(json!(config
            .decision
            .tools
            .as_ref()
            .and_then(|tools| tools.enabled)
            .unwrap_or(false))),
        "decision.tools.max_calls_per_turn" => Ok(json!(config
            .decision
            .tools
            .as_ref()
            .and_then(|tools| tools.max_calls_per_turn))),
        "decision.tools.timeout_ms" => Ok(json!(config
            .decision
            .tools
            .as_ref()
            .and_then(|tools| tools.timeout_ms)
            .unwrap_or(1500))),
        "decision.tools.min_confidence" => Ok(json!(config
            .decision
            .tools
            .as_ref()
            .and_then(|tools| tools.min_confidence)
            .unwrap_or(0.0))),
        "tui.alternate_screen" => Ok(config
            .tui
            .alternate_screen
            .map(|value| Value::String(value.as_str().to_string()))
            .unwrap_or(Value::Null)),
        "web.fetch.enabled" => Ok(config
            .web
            .fetch
            .enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "web.fetch.max_chars" => Ok(config
            .web
            .fetch
            .max_chars
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "web.fetch.max_response_bytes" => Ok(config
            .web
            .fetch
            .max_response_bytes
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "web.fetch.timeout_seconds" => Ok(config
            .web
            .fetch
            .timeout_seconds
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "web.fetch.max_redirects" => Ok(config
            .web
            .fetch
            .max_redirects
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "web.fetch.allowed_hosts" => Ok(json!(config.web.fetch.allowed_hosts)),
        "web.fetch.denied_hosts" => Ok(json!(config.web.fetch.denied_hosts)),
        "web.search.enabled" => Ok(config
            .web
            .search
            .enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "x_search.enabled" => Ok(config
            .x_search
            .enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "x_search.model" => Ok(config
            .x_search
            .model
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null)),
        "x_search.timeout_seconds" => Ok(config
            .x_search
            .timeout_seconds
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "web.search.builtin_provider.enabled" => Ok(config
            .web
            .search
            .builtin_provider
            .enabled
            .map(Value::Bool)
            .unwrap_or(Value::Null)),
        "web.search.provider" => Ok(config
            .web
            .search
            .provider
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null)),
        "web.search.native_default" => Ok(config
            .web
            .search
            .native_default
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null)),
        "web.search.mode" => Ok(config
            .web
            .search
            .mode
            .map(|value| Value::String(value.as_str().to_string()))
            .unwrap_or(Value::Null)),
        "web.search.providers" => Ok(json!(config.web.search.providers)),
        "web.search.max_results" => Ok(config
            .web
            .search
            .max_results
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "web.search.max_provider_attempts" => Ok(config
            .web
            .search
            .max_provider_attempts
            .map(|value| json!(value))
            .unwrap_or(Value::Null)),
        "web.providers" => Ok(serde_json::to_value(&config.web.providers)?),
        key if key.starts_with("web.providers.") => {
            let name = key.strip_prefix("web.providers.").unwrap();
            if let Some(provider_name) = name.strip_suffix(".kind") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .map(|p| Value::String(p.kind.as_str().to_string()))
                    .unwrap_or(Value::Null));
            }
            if let Some(provider_name) = name.strip_suffix(".base_url") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.base_url.as_ref())
                    .map(|v| Value::String(v.clone()))
                    .unwrap_or(Value::Null));
            }
            if let Some(provider_name) = name.strip_suffix(".capabilities") {
                return match config.web.providers.get(provider_name) {
                    Some(provider) => Ok(serde_json::to_value(provider.kind.capabilities())?),
                    None => Ok(Value::Null),
                };
            }
            if let Some(provider_name) = name.strip_suffix(".credential_profile") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.credential_profile.as_ref())
                    .map(|v| Value::String(v.clone()))
                    .unwrap_or(Value::Null));
            }
            if let Some(provider_name) = name.strip_suffix(".model_route") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.model_route.as_ref())
                    .map(|v| Value::String(v.clone()))
                    .unwrap_or(Value::Null));
            }
            if let Some(provider_name) = name.strip_suffix(".engine_id") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.engine_id.as_ref())
                    .map(|v| Value::String(v.clone()))
                    .unwrap_or(Value::Null));
            }
            if let Some(provider_name) = name.strip_suffix(".command.argv") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.command.as_ref())
                    .map(|command| json!(command.argv))
                    .unwrap_or(Value::Null));
            }
            if let Some(provider_name) = name.strip_suffix(".output.format") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.output.as_ref())
                    .map(|output| json!(output.format))
                    .unwrap_or(Value::Null));
            }
            if let Some((provider_name, field)) = web_provider_output_mapping_key(name) {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.output.as_ref())
                    .and_then(|output| output_mapping_field(&output.mapping, field))
                    .map(|value| Value::String(value.to_string()))
                    .unwrap_or(Value::Null));
            }
            if let Some(provider_name) = name.strip_suffix(".limits.timeout_ms") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.limits.timeout_ms)
                    .map(|value| json!(value))
                    .unwrap_or(Value::Null));
            }
            if let Some(provider_name) = name.strip_suffix(".limits.max_output_bytes") {
                return Ok(config
                    .web
                    .providers
                    .get(provider_name)
                    .and_then(|p| p.limits.max_output_bytes)
                    .map(|value| json!(value))
                    .unwrap_or(Value::Null));
            }
            if name.is_empty() {
                return Err(anyhow!(
                    "web.providers.<name> requires a non-empty provider name"
                ));
            }
            match config.web.providers.get(name) {
                Some(provider) => Ok(serde_json::to_value(provider)?),
                None => Ok(Value::Null),
            }
        }
        _ => Err(unknown_config_key(key)),
    }
}

#[doc(hidden)]
pub fn is_runtime_db_reader_config_key(key: &str) -> bool {
    matches!(
        key,
        "runtime.db_readers.ordinary_max_connections"
            | "runtime.db_readers.preparation_max_connections"
    )
}

/// Stage one field; the caller must validate the final effective pair.
#[doc(hidden)]
pub fn stage_runtime_db_reader_update(
    readers: &mut RuntimeDbReadersConfigFile,
    key: &str,
    raw_value: Option<&str>,
) -> Result<()> {
    let field = match key {
        "runtime.db_readers.ordinary_max_connections" => &mut readers.ordinary_max_connections,
        "runtime.db_readers.preparation_max_connections" => {
            &mut readers.preparation_max_connections
        }
        _ => return Err(unknown_config_key(key)),
    };
    *field = raw_value
        .map(|raw| parse_positive_u32_key(key, raw))
        .transpose()?;
    Ok(())
}

pub fn set_config_key(config: &mut HolonConfigFile, key: &str, raw_value: &str) -> Result<()> {
    if let Some(field) = acp::parse_key(key)? {
        return field.set(
            &mut config.runtime.acp,
            key,
            Value::String(raw_value.into()),
        );
    }
    match key {
        "tailscale_serve_desired_enabled" => {
            config.tailscale_serve_desired_enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "auth.mode" => {
            config.auth.mode = Some(match raw_value.trim().to_ascii_lowercase().as_str() {
                "local" => AuthenticationMode::Local,
                "oidc" => AuthenticationMode::Oidc,
                _ => return Err(anyhow!("{key} expects one of: local, oidc")),
            });
        }
        "auth" => {
            // Atomic whole-section write (issue #4725): the value is a
            // complete auth section, validated before it replaces the
            // persisted auth so no invalid intermediate state persists.
            let parsed: AuthConfigFile = serde_json::from_str(raw_value).with_context(|| {
                format!("{key} expects a JSON object with the auth section (mode, optional oidc, optional session)")
            })?;
            crate::authentication::materialize_auth_config(&parsed)
                .with_context(|| format!("{key} candidate is not a valid auth section"))?;
            config.auth = parsed;
        }
        "auth.oidc.issuer_url" => ensure_auth_oidc(config).issuer_url = raw_value.to_owned(),
        "auth.oidc.client_id" => ensure_auth_oidc(config).client_id = raw_value.to_owned(),
        "auth.oidc.client_secret_env" => {
            ensure_auth_oidc(config).client_secret_env = Some(raw_value.to_owned())
        }
        "auth.oidc.redirect_uri" => {
            ensure_auth_oidc(config).redirect_uri = Some(raw_value.to_owned())
        }
        "auth.session.absolute_ttl_seconds" => {
            config.auth.session.absolute_ttl_seconds = parse_optional_session_ttl(key, raw_value)?
        }
        "auth.session.idle_ttl_seconds" => {
            config.auth.session.idle_ttl_seconds = Some(parse_positive_u64_key(key, raw_value)?)
        }
        "api.cors.enabled" => {
            config.api.cors.enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "api.cors.allowed_origins" => {
            config.api.cors.allowed_origins = parse_string_list(raw_value)?;
        }
        "api.cors.allowed_methods" => {
            config.api.cors.allowed_methods = parse_string_list(raw_value)?;
        }
        "api.cors.allowed_headers" => {
            config.api.cors.allowed_headers = parse_string_list(raw_value)?;
        }
        "api.cors.allow_credentials" => {
            config.api.cors.allow_credentials = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "api.cors.max_age_seconds" => {
            config.api.cors.max_age_seconds = Some(parse_positive_u64_key(key, raw_value)?);
        }
        "api.csrf.trusted_origins" => {
            config.api.csrf.trusted_origins = parse_string_list(raw_value)?;
        }
        "api.prompt.attachment_max_bytes" => {
            let prompt = ApiPromptConfigFile {
                attachment_max_bytes: Some(parse_positive_u64_key(key, raw_value)?),
            };
            validate_api_prompt_config(&prompt)?;
            config.api.prompt = prompt;
        }
        "api.projection.max_leaders" => {
            config.api.projection.max_leaders = Some(parse_positive_u64_key(key, raw_value)?);
        }
        "api.projection.cache_ttl_ms" => {
            config.api.projection.cache_ttl_ms = Some(parse_positive_u64_key(key, raw_value)?);
        }
        "local_apps.max_asset_bytes" => {
            config.local_apps.max_asset_bytes = Some(parse_positive_u64_key(key, raw_value)?);
        }
        "local_apps.csp" => {
            let mut local_apps = config.local_apps.clone();
            local_apps.csp = Some(raw_value.to_string());
            validate_local_apps_config(&local_apps)?;
            config.local_apps = local_apps;
        }
        "model.route_options" => {
            config.model.route_options = serde_json::from_str(raw_value)?;
        }
        "model.default" => {
            let parsed = ModelRouteRef::parse_compatible(raw_value)?;
            config.model.default = Some(parsed.as_string());
        }
        "model.fallbacks" => {
            config.model.fallbacks = parse_fallback_entry_list(raw_value)?
                .into_iter()
                .map(|entry| match entry {
                    FallbackEntry::Auto => "auto".to_string(),
                    FallbackEntry::Route(route) => route.as_string(),
                })
                .collect();
        }
        "vision.default" => {
            if raw_value.trim().eq_ignore_ascii_case("auto") {
                config.vision.default = None;
            } else {
                let parsed = ModelRouteRef::parse_compatible(raw_value)?;
                config.vision.default = Some(parsed.as_string());
            }
        }
        "image_generation.default" => {
            if raw_value.trim().eq_ignore_ascii_case("auto") {
                config.image_generation.default = None;
            } else {
                let parsed = ModelRouteRef::parse_compatible(raw_value)?;
                config.image_generation.default = Some(parsed.as_string());
            }
        }
        "models.catalog" => {
            config.models.catalog = parse_model_catalog_value(raw_value)?;
        }
        "models.routes" => {
            config.models.routes = parse_model_route_overrides_value(raw_value)?;
        }
        "model.unknown_fallback" => {
            config.model.unknown_fallback = parse_optional_model_runtime_override(raw_value)?;
        }
        "model.unknown_fallback.context_window_tokens" => {
            ensure_unknown_model_fallback(config).context_window_tokens =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "model.unknown_fallback.effective_context_window_percent" => {
            ensure_unknown_model_fallback(config).effective_context_window_percent =
                Some(parse_percentage_u8_key(key, raw_value)?);
        }
        "model.unknown_fallback.prompt_budget_estimated_tokens" => {
            ensure_unknown_model_fallback(config).prompt_budget_estimated_tokens =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "model.unknown_fallback.compaction_trigger_estimated_tokens" => {
            ensure_unknown_model_fallback(config).compaction_trigger_estimated_tokens =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "model.unknown_fallback.compaction_keep_recent_estimated_tokens" => {
            ensure_unknown_model_fallback(config).compaction_keep_recent_estimated_tokens =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "model.unknown_fallback.runtime_max_output_tokens" => {
            ensure_unknown_model_fallback(config).runtime_max_output_tokens =
                Some(parse_positive_u32_key(key, raw_value)?);
        }
        key if key.starts_with("providers.") => set_provider_config_key(config, key, raw_value)?,
        "runtime.timezone" => {
            holon_domain::timezone::parse_timezone(raw_value)?;
            config.runtime.timezone = Some(raw_value.to_string());
        }
        "runtime.max_output_tokens" => {
            let value = parse_positive_u32_key(key, raw_value)?;
            config.runtime.max_output_tokens = Some(value);
        }
        "runtime.default_tool_output_tokens" => {
            config.runtime.default_tool_output_tokens =
                Some(parse_positive_u32_key(key, raw_value)?.min(MAX_TOOL_OUTPUT_TOKENS as u32));
        }
        "runtime.max_tool_output_tokens" => {
            config.runtime.max_tool_output_tokens =
                Some(parse_positive_u32_key(key, raw_value)?.min(MAX_TOOL_OUTPUT_TOKENS as u32));
        }
        "runtime.command_task_output_retention_bytes" => {
            config.runtime.command_task_output_retention_bytes =
                Some(parse_positive_u64_key(key, raw_value)?.max(4 * 1024));
        }
        "runtime.command_task_output_quota_bytes" => {
            config.runtime.command_task_output_quota_bytes =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.command_task_min_free_disk_bytes" => {
            config.runtime.command_task_min_free_disk_bytes =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.command_task_min_free_disk_percent" => {
            config.runtime.command_task_min_free_disk_percent =
                Some(parse_positive_u32_key(key, raw_value)?.min(100) as u8);
        }
        "runtime.inbox_acked_retention_secs" => {
            config.runtime.inbox_acked_retention_secs =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.inbox_prune_interval_secs" => {
            config.runtime.inbox_prune_interval_secs =
                Some(parse_nonnegative_u64_key(key, raw_value)?);
        }
        "runtime.daemon_disk_monitor_enabled" => {
            config.runtime.daemon_disk_monitor_enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "runtime.daemon_disk_monitor_interval_secs" => {
            config.runtime.daemon_disk_monitor_interval_secs =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.daemon_disk_warn_free_bytes" => {
            config.runtime.daemon_disk_warn_free_bytes =
                Some(parse_nonnegative_u64_key(key, raw_value)?);
        }
        "runtime.daemon_disk_warn_free_percent" => {
            config.runtime.daemon_disk_warn_free_percent =
                Some(parse_nonnegative_u32_key(key, raw_value)?.min(100) as u8);
        }
        "runtime.inbox_max_payload_bytes" => {
            let bytes = parse_positive_u64_key(key, raw_value)?;
            config.runtime.inbox_max_payload_bytes = Some(
                crate::file::validate_inbox_max_payload_bytes(bytes).map_err(anyhow::Error::msg)?,
            );
        }
        "runtime.disable_provider_fallback" => {
            config.runtime.disable_provider_fallback = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "runtime.state_memory.history_per_agent_bytes" => {
            config.runtime.state_memory.history_per_agent_bytes =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.state_memory.history_host_bytes" => {
            config.runtime.state_memory.history_host_bytes =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.state_memory.pending_per_agent_count" => {
            config.runtime.state_memory.pending_per_agent_count =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.state_memory.pending_per_agent_bytes" => {
            config.runtime.state_memory.pending_per_agent_bytes =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.state_memory.pending_host_bytes" => {
            config.runtime.state_memory.pending_host_bytes =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.state_memory.record_limit" => {
            config.runtime.state_memory.record_limit =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.reclamation.idle_retirement_enabled" => {
            config.runtime.reclamation.idle_retirement_enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "runtime.reclamation.reminders_enabled" => {
            config.runtime.reclamation.reminders_enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "runtime.reclamation.idle_grace_seconds" => {
            config.runtime.reclamation.idle_grace_seconds =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.db_readers.ordinary_max_connections"
        | "runtime.db_readers.preparation_max_connections" => {
            let mut readers = config.runtime.db_readers.clone();
            stage_runtime_db_reader_update(&mut readers, key, Some(raw_value))?;
            readers.resolve()?;
            config.runtime.db_readers = readers;
        }
        "runtime.retention.enabled" => {
            config.runtime.retention.enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "runtime.retention.audit_events_days" => {
            config.runtime.retention.audit_events_days =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.retention.transcript_entries_days" => {
            config.runtime.retention.transcript_entries_days =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.retention.tool_executions_days" => {
            config.runtime.retention.tool_executions_days =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.retention.audit_events_min_rows_per_scope" => {
            config.runtime.retention.audit_events_min_rows_per_scope =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "runtime.retention.transcript_entries_min_rows" => {
            config.runtime.retention.transcript_entries_min_rows =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "runtime.retention.tool_executions_min_rows" => {
            config.runtime.retention.tool_executions_min_rows =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "runtime.retention.usage_attempts_days" => {
            config.runtime.retention.usage_attempts_days =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.retention.usage_attempts_min_rows" => {
            config.runtime.retention.usage_attempts_min_rows =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "runtime.retention.interval_hours" => {
            config.runtime.retention.interval_hours = Some(parse_positive_u64_key(key, raw_value)?);
        }
        "runtime.retention.incremental_vacuum_pages" => {
            config.runtime.retention.incremental_vacuum_pages =
                Some(parse_positive_u32_key(key, raw_value)?);
        }
        "decision.enabled" => {
            config.decision.enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "decision.model" => {
            let model = raw_value.trim();
            anyhow::ensure!(!model.is_empty(), "{key} must not be empty");
            crate::ModelRouteRef::parse_compatible(model)
                .map_err(|error| anyhow!("{key} is invalid: {error}"))?;
            config.decision.model = Some(model.into());
        }
        "decision.local_onnx.enabled" => {
            ensure_decision_local_onnx(config).enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "decision.local_onnx.preset" => {
            let preset = raw_value.trim();
            anyhow::ensure!(
                !preset.is_empty()
                    && preset.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
                    }),
                "{key} must be a non-empty name containing only ASCII letters, digits, '-' or '_'"
            );
            ensure_decision_local_onnx(config).preset = Some(preset.to_owned());
        }
        "decision.local_onnx.model_dir" => {
            ensure_decision_local_onnx(config).model_dir = Some(raw_value.to_owned())
        }
        "decision.local_onnx.variant" => {
            let variant = raw_value.trim();
            anyhow::ensure!(
                matches!(variant, "fp32" | "fp16" | "q4" | "q4f16"),
                "{key} must be one of: fp32, fp16, q4, q4f16"
            );
            ensure_decision_local_onnx(config).variant = Some(variant.to_owned());
        }
        "decision.local_onnx.num_threads" => {
            ensure_decision_local_onnx(config).num_threads =
                Some(parse_positive_usize_key(key, raw_value)?)
        }
        "decision.local_onnx.checksum" => {
            ensure_decision_local_onnx(config).checksum = Some(raw_value.trim().to_owned())
        }
        "decision.timeout_ms" => {
            config.decision.timeout_ms = Some(parse_positive_u64_key(key, raw_value)?)
        }
        "decision.max_tokens" => {
            config.decision.max_tokens = Some(parse_positive_u32_key(key, raw_value)?)
        }
        "decision.concurrency" => {
            config.decision.concurrency = Some(parse_positive_usize_key(key, raw_value)?)
        }
        "decision.queue_capacity" => {
            config.decision.queue_capacity = Some(parse_positive_usize_key(key, raw_value)?)
        }
        "decision.tools.enabled" => {
            ensure_decision_tools(config).enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "decision.tools.max_calls_per_turn" => {
            ensure_decision_tools(config).max_calls_per_turn =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        "decision.tools.timeout_ms" => {
            ensure_decision_tools(config).timeout_ms =
                Some(parse_positive_u64_key(key, raw_value)?);
        }
        "decision.tools.min_confidence" => {
            let value = raw_value
                .trim()
                .parse::<f32>()
                .map_err(|_| anyhow!("{key} expects a number"))?;
            anyhow::ensure!(
                (0.0..=1.0).contains(&value),
                "{key} expects a number between 0 and 1"
            );
            ensure_decision_tools(config).min_confidence = Some(value);
        }
        "tui.alternate_screen" => {
            config.tui.alternate_screen = Some(AltScreenMode::parse(raw_value)?);
        }
        "web.fetch.enabled" => {
            config.web.fetch.enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "web.fetch.max_chars" => {
            config.web.fetch.max_chars = Some(parse_positive_usize_key(key, raw_value)?);
        }
        "web.fetch.max_response_bytes" => {
            config.web.fetch.max_response_bytes = Some(parse_positive_usize_key(key, raw_value)?);
        }
        "web.fetch.timeout_seconds" => {
            config.web.fetch.timeout_seconds = Some(parse_positive_u64_key(key, raw_value)?);
        }
        "web.fetch.max_redirects" => {
            config.web.fetch.max_redirects = Some(parse_positive_usize_key(key, raw_value)?);
        }
        "web.fetch.allowed_hosts" => {
            config.web.fetch.allowed_hosts = parse_string_list(raw_value)?;
        }
        "web.fetch.denied_hosts" => {
            config.web.fetch.denied_hosts = parse_string_list(raw_value)?;
        }
        "web.search.enabled" => {
            config.web.search.enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "x_search.enabled" => {
            config.x_search.enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "x_search.model" => {
            let parsed = ModelRouteRef::parse_compatible(raw_value)?;
            if parsed.provider.as_str() != ProviderId::XAI {
                return Err(anyhow!("{key} must reference the xai provider"));
            }
            config.x_search.model = Some(parsed.as_string());
        }
        "x_search.timeout_seconds" => {
            config.x_search.timeout_seconds = Some(parse_positive_u64_key(key, raw_value)?);
        }
        "web.search.builtin_provider.enabled" => {
            config.web.search.builtin_provider.enabled = Some(
                parse_bool_value(raw_value)?.ok_or_else(|| anyhow!("{key} expects a boolean"))?,
            );
        }
        "web.search.provider" => {
            let provider = raw_value.trim();
            if provider.is_empty() {
                return Err(anyhow!("{key} expects a non-empty provider id"));
            }
            config.web.search.provider = Some(provider.to_string());
        }
        "web.search.native_default" => {
            // Validate through the same parser as config load; `auto` clears
            // the override exactly like vision.default.
            crate::web_config::NativeSearchDefault::parse(Some(raw_value))?;
            if raw_value.trim().eq_ignore_ascii_case("auto") {
                config.web.search.native_default = None;
            } else {
                config.web.search.native_default = Some(raw_value.trim().to_string());
            }
        }
        "web.search.mode" => {
            config.web.search.mode = Some(
                serde_json::from_value(serde_json::Value::String(raw_value.trim().to_string()))
                    .with_context(|| format!("invalid web search mode: {}", raw_value))?,
            );
        }
        "web.search.providers" => {
            config.web.search.providers = parse_string_list(raw_value)?;
        }
        "web.search.max_results" => {
            config.web.search.max_results = Some(parse_positive_usize_key(key, raw_value)?);
        }
        "web.search.max_provider_attempts" => {
            config.web.search.max_provider_attempts =
                Some(parse_positive_usize_key(key, raw_value)?);
        }
        key if key.starts_with("web.providers.") && key.ends_with(".kind") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".kind").unwrap();
            if name.is_empty() {
                return Err(anyhow!(
                    "web.providers.<name>.kind requires a non-empty provider name"
                ));
            }
            let kind: WebProviderKind =
                serde_json::from_value(serde_json::Value::String(raw_value.trim().to_string()))
                    .with_context(|| format!("invalid web provider kind: {}", raw_value))?;
            config
                .web
                .providers
                .entry(name.to_string())
                .or_insert_with(|| WebProviderConfigFile {
                    kind,
                    base_url: None,
                    engine_id: None,
                    credential_profile: None,
                    model_route: None,
                    command: None,
                    output: None,
                    limits: Default::default(),
                })
                .kind = kind;
        }
        key if key.starts_with("web.providers.") && key.ends_with(".model_route") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".model_route").unwrap();
            if name.is_empty() {
                return Err(anyhow!(
                    "web.providers.<name>.model_route requires a non-empty provider name"
                ));
            }
            let provider = config.web.providers.get_mut(name).ok_or_else(|| {
                anyhow!("web provider {name} not found; set web.providers.{name}.kind first")
            })?;
            let value = raw_value.trim();
            provider.model_route = if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            };
        }
        key if key.starts_with("web.providers.") && key.ends_with(".capabilities") => {
            return Err(read_only_web_provider_capabilities_key_error(key));
        }
        key if key.starts_with("web.providers.") && key.ends_with(".base_url") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".base_url").unwrap();
            if name.is_empty() {
                return Err(anyhow!(
                    "web.providers.<name>.base_url requires a non-empty provider name"
                ));
            }
            let provider = config.web.providers.get_mut(name).ok_or_else(|| {
                anyhow!("web provider {name} not found; set web.providers.{name}.kind first")
            })?;
            let value = raw_value.trim();
            provider.base_url = if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            };
        }
        key if key.starts_with("web.providers.") && key.ends_with(".credential_profile") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".credential_profile").unwrap();
            if name.is_empty() {
                return Err(anyhow!(
                    "web.providers.<name>.credential_profile requires a non-empty provider name"
                ));
            }
            let provider = config.web.providers.get_mut(name).ok_or_else(|| {
                anyhow!("web provider {name} not found; set web.providers.{name}.kind first")
            })?;
            let value = raw_value.trim();
            provider.credential_profile = if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            };
        }
        key if key.starts_with("web.providers.") && key.ends_with(".engine_id") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".engine_id").unwrap();
            if name.is_empty() {
                return Err(anyhow!(
                    "web.providers.<name>.engine_id requires a non-empty provider name"
                ));
            }
            let provider = config.web.providers.get_mut(name).ok_or_else(|| {
                anyhow!("web provider {name} not found; set web.providers.{name}.kind first")
            })?;
            let value = raw_value.trim();
            provider.engine_id = if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            };
        }
        key if key.starts_with("web.providers.") && key.ends_with(".command.argv") => {
            let provider = web_provider_config_mut(config, key, ".command.argv")?;
            provider.command = Some(WebCommandProviderConfigFile {
                argv: parse_string_list(raw_value)?,
            });
        }
        key if key.starts_with("web.providers.") && key.ends_with(".output.format") => {
            let provider = web_provider_config_mut(config, key, ".output.format")?;
            let output = provider
                .output
                .get_or_insert_with(default_web_command_output);
            output.format =
                serde_json::from_value(serde_json::Value::String(raw_value.trim().to_string()))
                    .with_context(|| format!("invalid web command output format: {}", raw_value))?;
        }
        key if key.starts_with("web.providers.") && key.contains(".output.mapping.") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let (name, field) =
                web_provider_output_mapping_key(rest).ok_or_else(|| unknown_config_key(key))?;
            if name.is_empty() {
                return Err(anyhow!(
                    "web.providers.<name>.output.mapping requires a non-empty provider name"
                ));
            }
            let provider = config.web.providers.get_mut(name).ok_or_else(|| {
                anyhow!("web provider {name} not found; set web.providers.{name}.kind first")
            })?;
            let output = provider
                .output
                .get_or_insert_with(default_web_command_output);
            set_output_mapping_field(&mut output.mapping, field, raw_value.trim());
        }
        key if key.starts_with("web.providers.") && key.ends_with(".limits.timeout_ms") => {
            let provider = web_provider_config_mut(config, key, ".limits.timeout_ms")?;
            provider.limits.timeout_ms = Some(parse_positive_u64_key(key, raw_value)?);
        }
        key if key.starts_with("web.providers.") && key.ends_with(".limits.max_output_bytes") => {
            let provider = web_provider_config_mut(config, key, ".limits.max_output_bytes")?;
            provider.limits.max_output_bytes = Some(parse_positive_usize_key(key, raw_value)?);
        }
        "agent_templates.remote_sources" => {
            let sources: std::collections::BTreeMap<
                String,
                crate::file::AgentTemplateRemoteSourceConfigFile,
            > = serde_json::from_str(raw_value).with_context(|| {
                format!("invalid agent_templates.remote_sources JSON: {}", raw_value)
            })?;
            config.agent_templates.remote_sources = sources;
        }
        key if key.starts_with("agent_templates.remote_sources.") => {
            let source_id = key.strip_prefix("agent_templates.remote_sources.").unwrap();
            if source_id.is_empty() {
                return Err(anyhow!(
                    "agent_templates.remote_sources.<id> requires a non-empty source id"
                ));
            }
            let source: crate::file::AgentTemplateRemoteSourceConfigFile =
                serde_json::from_str(raw_value).with_context(|| {
                    format!(
                        "invalid agent template source config for {}: {}",
                        source_id, raw_value
                    )
                })?;
            config
                .agent_templates
                .remote_sources
                .insert(source_id.to_string(), source);
        }
        _ => return Err(unknown_config_key(key)),
    }
    validate_api_cors_config(&config.api.cors)?;
    validate_api_csrf_config(&config.api.csrf)?;
    super::resolve_runtime_db_retention_policy(config)?;
    config.runtime.state_memory.resolve()?;
    Ok(())
}

pub fn unset_config_key(config: &mut HolonConfigFile, key: &str) -> Result<()> {
    if let Some(field) = acp::parse_key(key)? {
        return field.unset(&mut config.runtime.acp, key);
    }
    match key {
        "tailscale_serve_desired_enabled" => config.tailscale_serve_desired_enabled = None,
        "auth.mode" => config.auth.mode = None,
        "auth.oidc.issuer_url" => clear_auth_oidc_field(config, |oidc| oidc.issuer_url.clear()),
        "auth.oidc.client_id" => clear_auth_oidc_field(config, |oidc| oidc.client_id.clear()),
        "auth.oidc.client_secret_env" => {
            clear_auth_oidc_field(config, |oidc| oidc.client_secret_env = None)
        }
        "auth.oidc.redirect_uri" => clear_auth_oidc_field(config, |oidc| oidc.redirect_uri = None),
        "auth.session.absolute_ttl_seconds" => config.auth.session.absolute_ttl_seconds = None,
        "auth.session.idle_ttl_seconds" => config.auth.session.idle_ttl_seconds = None,
        "api.cors.enabled" => config.api.cors.enabled = None,
        "api.cors.allowed_origins" => config.api.cors.allowed_origins.clear(),
        "api.cors.allowed_methods" => {
            config.api.cors.allowed_methods = default_api_cors_allowed_methods()
        }
        "api.cors.allowed_headers" => {
            config.api.cors.allowed_headers = default_api_cors_allowed_headers()
        }
        "api.cors.allow_credentials" => config.api.cors.allow_credentials = None,
        "api.cors.max_age_seconds" => config.api.cors.max_age_seconds = Some(600),
        "api.csrf.trusted_origins" => config.api.csrf.trusted_origins.clear(),
        "api.prompt.attachment_max_bytes" => config.api.prompt.attachment_max_bytes = None,
        "api.projection.max_leaders" => config.api.projection.max_leaders = None,
        "api.projection.cache_ttl_ms" => config.api.projection.cache_ttl_ms = None,
        "local_apps.max_asset_bytes" => config.local_apps.max_asset_bytes = None,
        "local_apps.csp" => config.local_apps.csp = None,
        "model.route_options" => config.model.route_options.clear(),
        "model.default" => config.model.default = None,
        "model.fallbacks" => config.model.fallbacks.clear(),
        "vision.default" => config.vision.default = None,
        "image_generation.default" => config.image_generation.default = None,
        "models.catalog" => config.models.catalog.clear(),
        "models.routes" => config.models.routes.clear(),
        "model.unknown_fallback" => config.model.unknown_fallback = None,
        "model.unknown_fallback.context_window_tokens" => {
            clear_unknown_model_fallback_field(config, |value| value.context_window_tokens = None);
        }
        "model.unknown_fallback.effective_context_window_percent" => {
            clear_unknown_model_fallback_field(config, |value| {
                value.effective_context_window_percent = None;
            });
        }
        "model.unknown_fallback.prompt_budget_estimated_tokens" => {
            clear_unknown_model_fallback_field(config, |value| {
                value.prompt_budget_estimated_tokens = None;
            });
        }
        "model.unknown_fallback.compaction_trigger_estimated_tokens" => {
            clear_unknown_model_fallback_field(config, |value| {
                value.compaction_trigger_estimated_tokens = None;
            });
        }
        "model.unknown_fallback.compaction_keep_recent_estimated_tokens" => {
            clear_unknown_model_fallback_field(config, |value| {
                value.compaction_keep_recent_estimated_tokens = None;
            });
        }
        "model.unknown_fallback.runtime_max_output_tokens" => {
            clear_unknown_model_fallback_field(config, |value| {
                value.runtime_max_output_tokens = None;
            });
        }
        "decision.model" => config.decision.model = None,
        key if key.starts_with("providers.") => unset_provider_config_key(config, key)?,
        "runtime.timezone" => config.runtime.timezone = None,
        "runtime.max_output_tokens" => config.runtime.max_output_tokens = None,
        "runtime.default_tool_output_tokens" => config.runtime.default_tool_output_tokens = None,
        "runtime.max_tool_output_tokens" => config.runtime.max_tool_output_tokens = None,
        "runtime.command_task_output_retention_bytes" => {
            config.runtime.command_task_output_retention_bytes = None;
        }
        "runtime.command_task_output_quota_bytes" => {
            config.runtime.command_task_output_quota_bytes = None;
        }
        "runtime.command_task_min_free_disk_bytes" => {
            config.runtime.command_task_min_free_disk_bytes = None;
        }
        "runtime.command_task_min_free_disk_percent" => {
            config.runtime.command_task_min_free_disk_percent = None;
        }
        "runtime.inbox_acked_retention_secs" => {
            config.runtime.inbox_acked_retention_secs = None;
        }
        "runtime.inbox_prune_interval_secs" => {
            config.runtime.inbox_prune_interval_secs = None;
        }
        "runtime.daemon_disk_monitor_enabled" => {
            config.runtime.daemon_disk_monitor_enabled = None;
        }
        "runtime.daemon_disk_monitor_interval_secs" => {
            config.runtime.daemon_disk_monitor_interval_secs = None;
        }
        "runtime.daemon_disk_warn_free_bytes" => {
            config.runtime.daemon_disk_warn_free_bytes = None;
        }
        "runtime.daemon_disk_warn_free_percent" => {
            config.runtime.daemon_disk_warn_free_percent = None;
        }
        "runtime.inbox_max_payload_bytes" => config.runtime.inbox_max_payload_bytes = None,
        "runtime.disable_provider_fallback" => config.runtime.disable_provider_fallback = None,
        "runtime.state_memory.history_per_agent_bytes" => {
            config.runtime.state_memory.history_per_agent_bytes = None
        }
        "runtime.state_memory.history_host_bytes" => {
            config.runtime.state_memory.history_host_bytes = None
        }
        "runtime.state_memory.pending_per_agent_count" => {
            config.runtime.state_memory.pending_per_agent_count = None
        }
        "runtime.state_memory.pending_per_agent_bytes" => {
            config.runtime.state_memory.pending_per_agent_bytes = None
        }
        "runtime.state_memory.pending_host_bytes" => {
            config.runtime.state_memory.pending_host_bytes = None
        }
        "runtime.state_memory.record_limit" => config.runtime.state_memory.record_limit = None,
        "runtime.reclamation.idle_retirement_enabled" => {
            config.runtime.reclamation.idle_retirement_enabled = None
        }
        "runtime.reclamation.reminders_enabled" => {
            config.runtime.reclamation.reminders_enabled = None
        }
        "runtime.reclamation.idle_grace_seconds" => {
            config.runtime.reclamation.idle_grace_seconds = None
        }
        "runtime.db_readers.ordinary_max_connections"
        | "runtime.db_readers.preparation_max_connections" => {
            let mut readers = config.runtime.db_readers.clone();
            stage_runtime_db_reader_update(&mut readers, key, None)?;
            readers.resolve()?;
            config.runtime.db_readers = readers;
        }
        "runtime.retention.enabled" => config.runtime.retention.enabled = None,
        "runtime.retention.audit_events_days" => {
            config.runtime.retention.audit_events_days = None;
        }
        "runtime.retention.transcript_entries_days" => {
            config.runtime.retention.transcript_entries_days = None;
        }
        "runtime.retention.tool_executions_days" => {
            config.runtime.retention.tool_executions_days = None;
        }
        "runtime.retention.audit_events_min_rows_per_scope" => {
            config.runtime.retention.audit_events_min_rows_per_scope = None;
        }
        "runtime.retention.transcript_entries_min_rows" => {
            config.runtime.retention.transcript_entries_min_rows = None;
        }
        "runtime.retention.tool_executions_min_rows" => {
            config.runtime.retention.tool_executions_min_rows = None;
        }
        "runtime.retention.usage_attempts_days" => {
            config.runtime.retention.usage_attempts_days = None;
        }
        "runtime.retention.usage_attempts_min_rows" => {
            config.runtime.retention.usage_attempts_min_rows = None;
        }
        "runtime.retention.interval_hours" => {
            config.runtime.retention.interval_hours = None;
        }
        "runtime.retention.incremental_vacuum_pages" => {
            config.runtime.retention.incremental_vacuum_pages = None;
        }
        "decision.enabled" => config.decision.enabled = None,
        "decision.local_onnx.enabled" => {
            clear_decision_local_onnx_field(config, |local_onnx| local_onnx.enabled = None)
        }
        "decision.local_onnx.preset" => {
            clear_decision_local_onnx_field(config, |local_onnx| local_onnx.preset = None)
        }
        "decision.local_onnx.model_dir" => {
            clear_decision_local_onnx_field(config, |local_onnx| local_onnx.model_dir = None)
        }
        "decision.local_onnx.variant" => {
            clear_decision_local_onnx_field(config, |local_onnx| local_onnx.variant = None)
        }
        "decision.local_onnx.num_threads" => {
            clear_decision_local_onnx_field(config, |local_onnx| local_onnx.num_threads = None)
        }
        "decision.local_onnx.checksum" => {
            clear_decision_local_onnx_field(config, |local_onnx| local_onnx.checksum = None)
        }
        "decision.timeout_ms" => config.decision.timeout_ms = None,
        "decision.max_tokens" => config.decision.max_tokens = None,
        "decision.concurrency" => config.decision.concurrency = None,
        "decision.queue_capacity" => config.decision.queue_capacity = None,
        "decision.tools.enabled" => {
            clear_decision_tools_field(config, |tools| tools.enabled = None)
        }
        "decision.tools.max_calls_per_turn" => {
            clear_decision_tools_field(config, |tools| tools.max_calls_per_turn = None)
        }
        "decision.tools.timeout_ms" => {
            clear_decision_tools_field(config, |tools| tools.timeout_ms = None)
        }
        "decision.tools.min_confidence" => {
            clear_decision_tools_field(config, |tools| tools.min_confidence = None)
        }
        "tui.alternate_screen" => config.tui.alternate_screen = None,
        "web.fetch.enabled" => config.web.fetch.enabled = None,
        "web.fetch.max_chars" => config.web.fetch.max_chars = None,
        "web.fetch.max_response_bytes" => config.web.fetch.max_response_bytes = None,
        "web.fetch.timeout_seconds" => config.web.fetch.timeout_seconds = None,
        "web.fetch.max_redirects" => config.web.fetch.max_redirects = None,
        "web.fetch.allowed_hosts" => config.web.fetch.allowed_hosts.clear(),
        "web.fetch.denied_hosts" => config.web.fetch.denied_hosts.clear(),
        "web.search.enabled" => config.web.search.enabled = None,
        "web.search.builtin_provider.enabled" => config.web.search.builtin_provider.enabled = None,
        "web.search.provider" => config.web.search.provider = None,
        "web.search.native_default" => config.web.search.native_default = None,
        "web.search.mode" => config.web.search.mode = None,
        "web.search.providers" => config.web.search.providers.clear(),
        "web.search.max_results" => config.web.search.max_results = None,
        "web.search.max_provider_attempts" => config.web.search.max_provider_attempts = None,
        "x_search.enabled" => config.x_search.enabled = None,
        "x_search.model" => config.x_search.model = None,
        "x_search.timeout_seconds" => config.x_search.timeout_seconds = None,
        key if key.starts_with("web.providers.") && key.ends_with(".kind") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".kind").unwrap();
            if let Some(provider) = config.web.providers.get_mut(name) {
                provider.kind = WebProviderKind::DuckDuckGo;
            } else {
                return Err(anyhow!("web provider {name} not found"));
            }
        }
        key if key.starts_with("web.providers.") && key.ends_with(".capabilities") => {
            return Err(read_only_web_provider_capabilities_key_error(key));
        }
        key if key.starts_with("web.providers.") && key.ends_with(".base_url") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".base_url").unwrap();
            if let Some(provider) = config.web.providers.get_mut(name) {
                provider.base_url = None;
            } else {
                return Err(anyhow!("web provider {name} not found"));
            }
        }
        key if key.starts_with("web.providers.") && key.ends_with(".credential_profile") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".credential_profile").unwrap();
            if let Some(provider) = config.web.providers.get_mut(name) {
                provider.credential_profile = None;
            } else {
                return Err(anyhow!("web provider {name} not found"));
            }
        }
        key if key.starts_with("web.providers.") && key.ends_with(".engine_id") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".engine_id").unwrap();
            if let Some(provider) = config.web.providers.get_mut(name) {
                provider.engine_id = None;
            } else {
                return Err(anyhow!("web provider {name} not found"));
            }
        }
        key if key.starts_with("web.providers.") && key.ends_with(".model_route") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let name = rest.strip_suffix(".model_route").unwrap();
            if let Some(provider) = config.web.providers.get_mut(name) {
                provider.model_route = None;
            } else {
                return Err(anyhow!("web provider {name} not found"));
            }
        }
        key if key.starts_with("web.providers.") && key.ends_with(".command.argv") => {
            let provider = web_provider_config_mut(config, key, ".command.argv")?;
            provider.command = None;
        }
        key if key.starts_with("web.providers.") && key.ends_with(".output.format") => {
            let provider = web_provider_config_mut(config, key, ".output.format")?;
            if let Some(output) = provider.output.as_mut() {
                output.format = WebCommandOutputFormatFile::Json;
            }
        }
        key if key.starts_with("web.providers.") && key.contains(".output.mapping.") => {
            let rest = key.strip_prefix("web.providers.").unwrap();
            let (name, field) =
                web_provider_output_mapping_key(rest).ok_or_else(|| unknown_config_key(key))?;
            let provider = config
                .web
                .providers
                .get_mut(name)
                .ok_or_else(|| anyhow!("web provider {name} not found"))?;
            if let Some(output) = provider.output.as_mut() {
                unset_output_mapping_field(&mut output.mapping, field);
            }
        }
        key if key.starts_with("web.providers.") && key.ends_with(".limits.timeout_ms") => {
            let provider = web_provider_config_mut(config, key, ".limits.timeout_ms")?;
            provider.limits.timeout_ms = None;
        }
        key if key.starts_with("web.providers.") && key.ends_with(".limits.max_output_bytes") => {
            let provider = web_provider_config_mut(config, key, ".limits.max_output_bytes")?;
            provider.limits.max_output_bytes = None;
        }
        key if key.starts_with("web.providers.") => {
            let name = key.strip_prefix("web.providers.").unwrap();
            if name.is_empty() {
                return Err(anyhow!(
                    "web.providers.<name> requires a non-empty provider name"
                ));
            }
            if config.web.providers.remove(name).is_none() {
                return Err(anyhow!("web provider {name} not found"));
            }
            return Ok(());
        }
        "agent_templates.remote_sources" => {
            config.agent_templates.remote_sources.clear();
        }
        key if key.starts_with("agent_templates.remote_sources.") => {
            let source_id = key.strip_prefix("agent_templates.remote_sources.").unwrap();
            if source_id.is_empty() {
                return Err(anyhow!(
                    "agent_templates.remote_sources.<id> requires a non-empty source id"
                ));
            }
            config.agent_templates.remote_sources.remove(source_id);
        }
        _ => return Err(unknown_config_key(key)),
    }
    validate_api_cors_config(&config.api.cors)?;
    validate_api_csrf_config(&config.api.csrf)?;
    validate_api_projection_config(&config.api.projection)?;
    config.runtime.state_memory.resolve()?;
    validate_api_prompt_config(&config.api.prompt)?;
    validate_local_apps_config(&config.local_apps)?;
    Ok(())
}

pub fn validate_local_apps_config(local_apps: &LocalAppsConfigFile) -> Result<()> {
    if local_apps.max_asset_bytes() == 0 {
        return Err(anyhow!(
            "local_apps.max_asset_bytes must be a positive integer"
        ));
    }
    local_apps.csp_header_value()?;
    Ok(())
}

pub fn validate_api_prompt_config(prompt: &ApiPromptConfigFile) -> Result<()> {
    let max_bytes = prompt.attachment_max_bytes();
    if max_bytes == 0 || max_bytes > (usize::MAX / 2) as u64 {
        return Err(anyhow!(
            "api.prompt.attachment_max_bytes must be a positive integer no greater than {}",
            usize::MAX / 2
        ));
    }
    Ok(())
}

pub fn validate_api_cors_config(cors: &ApiCorsConfigFile) -> Result<()> {
    if cors.allow_credentials() && cors.allowed_origins.iter().any(|origin| origin == "*") {
        return Err(anyhow!(
            "api.cors.allow_credentials cannot be true when api.cors.allowed_origins contains wildcard *"
        ));
    }
    for origin in &cors.allowed_origins {
        if origin != "*" {
            origin
                .parse::<HeaderValue>()
                .with_context(|| format!("invalid api.cors.allowed_origins entry {origin:?}"))?;
        }
    }
    for method in &cors.allowed_methods {
        method
            .parse::<Method>()
            .with_context(|| format!("invalid api.cors.allowed_methods entry {method:?}"))?;
    }
    for header in &cors.allowed_headers {
        header
            .parse::<HeaderName>()
            .with_context(|| format!("invalid api.cors.allowed_headers entry {header:?}"))?;
    }
    Ok(())
}

pub fn validate_api_csrf_config(csrf: &ApiCsrfConfigFile) -> Result<()> {
    for origin in &csrf.trusted_origins {
        if origin == "*" {
            return Err(anyhow!(
                "api.csrf.trusted_origins cannot contain wildcard *"
            ));
        }
        validate_origin_value(origin)
            .with_context(|| format!("invalid api.csrf.trusted_origins entry {origin:?}"))?;
    }
    Ok(())
}

fn validate_origin_value(origin: &str) -> Result<()> {
    let parsed = url::Url::parse(origin)
        .with_context(|| format!("origin {origin:?} must be an absolute URL"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || parsed.username() != ""
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(anyhow!(
            "origin must use http/https and contain only scheme, host, and optional port"
        ));
    }
    Ok(())
}

pub fn validate_api_projection_config(projection: &ApiProjectionConfigFile) -> Result<()> {
    if let Some(max_leaders) = projection.max_leaders {
        if max_leaders == 0 {
            return Err(anyhow!(
                "api.projection.max_leaders must be a positive integer; 0 would reject every projection build"
            ));
        }
    }
    if let Some(cache_ttl_ms) = projection.cache_ttl_ms {
        if cache_ttl_ms == 0 {
            return Err(anyhow!(
                "api.projection.cache_ttl_ms must be a positive integer"
            ));
        }
    }
    Ok(())
}

pub(crate) fn parse_string_list(raw_value: &str) -> Result<Vec<String>> {
    let trimmed = raw_value.trim();
    if trimmed.starts_with('[') {
        let values: Vec<String> =
            serde_json::from_str(trimmed).context("expected a JSON string array")?;
        return Ok(values
            .into_iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect());
    }
    Ok(trimmed
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect())
}

#[doc(hidden)]
pub fn parse_bool_value(raw_value: &str) -> Result<Option<bool>> {
    match raw_value.trim().to_ascii_lowercase().as_str() {
        "" => Ok(None),
        "true" | "1" | "yes" | "on" => Ok(Some(true)),
        "false" | "0" | "no" | "off" => Ok(Some(false)),
        _ => Err(anyhow!("expected boolean true|false|1|0|yes|no|on|off")),
    }
}

#[doc(hidden)]
pub fn parse_comma_separated_values(raw_value: &str) -> Vec<String> {
    raw_value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub(crate) fn parse_positive_u32_key(key: &str, raw_value: &str) -> Result<u32> {
    raw_value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| anyhow!("{key} expects a positive integer"))
}

pub(crate) fn parse_nonnegative_u32_key(key: &str, raw_value: &str) -> Result<u32> {
    raw_value
        .trim()
        .parse::<u32>()
        .ok()
        .ok_or_else(|| anyhow!("{key} expects a nonnegative integer"))
}

pub(crate) fn parse_nonnegative_u64_key(key: &str, raw_value: &str) -> Result<u64> {
    raw_value
        .trim()
        .parse::<u64>()
        .ok()
        .ok_or_else(|| anyhow!("{key} expects a nonnegative integer"))
}

pub(crate) fn parse_positive_u64_key(key: &str, raw_value: &str) -> Result<u64> {
    raw_value
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| anyhow!("{key} expects a positive integer"))
}

pub(crate) fn parse_positive_usize_key(key: &str, raw_value: &str) -> Result<usize> {
    raw_value
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| anyhow!("{key} expects a positive integer"))
}

pub(crate) fn parse_percentage_u8_key(key: &str, raw_value: &str) -> Result<u8> {
    raw_value
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|value| *value > 0 && *value <= 100)
        .ok_or_else(|| anyhow!("{key} expects an integer from 1 to 100"))
}

#[doc(hidden)]
pub fn parse_url_value(key: &str, raw_value: &str) -> Result<()> {
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("{key} expects a non-empty URL"));
    }
    let parsed =
        url::Url::parse(trimmed).with_context(|| format!("{key} expects a valid absolute URL"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(anyhow!("{key} expects an http or https URL"));
    }
    Ok(())
}

fn ensure_auth_oidc(config: &mut HolonConfigFile) -> &mut OidcConfigFile {
    config.auth.oidc.get_or_insert_with(|| OidcConfigFile {
        issuer_url: String::new(),
        client_id: String::new(),
        client_secret_env: None,
        redirect_uri: None,
    })
}

fn clear_auth_oidc_field<F>(config: &mut HolonConfigFile, clear: F)
where
    F: FnOnce(&mut OidcConfigFile),
{
    if let Some(oidc) = config.auth.oidc.as_mut() {
        clear(oidc);
    }
}

pub(crate) fn is_startup_only_config_key(key: &str) -> bool {
    let _ = key;
    false
}

pub(crate) fn startup_only_config_key_error(key: &str) -> anyhow::Error {
    anyhow!(
        "config key {key} is startup-only; configure it via env vars or CLI startup flags instead of runtime config mutation"
    )
}

#[doc(hidden)]
pub fn get_config_value(
    primary_env: &str,
    secondary_env: Option<&str>,
    settings_env: &HashMap<String, String>,
) -> Option<String> {
    env::var(primary_env)
        .ok()
        .or_else(|| secondary_env.and_then(|key| env::var(key).ok()))
        .or_else(|| settings_env.get(primary_env).cloned())
        .or_else(|| secondary_env.and_then(|key| settings_env.get(key).cloned()))
}

pub(crate) fn unknown_config_key(key: &str) -> anyhow::Error {
    if is_startup_only_config_key(key) {
        return startup_only_config_key_error(key);
    }
    if key.starts_with("web.providers.") {
        return anyhow!("unknown web providers config key {key}; mutable fields: .kind, .base_url, .credential_profile, .engine_id, .model_route; .capabilities is derived read-only metadata; use web.providers.<name>.kind to create a provider first");
    }
    let supported = config_schema()
        .into_iter()
        .map(|entry| entry.key)
        .collect::<Vec<_>>();
    let suggestions = supported
        .iter()
        .filter(|candidate| candidate.contains(key) || key.contains(**candidate))
        .copied()
        .collect::<Vec<_>>();
    if suggestions.is_empty() {
        anyhow!(
            "unknown config key {key}; supported keys: {}",
            supported.join(", ")
        )
    } else {
        anyhow!(
            "unknown config key {key}; did you mean: {}",
            suggestions.join(", ")
        )
    }
}
