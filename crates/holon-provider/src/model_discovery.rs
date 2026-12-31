use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::{
    CredentialKind, CredentialSource, ProviderEndpointId, ProviderId, ProviderRuntimeConfig,
    ProviderTransportKind, GITHUB_COPILOT_PROVIDER_ID,
};
use crate::provider::{transports::build_oauth_http_client, OpenAiBearerAuth};
use holon_domain::model_values::{
    provider_definition, tencent_tokenhub::is_tencent_tokenhub_model_id, AdvertisedModelMetadata,
    BuiltInModelMetadata, ModelCapabilityFlags, ModelDiscoveryAuth, ModelDiscoveryDecoder,
    ModelDiscoveryDefinition, ModelDiscoveryRoute, ModelMetadataSource, ModelRef, ModelRouteRef,
    ProviderCatalogPolicy, ProviderDiscoveryConfig, ProviderDiscoveryKind,
};

const OPENAI_COMPATIBLE_MODELS_PATH: &str = "/models";
const OLLAMA_TAGS_PATH: &str = "/api/tags";
const OLLAMA_SHOW_PATH: &str = "/api/show";
const COPILOT_CHAT_ENDPOINT: &str = "chat-completions";
pub const DEFAULT_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Same cap reqwest applies to its built-in redirect policy. Configuration
/// driven discovery uses a custom policy (same-origin only) and therefore has
/// to enforce the hop limit itself.
const DISCOVERY_REDIRECT_LIMIT: usize = 10;
/// Total request timeout for one discovery metadata GET, so an unresponsive
/// gateway cannot pin a refresh slot and its in-flight guard indefinitely.
const DISCOVERY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Transport-level default discovery used for `openai_chat_completions`
/// providers that have no built-in discovery definition. Custom OpenAI-compatible
/// providers (for example a self-hosted gateway or a local Ollama endpoint) then
/// participate in model discovery through the OpenAI `/v1/models` endpoint
/// without a provider-specific definition. `OpenAiV1` reuses the same `/v1`
/// de-duplication as built-in gateways, so `http://host:port` and
/// `http://host:port/v1` both resolve to `http://host:port/v1/models` while a
/// path prefix is preserved. Built-in providers keep winning because their
/// explicit definitions are resolved first, so `OpenAiCompatible` remains the
/// route for providers such as github-copilot and kilocode that expect
/// `{base_url}/models`.
const OPENAI_COMPATIBLE_DEFAULT_DISCOVERY: ModelDiscoveryDefinition = ModelDiscoveryDefinition {
    auth: ModelDiscoveryAuth::Optional,
    route: ModelDiscoveryRoute::OpenAiV1,
    decoder: ModelDiscoveryDecoder::OpenAiCompatible,
};

/// Cache identity for one provider endpoint.
///
/// Discovery results are owned by `provider + endpoint`, not by the legacy
/// runtime registry key alone, so sibling endpoints of the same gateway cannot
/// overwrite each other's model lists. The serialized form is
/// `provider@endpoint`, with the default endpoint kept as the bare provider id
/// so cache files written before endpoint-scoped discovery still load.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelDiscoveryCacheKey {
    provider: ProviderId,
    endpoint: ProviderEndpointId,
}

impl ModelDiscoveryCacheKey {
    pub fn new(provider: ProviderId, endpoint: ProviderEndpointId) -> Self {
        Self { provider, endpoint }
    }

    /// Attribution identity for one resolved endpoint runtime: the canonical
    /// provider and the endpoint it serves.
    pub fn for_provider(provider: &ProviderRuntimeConfig) -> Self {
        Self {
            provider: provider.route_provider.clone(),
            endpoint: provider.route_endpoint.clone(),
        }
    }

    pub fn provider(&self) -> &ProviderId {
        &self.provider
    }

    pub fn endpoint(&self) -> &ProviderEndpointId {
        &self.endpoint
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.split_once('@') {
            Some((provider, endpoint)) => Some(Self {
                provider: ProviderId::parse(provider).ok()?,
                endpoint: ProviderEndpointId::parse(endpoint).ok()?,
            }),
            None => Some(Self {
                provider: ProviderId::parse(raw).ok()?,
                endpoint: ProviderEndpointId::default_endpoint(),
            }),
        }
    }
}

impl std::fmt::Display for ModelDiscoveryCacheKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.endpoint.as_str() == ProviderEndpointId::DEFAULT {
            formatter.write_str(self.provider.as_str())
        } else {
            write!(
                formatter,
                "{}@{}",
                self.provider.as_str(),
                self.endpoint.as_str()
            )
        }
    }
}

impl Serialize for ModelDiscoveryCacheKey {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ModelDiscoveryCacheKey {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!("invalid model discovery cache key {raw:?}"))
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelDiscoveryCacheFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<ModelDiscoveryCacheKey, ProviderModelDiscoveryCache>,
}

impl ModelDiscoveryCacheFile {
    /// Discovered models keyed by their full route identity. A model that two
    /// endpoints of the same provider both expose keeps two distinct entries.
    pub fn models(&self) -> HashMap<ModelRouteRef, BuiltInModelMetadata> {
        self.models_from_entries(|_, _| true)
    }

    pub fn models_from_entries(
        &self,
        mut include: impl FnMut(&ModelDiscoveryCacheKey, &ProviderModelDiscoveryCache) -> bool,
    ) -> HashMap<ModelRouteRef, BuiltInModelMetadata> {
        self.providers
            .iter()
            .filter(|(key, entry)| include(key, entry))
            .flat_map(|(key, entry)| {
                entry.models.iter().filter_map(move |model| {
                    let endpoint = model
                        .endpoint
                        .clone()
                        .unwrap_or_else(|| key.endpoint().clone());
                    // The llama-server decoder never attributes a list to a
                    // different route from the one that answered it.
                    if key.provider().as_str() == "llamacpp"
                        && (&model.model_ref.provider != key.provider()
                            || &endpoint != key.endpoint())
                    {
                        return None;
                    }
                    Some((
                        ModelRouteRef::new(
                            model.model_ref.provider.clone(),
                            endpoint,
                            model.model_ref.model.clone(),
                        ),
                        model.clone(),
                    ))
                })
            })
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModelDiscoveryCache {
    pub provider: ProviderId,
    pub fetched_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_hash: Option<String>,
    #[serde(default)]
    pub models: Vec<BuiltInModelMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDiscoveryRefreshReport {
    pub provider: ProviderId,
    pub endpoint: ProviderEndpointId,
    pub fetched_at: DateTime<Utc>,
    pub model_count: usize,
    pub cache_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelDiscoveryCacheState {
    Fresh,
    Missing,
    Stale,
    Unsupported,
    Unauthenticated,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelDiscoveryCacheStatus {
    pub provider: ProviderId,
    /// Endpoint the cached model list is owned by.
    pub endpoint: ProviderEndpointId,
    pub state: ModelDiscoveryCacheState,
    pub supports_auto_refresh: bool,
    pub credential_configured: bool,
    pub refresh_in_flight: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<u64>,
    pub ttl_seconds: u64,
    pub model_count: usize,
}

pub fn discovery_cache_path(home_dir: &Path) -> PathBuf {
    home_dir.join("model-discovery-cache.json")
}

pub fn provider_supports_model_discovery(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
) -> bool {
    effective_discovery(provider, configured).is_some()
}

pub fn provider_discovers_model_capabilities(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
) -> bool {
    effective_discovery(provider, configured)
        .is_some_and(|discovery| discovery.decoder == ModelDiscoveryDecoder::Ollama)
}

/// Why an *explicit* (operator-initiated) model discovery refresh must skip a
/// provider, or `None` when it may probe the endpoint remotely.
///
/// The cache TTL only matters for background discovery and stays with its
/// callers: an explicit refresh always probes remotely once authorized. The
/// `allowed` flag carries the caller's authorization basis. The automatic
/// path passes its full auto-discovery gate, while the manual HTTP sweep
/// passes the strict operator opt-in (declared, route-referenced, or
/// explicitly refreshed) because it names no target the way
/// `holon config models refresh --provider <id>` does.
pub fn explicit_refresh_exclusion(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
    allowed: bool,
) -> Option<&'static str> {
    if !provider_supports_model_discovery(provider, configured) {
        return Some("discovery_unsupported");
    }
    if !allowed {
        return Some("discovery_not_allowed");
    }
    if provider_model_discovery_requires_credential(provider, configured)
        && !provider.has_configured_credential()
    {
        return Some("credential_missing");
    }
    None
}

fn provider_model_discovery_requires_credential(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
) -> bool {
    effective_discovery(provider, configured)
        .is_some_and(|discovery| discovery.auth == ModelDiscoveryAuth::Required)
}

/// Effective discovery plan for one endpoint runtime.
///
/// Resolution order is fixed: explicit endpoint configuration, then the
/// provider-level default carried into `configured`, then the built-in or
/// transport default. `disabled` configuration resolves to no plan at all so an
/// operator can opt out of the transport fallback explicitly.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EffectiveDiscovery {
    auth: ModelDiscoveryAuth,
    decoder: ModelDiscoveryDecoder,
    route: EffectiveDiscoveryRoute,
}

impl EffectiveDiscovery {
    /// Built-in/transport discovery plan for a static definition.
    #[cfg(test)]
    fn builtin(definition: &ModelDiscoveryDefinition) -> Self {
        Self {
            auth: definition.auth,
            decoder: definition.decoder,
            route: EffectiveDiscoveryRoute::BuiltIn(definition.route),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EffectiveDiscoveryRoute {
    BuiltIn(ModelDiscoveryRoute),
    /// Configured path relative to the effective endpoint base URL.
    EndpointPath(String),
}

fn effective_discovery(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
) -> Option<EffectiveDiscovery> {
    if let Some(config) = configured {
        return match config.kind {
            ProviderDiscoveryKind::Disabled => None,
            ProviderDiscoveryKind::OpenAiModels => Some(EffectiveDiscovery {
                auth: ModelDiscoveryAuth::Optional,
                // Absent decoder preserves the historical OpenAI-compatible
                // default; an explicit decoder lets gateways such as Magpie opt
                // into their richer payload without changing transport.
                decoder: config
                    .decoder
                    .unwrap_or(ModelDiscoveryDecoder::OpenAiCompatible),
                route: EffectiveDiscoveryRoute::EndpointPath(
                    config.models_path().ok()?.to_string(),
                ),
            }),
        };
    }
    provider_discovery_definition(provider).map(|definition| EffectiveDiscovery {
        auth: definition.auth,
        decoder: definition.decoder,
        route: EffectiveDiscoveryRoute::BuiltIn(definition.route),
    })
}

fn provider_discovery_definition(
    provider: &ProviderRuntimeConfig,
) -> Option<&'static ModelDiscoveryDefinition> {
    // Built-in providers win: their explicit discovery definitions (when any)
    // govern response parsing and endpoint construction, so existing behavior
    // is unchanged.
    let definition_id = if provider.route_provider.as_str() == "llamacpp" {
        provider.route_provider.as_str()
    } else {
        provider.id.as_str()
    };
    if let Some(definition) = provider_definition(definition_id) {
        let discovery = definition.discovery.as_ref()?;
        debug_assert_ne!(
            definition.catalog_policy,
            ProviderCatalogPolicy::StaticOnly,
            "providers with discovery must declare a discovery catalog policy"
        );
        return Some(discovery);
    }

    // Custom OpenAI-compatible providers fall back to a transport-level default
    // so they participate in model discovery without a built-in definition.
    if provider.transport == ProviderTransportKind::OpenAiChatCompletions {
        return Some(&OPENAI_COMPATIBLE_DEFAULT_DISCOVERY);
    }

    None
}

pub fn discovery_cache_status_for_provider(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
    cache: &ModelDiscoveryCacheFile,
    ttl: Duration,
    refresh_in_flight: bool,
) -> ModelDiscoveryCacheStatus {
    let discovery = effective_discovery(provider, configured);
    let supports_auto_refresh = discovery.is_some();
    let credential_configured = provider.has_configured_credential();
    let key = ModelDiscoveryCacheKey::for_provider(provider);
    let entry = cache.providers.get(&key);
    let age = entry.and_then(|entry| {
        Utc::now()
            .signed_duration_since(entry.fetched_at)
            .to_std()
            .ok()
    });
    // A cached list is only valid for the endpoint it was fetched from. When the
    // endpoint base_url or the resolved discovery URL changes, the cached models
    // no longer describe the current gateway, so force a refresh instead of
    // trusting a list that is still within the TTL. Legacy entries without a
    // recorded source URL are treated the same way so they are re-validated once
    // against the current endpoint.
    let source_url_changed = entry.is_some_and(|entry| {
        discovery
            .as_ref()
            .and_then(|discovery| discovery_models_url(provider, discovery).ok())
            .map(|current| entry.source_url.as_deref() != Some(current.as_str()))
            .unwrap_or(false)
    });
    let state = if !supports_auto_refresh {
        ModelDiscoveryCacheState::Unsupported
    } else if provider_model_discovery_requires_credential(provider, configured)
        && !credential_configured
    {
        ModelDiscoveryCacheState::Unauthenticated
    } else if source_url_changed {
        ModelDiscoveryCacheState::Stale
    } else if let Some(age) = age {
        if age <= ttl {
            ModelDiscoveryCacheState::Fresh
        } else {
            ModelDiscoveryCacheState::Stale
        }
    } else {
        ModelDiscoveryCacheState::Missing
    };

    ModelDiscoveryCacheStatus {
        provider: provider.route_provider.clone(),
        endpoint: provider.route_endpoint.clone(),
        state,
        supports_auto_refresh,
        credential_configured,
        refresh_in_flight,
        fetched_at: entry.map(|entry| entry.fetched_at),
        age_seconds: age.map(|age| age.as_secs()),
        ttl_seconds: ttl.as_secs(),
        model_count: entry.map(|entry| entry.models.len()).unwrap_or(0),
    }
}

pub fn discovery_cache_needs_refresh(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
    cache: &ModelDiscoveryCacheFile,
    ttl: Duration,
) -> bool {
    matches!(
        discovery_cache_status_for_provider(provider, configured, cache, ttl, false).state,
        ModelDiscoveryCacheState::Missing | ModelDiscoveryCacheState::Stale
    )
}

pub fn load_discovery_cache_at(path: &Path) -> Result<ModelDiscoveryCacheFile> {
    if !path.exists() {
        return Ok(ModelDiscoveryCacheFile::default());
    }
    let contents = fs::read_to_string(path)
        .with_context(|| format!("failed to read model discovery cache {}", path.display()))?;
    let mut cache: ModelDiscoveryCacheFile = serde_json::from_str(&contents)
        .with_context(|| format!("failed to parse model discovery cache {}", path.display()))?;
    let copilot = ProviderId::parse(GITHUB_COPILOT_PROVIDER_ID)?;
    let copilot_default =
        ModelDiscoveryCacheKey::new(copilot.clone(), ProviderEndpointId::default_endpoint());
    if let Some(entry) = cache.providers.get_mut(&copilot_default) {
        for model in &mut entry.models {
            // Old Copilot caches used an absent endpoint for Chat and
            // "responses" for Responses. New entries record both explicitly.
            match model.endpoint.as_ref().map(ProviderEndpointId::as_str) {
                None => model.endpoint = Some(ProviderEndpointId::parse(COPILOT_CHAT_ENDPOINT)?),
                Some("responses") => model.endpoint = Some(ProviderEndpointId::default_endpoint()),
                _ => {}
            }
        }
    }
    Ok(cache)
}

pub fn save_discovery_cache_at(path: &Path, cache: &ModelDiscoveryCacheFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create model discovery cache dir {}",
                parent.display()
            )
        })?;
    }
    let bytes =
        serde_json::to_vec_pretty(cache).context("failed to serialize model discovery cache")?;
    fs::write(path, bytes)
        .with_context(|| format!("failed to write model discovery cache {}", path.display()))
}

pub async fn refresh_provider_models(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
    cache_path: &Path,
) -> Result<ModelDiscoveryRefreshReport> {
    let discovery = effective_discovery(provider, configured).ok_or_else(|| {
        anyhow!(
            "provider {} does not support model discovery yet",
            provider.id.as_str()
        )
    })?;

    let source_url = discovery_models_url(provider, &discovery)?;
    if discovery.decoder == ModelDiscoveryDecoder::Ollama {
        return refresh_ollama_models(provider, cache_path, source_url).await;
    }
    let mut response = provider_models_request(provider, &discovery, &source_url)
        .await?
        .send()
        .await
        .with_context(|| format!("{} model discovery request failed", provider.id.as_str()))?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED
        && discovery.auth != ModelDiscoveryAuth::Public
    {
        if let Some(auth) = discovery_oauth_auth(provider)? {
            let authorization = auth
                .refresh_authorization_header()
                .await?
                .context("OAuth model discovery refresh produced no authorization")?;
            response = provider_models_request_with_authorization(
                provider,
                &source_url,
                Some(authorization),
                discovery_redirects(&discovery),
            )?
            .send()
            .await
            .with_context(|| format!("{} model discovery request failed", provider.id.as_str()))?;
        }
    }
    let response = ensure_discovery_response(response)?
        .error_for_status()
        .with_context(|| {
            format!(
                "{} model discovery returned an error status",
                provider.id.as_str()
            )
        })?;
    let raw = response.bytes().await.with_context(|| {
        format!(
            "failed to read {} model discovery response",
            provider.id.as_str()
        )
    })?;
    let response_hash = format!("sha256:{}", sha256_hex(&raw));
    let fetched_at = Utc::now();
    let models = decode_discovered_models(provider, discovery.decoder, &raw, fetched_at)?;
    let models = attribute_discovered_models(models, provider);

    let mut cache = load_discovery_cache_at(cache_path)?;
    cache.providers.insert(
        ModelDiscoveryCacheKey::for_provider(provider),
        ProviderModelDiscoveryCache {
            provider: provider.route_provider.clone(),
            fetched_at,
            source_url: Some(source_url),
            response_hash: Some(response_hash),
            models: models.clone(),
        },
    );
    save_discovery_cache_at(cache_path, &cache)?;

    Ok(ModelDiscoveryRefreshReport {
        provider: provider.route_provider.clone(),
        endpoint: provider.route_endpoint.clone(),
        fetched_at,
        model_count: models.len(),
        cache_path: cache_path.to_path_buf(),
    })
}

/// Decode a raw model-discovery payload into catalog metadata using the given
/// decoder. This is the single payload-decoding implementation shared by the
/// async refresh path and the unit tests, so tests can exercise the decoder
/// selected by [`effective_discovery`] without a live endpoint.
fn decode_discovered_models(
    provider: &ProviderRuntimeConfig,
    decoder: ModelDiscoveryDecoder,
    raw: &[u8],
    fetched_at: DateTime<Utc>,
) -> Result<Vec<BuiltInModelMetadata>> {
    Ok(match decoder {
        ModelDiscoveryDecoder::Arcee => serde_json::from_slice::<ArceeModelsResponse>(raw)
            .context("failed to parse Arcee model discovery response")?
            .into_model_metadata(&provider.id),
        ModelDiscoveryDecoder::HuggingFace => {
            serde_json::from_slice::<HuggingFaceModelsResponse>(raw)
                .context("failed to parse Hugging Face model discovery response")?
                .into_model_metadata(&provider.id)
        }
        ModelDiscoveryDecoder::Kilo => serde_json::from_slice::<KiloModelsResponse>(raw)
            .context("failed to parse Kilo Gateway model discovery response")?
            .into_model_metadata(&provider.id),
        ModelDiscoveryDecoder::LlamaCpp => serde_json::from_slice::<LlamaCppModelsResponse>(raw)
            .context("failed to parse llama.cpp model discovery response")?
            .into_model_metadata(&provider.id),
        ModelDiscoveryDecoder::Magpie => serde_json::from_slice::<MagpieModelsResponse>(raw)
            .context("failed to parse Magpie model discovery response")?
            .into_model_metadata(&provider.id),
        ModelDiscoveryDecoder::AiApiNetwork => {
            serde_json::from_slice::<AiApiNetworkModelsResponse>(raw)
                .context("failed to parse AI API model discovery response")?
                .into_model_metadata(&provider.id)
        }
        ModelDiscoveryDecoder::Martllm => serde_json::from_slice::<MartllmModelsResponse>(raw)
            .context("failed to parse MartLLM model discovery response")?
            .into_model_metadata(&provider.id),
        ModelDiscoveryDecoder::OpenAiCompatible => {
            serde_json::from_slice::<OpenAiCompatibleModelsResponse>(raw)
                .context("failed to parse OpenAI-compatible model discovery response")?
                .into_model_metadata(&provider.id)
        }
        ModelDiscoveryDecoder::Ollama => unreachable!("Ollama discovery is handled above"),
        ModelDiscoveryDecoder::NearAi => serde_json::from_slice::<NearAiModelsResponse>(raw)
            .context("failed to parse NEAR AI model discovery response")?
            .into_model_metadata(&provider.id),
        ModelDiscoveryDecoder::OpenCodeGo => {
            let response = serde_json::from_slice::<OpenCodeGoModelsResponse>(raw)
                .context("failed to parse OpenCode Go model discovery response")?;
            // A listing with blank or duplicate IDs is structurally invalid:
            // the refresh fails and the caller keeps the last valid result.
            // An empty `data: []` is a valid, complete (empty) listing.
            let mut seen = std::collections::BTreeSet::new();
            for model in &response.data {
                let id = model.id.trim();
                if id.is_empty() || !seen.insert(id.to_string()) {
                    anyhow::bail!("invalid OpenCode Go model listing: blank or duplicate model id");
                }
            }
            response.into_model_metadata(&provider.id)
        }
        ModelDiscoveryDecoder::OpenRouter => {
            serde_json::from_slice::<OpenRouterModelsResponse>(raw)
                .context("failed to parse OpenRouter model discovery response")?
                .into_model_metadata(&provider.id)
        }
        ModelDiscoveryDecoder::Synthetic => serde_json::from_slice::<SyntheticModelsResponse>(raw)
            .context("failed to parse Synthetic model discovery response")?
            .into_model_metadata(&provider.id),
        ModelDiscoveryDecoder::TencentTokenHub => {
            serde_json::from_slice::<TencentTokenHubModelsResponse>(raw)
                .context("failed to parse Tencent TokenHub model discovery response")?
                .into_model_metadata(&provider.id)
        }
        ModelDiscoveryDecoder::TrustedRouter => {
            serde_json::from_slice::<TrustedRouterModelsResponse>(raw)
                .context("failed to parse TrustedRouter model discovery response")?
                .into_model_metadata(&provider.id)
        }
        ModelDiscoveryDecoder::Venice => serde_json::from_slice::<VeniceModelsResponse>(raw)
            .context("failed to parse Venice model discovery response")?
            .into_model_metadata(&provider.id, fetched_at),
        ModelDiscoveryDecoder::VercelAiGateway => {
            serde_json::from_slice::<VercelModelsResponse>(raw)
                .context("failed to parse Vercel AI Gateway model discovery response")?
                .into_model_metadata(&provider.id)
        }
    })
}

async fn provider_models_request(
    provider: &ProviderRuntimeConfig,
    discovery: &EffectiveDiscovery,
    source_url: &str,
) -> Result<reqwest::RequestBuilder> {
    let authorization = match discovery.auth {
        ModelDiscoveryAuth::Public => None,
        ModelDiscoveryAuth::Required | ModelDiscoveryAuth::Optional => {
            if let Some(auth) = discovery_oauth_auth(provider)? {
                auth.resolve_authorization_header().await?
            } else {
                provider
                    .credential
                    .as_ref()
                    .map(|value| format!("Bearer {value}"))
            }
        }
    };
    provider_models_request_with_authorization(
        provider,
        source_url,
        authorization,
        discovery_redirects(discovery),
    )
}

fn provider_models_request_with_authorization(
    provider: &ProviderRuntimeConfig,
    source_url: &str,
    authorization: Option<String>,
    redirects: DiscoveryRedirects,
) -> Result<reqwest::RequestBuilder> {
    // Discovery is a small metadata GET. Both a hop cap and a request timeout
    // are required: a custom redirect policy does not inherit reqwest's
    // built-in hop limit, and an unresponsive gateway must not keep a refresh
    // slot (and the in-flight guard) occupied forever.
    let mut client = reqwest::Client::builder()
        .user_agent("holon-model-discovery")
        .timeout(DISCOVERY_REQUEST_TIMEOUT);
    if redirects == DiscoveryRedirects::None {
        client = client.redirect(reqwest::redirect::Policy::none());
    } else if redirects == DiscoveryRedirects::SameOrigin {
        // A configured discovery request must never follow a redirect onto a
        // different host: the endpoint base URL owns the request target.
        let endpoint_origin = reqwest::Url::parse(source_url).ok().map(|url| url.origin());
        client =
            client.redirect(reqwest::redirect::Policy::custom(
                move |attempt| match endpoint_origin.as_ref() {
                    // `Policy::custom` bypasses reqwest's own hop limit, so the
                    // cap has to live in the callback to keep same-origin
                    // redirect cycles from looping indefinitely.
                    _ if attempt.previous().len() > DISCOVERY_REDIRECT_LIMIT => attempt.error(
                        anyhow!("model discovery exceeded {DISCOVERY_REDIRECT_LIMIT} redirects"),
                    ),
                    Some(origin) if &attempt.url().origin() == origin => attempt.follow(),
                    _ => attempt.stop(),
                },
            ));
    }
    let mut request = client
        .build()
        .context("failed to build model discovery HTTP client")?
        .get(source_url);
    // Discovery is part of the same provider request, so the configured
    // provider headers apply here too (for example the Copilot integration
    // identity).
    for (name, value) in provider.headers.iter() {
        request = request.header(name, value);
    }
    if let Some(authorization) = authorization {
        request = request.header(reqwest::header::AUTHORIZATION, authorization);
    }
    Ok(request)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiscoveryRedirects {
    Standard,
    SameOrigin,
    None,
}

fn discovery_redirects(discovery: &EffectiveDiscovery) -> DiscoveryRedirects {
    if discovery.decoder == ModelDiscoveryDecoder::LlamaCpp {
        DiscoveryRedirects::None
    } else if matches!(discovery.route, EffectiveDiscoveryRoute::EndpointPath(_)) {
        DiscoveryRedirects::SameOrigin
    } else {
        DiscoveryRedirects::Standard
    }
}

/// A stopped redirect must surface as a discovery failure instead of a 3xx body.
fn ensure_discovery_response(response: reqwest::Response) -> Result<reqwest::Response> {
    if response.status().is_redirection() {
        return Err(anyhow!("model discovery redirect was not followed"));
    }
    Ok(response)
}

/// Inspect only the model list at the selected llama-server. No redirect,
/// credential refresh, secondary request, or cache write is permitted.
pub async fn probe_llamacpp_models(
    provider: &ProviderRuntimeConfig,
) -> Result<Vec<BuiltInModelMetadata>, LlamaCppProbeFailure> {
    use LlamaCppProbeFailure as Failure;

    let url = llamacpp_models_url(&provider.base_url).map_err(|_| Failure::InvalidAddress)?;
    let authorization = match provider.credential.as_deref() {
        Some(value) => {
            // Read only the current access token; never refresh or send the
            // structured OAuth document as a bearer credential.
            let current = if matches!(
                (provider.auth.source, provider.auth.kind),
                (CredentialSource::AuthProfile, CredentialKind::OAuth)
            ) {
                let profile = provider
                    .auth
                    .profile
                    .as_deref()
                    .unwrap_or(provider.id.as_str());
                crate::auth::oauth_profile_material_credential(value, profile)
                    .map_err(|_| Failure::Request)?
            } else {
                None
            };
            let token = current
                .as_ref()
                .map_or(value, |credential| credential.access_token.as_str());
            Some(format!("Bearer {token}"))
        }
        None => None,
    };
    let request = provider_models_request_with_authorization(
        provider,
        &url,
        authorization,
        DiscoveryRedirects::None,
    )
    .map_err(|_| Failure::Request)?;
    let response = request.send().await.map_err(|error| {
        if error.is_connect() || error.is_timeout() {
            Failure::Connection
        } else if error.is_builder() {
            Failure::Request
        } else {
            Failure::Interface
        }
    })?;
    if !response.status().is_success() {
        return Err(Failure::HttpStatus(response.status().as_u16()));
    }
    let raw = response.bytes().await.map_err(|_| Failure::Interface)?;
    let models =
        decode_discovered_models(provider, ModelDiscoveryDecoder::LlamaCpp, &raw, Utc::now())
            .map_err(|_| Failure::Interface)?;
    Ok(attribute_discovered_models(models, provider))
}

/// Safe diagnostic detail: never include upstream response bodies, configured
/// headers, or the URL from a nested transport error.
#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum LlamaCppProbeFailure {
    #[error("expected an HTTP(S) llama-server base_url without a query or fragment")]
    InvalidAddress,
    #[error("could not construct the model-list request")]
    Request,
    #[error("could not connect to llama-server or the request timed out")]
    Connection,
    #[error("unexpected llama-server model-list response")]
    Interface,
    #[error("model-list request returned HTTP {0}")]
    HttpStatus(u16),
}

impl LlamaCppProbeFailure {
    pub fn kind(self) -> &'static str {
        match self {
            Self::InvalidAddress | Self::Request => "configuration",
            Self::Connection => "connection",
            Self::Interface | Self::HttpStatus(_) => "interface",
        }
    }
}

/// Discovery shares chat's refresh-and-persist lifecycle for managed OAuth
/// profiles; legacy opaque credentials keep their static bearer behavior.
fn discovery_oauth_auth(provider: &ProviderRuntimeConfig) -> Result<Option<OpenAiBearerAuth>> {
    let Some(credential) = provider.credential.as_deref() else {
        return Ok(None);
    };
    if !matches!(
        (provider.auth.source, provider.auth.kind),
        (CredentialSource::AuthProfile, CredentialKind::OAuth)
    ) {
        return Ok(None);
    }
    let profile = provider
        .auth
        .profile
        .as_deref()
        .unwrap_or_else(|| provider.id.as_str());
    // Only legacy opaque tokens may bypass material parsing. Malformed
    // structured documents fail closed before any credential is sent.
    let Some(_) = crate::auth::oauth_profile_material_credential(credential, profile)? else {
        return Ok(None);
    };
    OpenAiBearerAuth::from_runtime_config(provider, build_oauth_http_client()?).map(Some)
}

#[doc(hidden)]
pub fn provider_models_url(
    provider: &ProviderRuntimeConfig,
    configured: Option<&ProviderDiscoveryConfig>,
) -> Result<String> {
    let discovery = effective_discovery(provider, configured).ok_or_else(|| {
        anyhow!(
            "provider {} does not support model discovery yet",
            provider.id.as_str()
        )
    })?;
    discovery_models_url(provider, &discovery)
}

fn discovery_models_url(
    provider: &ProviderRuntimeConfig,
    discovery: &EffectiveDiscovery,
) -> Result<String> {
    match &discovery.route {
        EffectiveDiscoveryRoute::BuiltIn(route) => match route {
            ModelDiscoveryRoute::Fixed(url) => Ok((*url).to_string()),
            ModelDiscoveryRoute::OpenAiCompatible => {
                openai_compatible_models_url(&provider.base_url)
            }
            ModelDiscoveryRoute::Ollama => ollama_tags_url(&provider.base_url),
            ModelDiscoveryRoute::OpenAiV1
                if discovery.decoder == ModelDiscoveryDecoder::LlamaCpp =>
            {
                llamacpp_models_url(&provider.base_url)
            }
            ModelDiscoveryRoute::OpenAiV1 => openai_v1_models_url(&provider.base_url),
            ModelDiscoveryRoute::Venice => venice_models_url(&provider.base_url),
            ModelDiscoveryRoute::VercelAiGateway => vercel_models_url(&provider.base_url),
        },
        EffectiveDiscoveryRoute::EndpointPath(path) => {
            endpoint_relative_models_url(&provider.base_url, path)
        }
    }
}

/// Join a validated endpoint-relative discovery path onto the endpoint base URL.
///
/// The path is appended to the base path, so `https://gw/v1` plus `/models`
/// resolves to `https://gw/v1/models`. Scheme and host always come from the
/// endpoint base URL, which is what keeps a declared path from escaping the
/// endpoint.
fn endpoint_relative_models_url(base_url: &str, path: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(base_url)
        .with_context(|| format!("invalid provider base_url {base_url:?}"))?;
    let origin = url.origin();
    let base_path = url.path().trim_end_matches('/').to_string();
    url.set_path(&format!("{base_path}{path}"));
    // The declared path owns the whole model-list request target. A base URL
    // query belongs to inference requests (for example `?api-version=`), so it
    // is not carried into the metadata GET; gateways that need extra query
    // parameters there must rely on the transport default or a declared
    // catalog instead.
    url.set_query(None);
    url.set_fragment(None);
    if url.origin() != origin {
        return Err(anyhow!(
            "discovery path {path:?} escapes the endpoint base URL {base_url:?}"
        ));
    }
    Ok(url.to_string())
}

/// Attribute decoded models to this endpoint's canonical provider and endpoint.
///
/// Endpoint identity is part of a model's internal ownership, so two endpoints
/// of the same gateway that expose the same model id keep separate entries
/// instead of overwriting each other.
fn attribute_discovered_models(
    mut models: Vec<BuiltInModelMetadata>,
    provider: &ProviderRuntimeConfig,
) -> Vec<BuiltInModelMetadata> {
    for model in &mut models {
        model.model_ref.provider = provider.route_provider.clone();
        if model.endpoint.is_none()
            && provider.route_endpoint.as_str() != ProviderEndpointId::DEFAULT
        {
            model.endpoint = Some(provider.route_endpoint.clone());
        }
    }
    models
}

fn ollama_tags_url(base_url: &str) -> Result<String> {
    ollama_api_url(base_url, OLLAMA_TAGS_PATH)
}

fn ollama_show_url(base_url: &str) -> Result<String> {
    ollama_api_url(base_url, OLLAMA_SHOW_PATH)
}

fn ollama_api_url(base_url: &str, api_path: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(base_url)
        .with_context(|| format!("invalid Ollama base_url {base_url:?}"))?;
    let path = url.path().trim_end_matches('/');
    let path = path
        .strip_suffix("/v1")
        .unwrap_or(path)
        .trim_end_matches('/');
    url.set_path(&format!("{path}{api_path}"));
    Ok(url.to_string())
}

async fn refresh_ollama_models(
    provider: &ProviderRuntimeConfig,
    cache_path: &Path,
    source_url: String,
) -> Result<ModelDiscoveryRefreshReport> {
    let client = reqwest::Client::builder()
        .user_agent("holon-model-discovery")
        .build()
        .context("failed to build model discovery HTTP client")?;
    let request = client.get(&source_url);
    let request = if let Some(credential) = provider.credential.as_deref() {
        request.bearer_auth(credential)
    } else {
        request
    };
    let raw = request
        .send()
        .await
        .with_context(|| format!("{} model discovery request failed", provider.id.as_str()))?
        .error_for_status()
        .with_context(|| {
            format!(
                "{} model discovery returned an error status",
                provider.id.as_str()
            )
        })?
        .bytes()
        .await
        .context("failed to read Ollama tags response")?;
    let mut tags = serde_json::from_slice::<OllamaTagsResponse>(&raw)
        .context("failed to parse Ollama tags response")?;
    tags.models
        .sort_by(|left, right| left.name.cmp(&right.name));
    tags.models.dedup_by(|left, right| left.name == right.name);

    let show_url = ollama_show_url(&provider.base_url)?;
    let mut models = Vec::new();
    let mut show_failure_count = 0_usize;
    let mut first_show_failure = None;
    for tagged in tags.models {
        let name = tagged.name.trim();
        if name.is_empty() {
            continue;
        }
        match fetch_ollama_model(&client, provider, &show_url, name).await {
            Ok(model) => models.push(model),
            Err(error) => {
                show_failure_count += 1;
                first_show_failure.get_or_insert_with(|| format!("{error:#}"));
                tracing::warn!(
                    provider = provider.id.as_str(),
                    model = name,
                    error = ?error,
                    "skipping Ollama model whose show request failed"
                );
            }
        }
    }
    if models.is_empty() && show_failure_count > 0 {
        return Err(anyhow!(
            "all {show_failure_count} Ollama model show requests failed for provider {}; first failure: {}",
            provider.id.as_str(),
            first_show_failure.as_deref().unwrap_or("unknown error")
        ));
    }
    models.sort_by(|left, right| left.model_ref.model.cmp(&right.model_ref.model));
    let models = attribute_discovered_models(models, provider);

    let response_hash = format!(
        "sha256:{}",
        sha256_hex(
            &serde_json::to_vec(&models)
                .context("failed to serialize Ollama discovery result for hashing")?
        )
    );
    let fetched_at = Utc::now();
    let mut cache = load_discovery_cache_at(cache_path)?;
    cache.providers.insert(
        ModelDiscoveryCacheKey::for_provider(provider),
        ProviderModelDiscoveryCache {
            provider: provider.route_provider.clone(),
            fetched_at,
            source_url: Some(source_url),
            response_hash: Some(response_hash),
            models: models.clone(),
        },
    );
    save_discovery_cache_at(cache_path, &cache)?;

    Ok(ModelDiscoveryRefreshReport {
        provider: provider.route_provider.clone(),
        endpoint: provider.route_endpoint.clone(),
        fetched_at,
        model_count: models.len(),
        cache_path: cache_path.to_path_buf(),
    })
}

async fn fetch_ollama_model(
    client: &reqwest::Client,
    provider: &ProviderRuntimeConfig,
    show_url: &str,
    name: &str,
) -> Result<BuiltInModelMetadata> {
    let request = client
        .post(show_url)
        .json(&OllamaShowRequest { model: name });
    let request = if let Some(credential) = provider.credential.as_deref() {
        request.bearer_auth(credential)
    } else {
        request
    };
    let raw = request
        .send()
        .await
        .with_context(|| format!("Ollama show request failed for model {name:?}"))?
        .error_for_status()
        .with_context(|| format!("Ollama show returned an error status for model {name:?}"))?
        .bytes()
        .await
        .with_context(|| format!("failed to read Ollama show response for model {name:?}"))?;
    let show = serde_json::from_slice::<OllamaShowResponse>(&raw)
        .with_context(|| format!("failed to parse Ollama show response for model {name:?}"))?;
    Ok(show.into_model_metadata(&provider.id, name))
}

#[derive(Debug, Deserialize)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaTaggedModel>,
}

#[derive(Debug, Deserialize)]
struct OllamaTaggedModel {
    name: String,
}

#[derive(Serialize)]
struct OllamaShowRequest<'a> {
    model: &'a str,
}

#[derive(Debug, Deserialize)]
struct OllamaShowResponse {
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    model_info: BTreeMap<String, serde_json::Value>,
}

impl OllamaShowResponse {
    fn into_model_metadata(self, provider: &ProviderId, model: &str) -> BuiltInModelMetadata {
        let has_capability = |expected: &str| {
            self.capabilities
                .iter()
                .any(|capability| capability.eq_ignore_ascii_case(expected))
        };
        let context_window_tokens = self
            .model_info
            .iter()
            .filter(|(key, _)| key.ends_with(".context_length"))
            .filter_map(|(_, value)| {
                value
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .or_else(|| value.as_str().and_then(|value| value.parse::<usize>().ok()))
            })
            .max();
        BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), model.to_string()),
            display_name: model.to_string(),
            description: "Remote discovered Ollama model.".to_string(),
            context_window_tokens,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: None,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input: has_capability("vision"),
                supports_reasoning: has_capability("thinking"),
                // Ollama's `tools` capability does not imply parallel tool calls.
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        }
    }
}

fn llamacpp_models_url(base_url: &str) -> Result<String> {
    let url = reqwest::Url::parse(base_url).map_err(|_| LlamaCppProbeFailure::InvalidAddress)?;
    // llama-server's router recognizes `?reload=1` on GET /v1/models.
    // Never let a query on base_url turn a read into an update or unload.
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(LlamaCppProbeFailure::InvalidAddress.into());
    }
    Ok(append_openai_v1_models_path(url))
}

fn openai_v1_models_url(base_url: &str) -> Result<String> {
    let url = reqwest::Url::parse(base_url)
        .with_context(|| format!("invalid OpenAI-compatible base_url {base_url:?}"))?;
    Ok(append_openai_v1_models_path(url))
}

fn append_openai_v1_models_path(mut url: reqwest::Url) -> String {
    let path = url.path().trim_end_matches('/');
    // LiteLLM commonly omits `/v1`; avoid duplicating it for providers that include it.
    if path.ends_with("/v1") {
        url.set_path(&format!("{path}/models"));
    } else {
        url.set_path(&format!("{path}/v1/models"));
    }
    url.to_string()
}

fn venice_models_url(base_url: &str) -> Result<String> {
    Ok(format!(
        "{}?type=text",
        openai_compatible_models_url(base_url)?
    ))
}

fn openai_compatible_models_url(base_url: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(base_url)
        .with_context(|| format!("invalid OpenAI-compatible base_url {base_url:?}"))?;
    let path = url.path().trim_end_matches('/');
    url.set_path(&format!("{path}{OPENAI_COMPATIBLE_MODELS_PATH}"));
    Ok(url.to_string())
}

fn vercel_models_url(base_url: &str) -> Result<String> {
    // `base_url` is the gateway root (optionally with a deployment prefix), not a `/v1` API URL.
    let mut url = reqwest::Url::parse(base_url)
        .with_context(|| format!("invalid Vercel AI Gateway base_url {base_url:?}"))?;
    let path = url.path().trim_end_matches('/');
    url.set_path(&format!("{path}/v1/models"));
    Ok(url.to_string())
}

#[derive(Debug, Deserialize)]
struct MagpieModelsResponse {
    #[serde(default)]
    data: Vec<MagpieModel>,
}

impl MagpieModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| left.model_ref.model.cmp(&right.model_ref.model));
        models
    }
}

#[derive(Debug, Deserialize)]
struct MagpieModel {
    #[serde(default)]
    id: serde_json::Value,
    #[serde(default)]
    display_name: serde_json::Value,
    #[serde(default)]
    owned_by: serde_json::Value,
    #[serde(default)]
    reasoning: serde_json::Value,
    #[serde(default)]
    supported_reasoning_levels: serde_json::Value,
    #[serde(default)]
    reasoning_levels: serde_json::Value,
    #[serde(default)]
    context_window: serde_json::Value,
    #[serde(default)]
    context_length: serde_json::Value,
    #[serde(default)]
    max_output_tokens: serde_json::Value,
    #[serde(default)]
    modalities: serde_json::Value,
    #[serde(default)]
    kind: serde_json::Value,
}

impl MagpieModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = magpie_string(&self.id)?;
        if let Some(kind) = magpie_string(&self.kind) {
            if !kind.eq_ignore_ascii_case("chat") {
                return None;
            }
        }

        let display_name = magpie_string(&self.display_name).unwrap_or(id).to_string();
        let description = magpie_string(&self.owned_by)
            .map(|owned_by| format!("Magpie catalog (provider: {owned_by})"))
            .unwrap_or_else(|| "Magpie catalog.".to_string());
        let context_window_tokens = magpie_positive_usize(&self.context_window)
            .or_else(|| magpie_positive_usize(&self.context_length));
        let reasoning_effort_options =
            magpie_supported_reasoning_levels(&self.supported_reasoning_levels)
                .or_else(|| magpie_string_list(&self.reasoning_levels))
                .unwrap_or_default();
        let supports_reasoning =
            self.reasoning.as_bool().unwrap_or(false) || !reasoning_effort_options.is_empty();
        let capabilities = ModelCapabilityFlags {
            image_input: magpie_modalities_contain_image(&self.modalities, "input"),
            image_generation: magpie_modalities_contain_image(&self.modalities, "output"),
            supports_reasoning,
            ..ModelCapabilityFlags::default()
        };

        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description,
            context_window_tokens,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: magpie_positive_u32(&self.max_output_tokens),
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities,
            reasoning_effort_options,
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

fn magpie_string(value: &serde_json::Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn magpie_positive_usize(value: &serde_json::Value) -> Option<usize> {
    value
        .as_u64()
        .filter(|value| *value > 0)
        .and_then(|value| usize::try_from(value).ok())
}

fn magpie_positive_u32(value: &serde_json::Value) -> Option<u32> {
    value
        .as_u64()
        .filter(|value| *value > 0)
        .and_then(|value| u32::try_from(value).ok())
}

fn magpie_modalities_contain_image(value: &serde_json::Value, key: &str) -> bool {
    value
        .as_object()
        .and_then(|modalities| modalities.get(key))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|modalities| {
            modalities.iter().any(|modality| {
                magpie_string(modality)
                    .is_some_and(|modality| modality.eq_ignore_ascii_case("image"))
            })
        })
}

fn magpie_supported_reasoning_levels(value: &serde_json::Value) -> Option<Vec<String>> {
    let mut options = Vec::new();
    for effort in value
        .as_array()?
        .iter()
        .filter_map(|level| level.as_object())
        .filter_map(|level| level.get("effort"))
        .filter_map(magpie_string)
    {
        if !options.iter().any(|option| option == effort) {
            options.push(effort.to_string());
        }
    }
    (!options.is_empty()).then_some(options)
}

fn magpie_string_list(value: &serde_json::Value) -> Option<Vec<String>> {
    let mut options = Vec::new();
    for option in value.as_array()?.iter().filter_map(magpie_string) {
        if !options.iter().any(|existing| existing == option) {
            options.push(option.to_string());
        }
    }
    (!options.is_empty()).then_some(options)
}

#[derive(Debug, Deserialize)]
struct LlamaCppModelsResponse {
    data: Vec<LlamaCppModel>,
}

#[derive(Debug, Deserialize)]
struct LlamaCppModel {
    id: String,
    meta: Option<LlamaCppModelMeta>,
    architecture: Option<LlamaCppModelArchitecture>,
}

#[derive(Debug, Default, Deserialize)]
struct LlamaCppModelMeta {
    n_params: Option<u64>,
    n_ctx_train: Option<usize>,
    n_ctx: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct LlamaCppModelArchitecture {
    input_modalities: Option<Vec<String>>,
    output_modalities: Option<Vec<String>>,
}

impl LlamaCppModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models: Vec<_> = self
            .data
            .into_iter()
            .filter_map(|model| {
                let id = model.id.trim();
                if id.is_empty() {
                    return None;
                }
                let meta = model.meta.unwrap_or_default();
                let context_window_tokens = meta.n_ctx.filter(|&tokens| tokens > 0);
                let architecture = model.architecture.unwrap_or_default();
                let advertised = AdvertisedModelMetadata {
                    n_params: meta.n_params,
                    n_ctx_train: meta.n_ctx_train,
                    input_modalities: architecture.input_modalities,
                    output_modalities: architecture.output_modalities,
                };
                Some(BuiltInModelMetadata {
                    advertised_metadata: (advertised != AdvertisedModelMetadata::default())
                        .then_some(advertised),
                    model_ref: ModelRef::new(provider.clone(), id),
                    display_name: id.to_string(),
                    description: "Model discovered from llama-server.".to_string(),
                    context_window_tokens,
                    effective_context_window_percent: 95,
                    auto_compact_token_limit: None,
                    default_max_output_tokens: None,
                    max_output_tokens_upper_limit: None,
                    default_verbosity: None,
                    tool_output_truncation_estimated_tokens: None,
                    capabilities: ModelCapabilityFlags::default(),
                    reasoning_effort_options: Vec::new(),
                    source: ModelMetadataSource::RemoteDiscovered,
                    endpoint: None,
                })
            })
            .collect();
        models.sort_by(|left, right| left.model_ref.model.cmp(&right.model_ref.model));
        models
    }
}

#[derive(Debug, Deserialize)]
struct OpenAiCompatibleModelsResponse {
    #[serde(default)]
    data: Vec<OpenAiCompatibleModel>,
}

impl OpenAiCompatibleModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| left.model_ref.model.cmp(&right.model_ref.model));
        models
    }
}

#[derive(Debug, Deserialize)]
struct OpenAiCompatibleModel {
    id: String,
    #[serde(default)]
    supported_endpoints: Vec<String>,
    #[serde(default)]
    meta: Option<serde_json::Value>,
}

impl OpenAiCompatibleModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        // Only Copilot uses supported_endpoints to select a transport. Record
        // its default explicitly to distinguish it from old cached Chat models.
        let endpoint = (provider.as_str() == GITHUB_COPILOT_PROVIDER_ID).then(|| {
            if self
                .supported_endpoints
                .iter()
                .any(|endpoint| endpoint == "/responses")
            {
                ProviderEndpointId::default_endpoint()
            } else {
                ProviderEndpointId::parse(COPILOT_CHAT_ENDPOINT)
                    .expect("valid Copilot chat-completions endpoint id")
            }
        });
        let context_window_tokens = self
            .meta
            .as_ref()
            .and_then(|meta| meta.get("n_ctx"))
            .and_then(serde_json::Value::as_u64)
            .filter(|&tokens| tokens > 0)
            .and_then(|tokens| usize::try_from(tokens).ok());
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name: id.to_string(),
            description: "Remote discovered OpenAI-compatible model.".to_string(),
            context_window_tokens,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: None,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags::default(),
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint,
        })
    }
}

#[derive(Debug, Deserialize)]
struct TencentTokenHubModelsResponse {
    #[serde(default)]
    data: Vec<TencentTokenHubModel>,
}

impl TencentTokenHubModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| left.model_ref.model.cmp(&right.model_ref.model));
        models
    }
}

#[derive(Debug, Deserialize)]
struct TencentTokenHubModel {
    id: String,
}

impl TencentTokenHubModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if !is_tencent_tokenhub_model_id(id) {
            return None;
        }
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name: id.to_string(),
            description:
                "Remote discovered Tencent TokenHub model confirmed by the official model table."
                    .to_string(),
            context_window_tokens: None,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: None,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags::default(),
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct VeniceModelsResponse {
    #[serde(default)]
    data: Vec<VeniceModel>,
}

impl VeniceModelsResponse {
    fn into_model_metadata(
        self,
        provider: &ProviderId,
        now: DateTime<Utc>,
    ) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider, now))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct VeniceModel {
    id: String,
    #[serde(rename = "type")]
    model_type: String,
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    model_spec: VeniceModelSpec,
}

#[derive(Debug, Default, Deserialize)]
struct VeniceModelSpec {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, rename = "availableContextTokens")]
    available_context_tokens: Option<usize>,
    #[serde(default, rename = "maxCompletionTokens")]
    max_completion_tokens: Option<u32>,
    #[serde(default)]
    offline: bool,
    #[serde(default)]
    capabilities: VeniceModelCapabilities,
    #[serde(default)]
    deprecation: Option<VeniceModelDeprecation>,
}

#[derive(Debug, Default, Deserialize)]
struct VeniceModelCapabilities {
    #[serde(default, rename = "supportsVision")]
    supports_vision: bool,
    #[serde(default, rename = "supportsReasoning")]
    supports_reasoning: bool,
    #[serde(default, rename = "supportsReasoningEffort")]
    supports_reasoning_effort: bool,
    #[serde(default, rename = "reasoningEffortOptions")]
    reasoning_effort_options: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct VeniceModelDeprecation {
    #[serde(default, rename = "removesAt")]
    removes_at: Option<DateTime<Utc>>,
}

impl VeniceModel {
    fn into_model_metadata(
        self,
        provider: &ProviderId,
        now: DateTime<Utc>,
    ) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        // Exclude models at or past their removal time.
        if id.is_empty()
            || self.model_type != "text"
            || self.model_spec.offline
            || self
                .model_spec
                .deprecation
                .as_ref()
                .and_then(|deprecation| deprecation.removes_at)
                .is_some_and(|removes_at| removes_at <= now)
        {
            return None;
        }
        let display_name = self
            .model_spec
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let description = self
            .model_spec
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("Remote discovered Venice text model metadata.")
            .to_string();
        let reasoning_effort_options = self
            .model_spec
            .capabilities
            .supports_reasoning_effort
            .then_some(self.model_spec.capabilities.reasoning_effort_options)
            .unwrap_or_default();
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description,
            context_window_tokens: self
                .model_spec
                .available_context_tokens
                .or(self.context_length),
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: self.model_spec.max_completion_tokens,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input: self.model_spec.capabilities.supports_vision,
                supports_reasoning: self.model_spec.capabilities.supports_reasoning,
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options,
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct OpenCodeGoModelsResponse {
    #[serde(default)]
    data: Vec<OpenCodeGoModel>,
}

impl OpenCodeGoModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| left.model_ref.model.cmp(&right.model_ref.model));
        models
    }
}

#[derive(Debug, Deserialize)]
struct OpenCodeGoModel {
    id: String,
    #[serde(default)]
    api: BTreeMap<String, OpenCodeGoApi>,
    #[serde(default)]
    modalities: OpenCodeGoModalities,
    #[serde(default)]
    capabilities: OpenCodeGoCapabilities,
    #[serde(default)]
    limit: OpenCodeGoLimit,
}

#[derive(Debug, Deserialize)]
struct OpenCodeGoApi {
    base_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OpenCodeGoModalities {
    #[serde(default)]
    input: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OpenCodeGoCapabilities {
    #[serde(default)]
    reasoning: OpenCodeGoReasoning,
}

#[derive(Debug, Default, Deserialize)]
struct OpenCodeGoReasoning {
    #[serde(default)]
    supported: bool,
    #[serde(default)]
    effort: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OpenCodeGoLimit {
    context: Option<usize>,
    output: Option<u32>,
}

impl OpenCodeGoModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        // Membership comes from the listing alone and is separate from
        // callability. A protocol is confirmed only when the listing declares
        // it and its base_url matches the registered Go endpoint for that
        // protocol; protocols are never mixed even when they share a base.
        // Ambiguous or unconfirmed entries keep their metadata (membership)
        // but carry no default preference; they stay usable only through
        // explicitly reviewed translated routes.
        // `responses` is deliberately absent: no `opencode-go@responses`
        // endpoint is registered, so the Chat base must not confirm the
        // Responses protocol. Responses-only models stay members without
        // native limits until a real responses endpoint is registered.
        let chat_protocols = [
            ("messages", "opencode-go-messages", "messages"),
            ("chat-completions", "opencode-go", "default"),
        ];
        let confirmed = chat_protocols
            .iter()
            .filter(|(api, definition, _)| {
                self.api.get(*api).is_some_and(|declared| {
                    provider_definition(definition).is_some_and(|definition| {
                        declared.base_url.as_deref() == Some(definition.default_base_url)
                    })
                })
            })
            .map(|(_, _, endpoint)| *endpoint)
            .collect::<Vec<&str>>();
        let native = confirmed.len() == 1;
        let endpoint = if let [only] = confirmed.as_slice() {
            ((*only != "default") as bool)
                .then(|| ProviderEndpointId::parse(*only).expect("valid OpenCode Go endpoint id"))
        } else {
            None
        };
        // Global fields describe the published native API only; translated
        // text routes use their own conservative catalog policy.
        let supports_reasoning = native && self.capabilities.reasoning.supported;
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name: id.to_string(),
            description:
                "Remote discovered OpenCode Go model; membership follows the listing. A route is confirmed only for a declared protocol whose base_url matches the registered Go endpoint; otherwise the model is a member but not callable by default."
                    .to_string(),
            context_window_tokens: native.then_some(self.limit.context).flatten().filter(|v| *v > 0),
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: native.then_some(self.limit.output).flatten().filter(|v| *v > 0),
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input: native && self.modalities.input.iter().any(|input| {
                    input == "image" || input.starts_with("image/")
                }),
                supports_reasoning,
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: if supports_reasoning {
                self.capabilities.reasoning.effort
            } else {
                Vec::new()
            },
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint,
        })
    }
}

#[derive(Debug, Deserialize)]
struct ArceeModelsResponse {
    #[serde(default)]
    data: Vec<ArceeModel>,
}

impl ArceeModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct ArceeModel {
    id: String,
}

impl ArceeModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        let (display_name, context_window_tokens) = match id {
            "trinity-mini" => ("Trinity Mini 26B", Some(131_072)),
            "trinity-large-preview" => ("Trinity Large Preview", Some(131_072)),
            _ => (id, None),
        };
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name: display_name.to_string(),
            description: "Remote discovered Arcee hosted model metadata.".to_string(),
            context_window_tokens,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: None,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags::default(),
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct HuggingFaceModelsResponse {
    #[serde(default)]
    data: Vec<HuggingFaceModel>,
}

impl HuggingFaceModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct HuggingFaceModel {
    id: String,
    #[serde(default)]
    architecture: Option<HuggingFaceArchitecture>,
    #[serde(default)]
    providers: Vec<HuggingFaceProvider>,
}

#[derive(Debug, Deserialize)]
struct HuggingFaceArchitecture {
    #[serde(default)]
    input_modalities: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct HuggingFaceProvider {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    context_length: Option<usize>,
}

impl HuggingFaceModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let live_providers = self
            .providers
            .iter()
            .filter(|route| route.status.as_deref() == Some("live"))
            .collect::<Vec<_>>();
        if live_providers.is_empty() {
            return None;
        }
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        let image_input = self.architecture.as_ref().is_some_and(|architecture| {
            architecture
                .input_modalities
                .iter()
                .any(|modality| modality.eq_ignore_ascii_case("image"))
        });
        let gpt_oss = matches!(id, "openai/gpt-oss-120b" | "openai/gpt-oss-20b");
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name: id.to_string(),
            description: "Remote discovered Hugging Face Inference Providers chat model metadata."
                .to_string(),
            context_window_tokens: live_providers
                .into_iter()
                .filter_map(|route| route.context_length)
                .max(),
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: None,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input,
                supports_reasoning: gpt_oss,
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: if gpt_oss {
                vec!["low".into(), "medium".into(), "high".into()]
            } else {
                Vec::new()
            },
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct OpenRouterModelsResponse {
    #[serde(default)]
    data: Vec<OpenRouterModel>,
}

impl OpenRouterModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct OpenRouterModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    architecture: Option<OpenRouterArchitecture>,
    #[serde(default)]
    top_provider: Option<OpenRouterTopProvider>,
    #[serde(default)]
    supported_parameters: Vec<String>,
    #[serde(default)]
    reasoning: Option<OpenRouterReasoning>,
}

#[derive(Debug, Deserialize)]
struct OpenRouterReasoning {
    #[serde(default)]
    mandatory: bool,
    #[serde(default)]
    default_enabled: bool,
    #[serde(default)]
    supported_efforts: Vec<String>,
}

impl OpenRouterModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        let display_name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let description = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("Remote discovered OpenRouter model metadata.")
            .to_string();
        let max_output_tokens_upper_limit = self
            .top_provider
            .as_ref()
            .and_then(|provider| provider.max_completion_tokens);
        let image_input = self
            .architecture
            .as_ref()
            .map(|architecture| {
                architecture
                    .input_modalities
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case("image"))
            })
            .unwrap_or(false);
        let supports_reasoning = self
            .supported_parameters
            .iter()
            .any(|parameter| parameter == "reasoning")
            || self.reasoning.as_ref().is_some_and(|reasoning| {
                reasoning.mandatory
                    || reasoning.default_enabled
                    || !reasoning.supported_efforts.is_empty()
            });
        let reasoning_effort_options = self
            .reasoning
            .as_ref()
            .filter(|_| {
                self.supported_parameters
                    .iter()
                    .any(|parameter| parameter == "reasoning_effort")
            })
            .map(|reasoning| reasoning.supported_efforts.clone())
            .unwrap_or_default();
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description,
            context_window_tokens: self.context_length,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input,
                supports_reasoning,
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options,
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct TrustedRouterModelsResponse {
    #[serde(default)]
    data: Vec<TrustedRouterModel>,
}

impl TrustedRouterModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct TrustedRouterModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    architecture: Option<OpenRouterArchitecture>,
    #[serde(default)]
    top_provider: Option<OpenRouterTopProvider>,
    #[serde(default)]
    supported_parameters: Vec<String>,
    #[serde(default)]
    reasoning: Option<OpenRouterReasoning>,
    #[serde(default)]
    trustedrouter: Option<TrustedRouterModelMetadata>,
}

#[derive(Debug, Default, Deserialize)]
struct TrustedRouterModelMetadata {
    #[serde(default)]
    supports_chat: Option<bool>,
    #[serde(default)]
    internal_only: bool,
    #[serde(default)]
    synthetic_monitor: bool,
    #[serde(default)]
    configuration_hidden: bool,
}

impl TrustedRouterModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        if let Some(meta) = self.trustedrouter.as_ref() {
            if meta.supports_chat == Some(false)
                || meta.internal_only
                || meta.synthetic_monitor
                || meta.configuration_hidden
            {
                return None;
            }
        }
        let display_name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let description = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("Remote discovered TrustedRouter model metadata.")
            .to_string();
        let context_window_tokens = self.context_length.filter(|value| *value > 0);
        let max_output_tokens_upper_limit = self
            .top_provider
            .as_ref()
            .and_then(|provider| provider.max_completion_tokens)
            .filter(|value| *value > 0);
        let image_input = self
            .architecture
            .as_ref()
            .map(|architecture| {
                architecture
                    .input_modalities
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case("image"))
            })
            .unwrap_or(false);
        let supports_reasoning = self
            .supported_parameters
            .iter()
            .any(|parameter| parameter == "reasoning")
            || self.reasoning.as_ref().is_some_and(|reasoning| {
                reasoning.mandatory
                    || reasoning.default_enabled
                    || !reasoning.supported_efforts.is_empty()
            });
        let reasoning_effort_options = self
            .reasoning
            .as_ref()
            .filter(|_| {
                self.supported_parameters
                    .iter()
                    .any(|parameter| parameter == "reasoning_effort")
            })
            .map(|reasoning| reasoning.supported_efforts.clone())
            .unwrap_or_default();
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description,
            context_window_tokens,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input,
                supports_reasoning,
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options,
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

/// MartLLM's public `/v1/models` list. It is OpenRouter-shaped
/// (`architecture`, `top_provider`, `supported_parameters`) but names a model
/// with `display_name`, and marks a model that is out of service with
/// `"available": false`.
#[derive(Debug, Deserialize)]
struct MartllmModelsResponse {
    #[serde(default)]
    data: Vec<MartllmModel>,
}

impl MartllmModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct MartllmModel {
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    available: Option<bool>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    architecture: Option<OpenRouterArchitecture>,
    #[serde(default)]
    top_provider: Option<OpenRouterTopProvider>,
    #[serde(default)]
    supported_parameters: Vec<String>,
}

impl MartllmModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if id.is_empty() || self.available == Some(false) {
            return None;
        }
        if self
            .kind
            .as_deref()
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("chat"))
        {
            return None;
        }
        let display_name = self
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let context_window_tokens = self.context_length.filter(|value| *value > 0);
        let max_output_tokens_upper_limit = self
            .top_provider
            .as_ref()
            .and_then(|provider| provider.max_completion_tokens)
            .filter(|value| *value > 0);
        let image_input = self
            .architecture
            .as_ref()
            .map(|architecture| {
                architecture
                    .input_modalities
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case("image"))
            })
            .unwrap_or(false);
        let supports_reasoning = self
            .supported_parameters
            .iter()
            .any(|parameter| parameter == "reasoning");
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description: "Remote discovered MartLLM model metadata.".to_string(),
            context_window_tokens,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input,
                supports_reasoning,
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

/// AI API's (aiapi.network) `/v1/models` list: `type` separates text models from
/// image, video, audio and embedding ones, and `features` holds the abilities.
#[derive(Debug, Deserialize)]
struct AiApiNetworkModelsResponse {
    #[serde(default)]
    data: Vec<AiApiNetworkModel>,
}

impl AiApiNetworkModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct AiApiNetworkModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    max_output_tokens: Option<u32>,
    #[serde(default)]
    features: Option<Vec<String>>,
}

impl AiApiNetworkModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if id.is_empty() || self.kind.as_deref().is_some_and(|kind| kind != "text") {
            return None;
        }
        let display_name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let has_feature = |name: &str| {
            self.features
                .as_ref()
                .is_some_and(|features| features.iter().any(|feature| feature == name))
        };
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description: "Remote discovered AI API model metadata.".to_string(),
            context_window_tokens: self.context_length.filter(|value| *value > 0),
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: self.max_output_tokens.filter(|value| *value > 0),
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input: has_feature("vision"),
                supports_reasoning: has_feature("reasoning"),
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct NearAiModelsResponse {
    #[serde(default)]
    data: Vec<NearAiModel>,
}

impl NearAiModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct NearAiModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    max_output_length: Option<u32>,
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    supported_features: Vec<String>,
    #[serde(default)]
    is_ready: Option<bool>,
}

impl NearAiModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        if self.is_ready != Some(true) {
            return None;
        }
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        let display_name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let description = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("Remote discovered NEAR AI Cloud model metadata.")
            .to_string();
        let has_input_modality = |expected: &str| {
            self.input_modalities
                .iter()
                .any(|modality| modality.eq_ignore_ascii_case(expected))
        };
        let has_feature = |expected: &str| {
            self.supported_features
                .iter()
                .any(|feature| feature.eq_ignore_ascii_case(expected))
        };
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description,
            context_window_tokens: self.context_length,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: self.max_output_length,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input: has_input_modality("image"),
                supports_reasoning: has_feature("reasoning"),
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct SyntheticModelsResponse {
    #[serde(default)]
    data: Vec<SyntheticModel>,
}

impl SyntheticModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct SyntheticModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    always_on: bool,
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    max_output_length: Option<u32>,
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    supported_features: Vec<String>,
}

impl SyntheticModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        if !self.always_on {
            return None;
        }
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        let display_name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let has_input_modality = |expected: &str| {
            self.input_modalities
                .iter()
                .any(|modality| modality.eq_ignore_ascii_case(expected))
        };
        let has_feature = |expected: &str| {
            self.supported_features
                .iter()
                .any(|feature| feature.eq_ignore_ascii_case(expected))
        };
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description: "Remote discovered Synthetic always-on model metadata.".to_string(),
            context_window_tokens: self.context_length,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: self.max_output_length,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input: has_input_modality("image"),
                supports_reasoning: has_feature("reasoning"),
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct OpenRouterArchitecture {
    #[serde(default)]
    input_modalities: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct OpenRouterTopProvider {
    #[serde(default)]
    max_completion_tokens: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct KiloModelsResponse {
    #[serde(default)]
    data: Vec<KiloModel>,
}

impl KiloModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct KiloModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    context_length: Option<usize>,
    #[serde(default)]
    architecture: Option<OpenRouterArchitecture>,
    #[serde(default)]
    top_provider: Option<OpenRouterTopProvider>,
    #[serde(default)]
    supported_parameters: Vec<String>,
    #[serde(default)]
    opencode: Option<KiloOpenCodeMetadata>,
}

#[derive(Debug, Deserialize)]
struct KiloOpenCodeMetadata {
    #[serde(default)]
    variants: BTreeMap<String, serde_json::Value>,
}

impl KiloModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        let display_name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let description = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("Remote discovered Kilo Gateway model metadata.")
            .to_string();
        let has_parameter = |expected: &str| {
            self.supported_parameters
                .iter()
                .any(|parameter| parameter == expected)
        };
        let image_input = self.architecture.as_ref().is_some_and(|architecture| {
            architecture
                .input_modalities
                .iter()
                .any(|value| value.eq_ignore_ascii_case("image"))
        });
        let reasoning_effort_options = if has_parameter("reasoning_effort") {
            self.opencode
                .as_ref()
                .map(|metadata| {
                    metadata
                        .variants
                        .keys()
                        .filter(|variant| {
                            matches!(
                                variant.as_str(),
                                "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                            )
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description,
            context_window_tokens: self.context_length,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: self
                .top_provider
                .and_then(|provider| provider.max_completion_tokens),
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input,
                supports_reasoning: has_parameter("reasoning")
                    || has_parameter("reasoning_effort")
                    || has_parameter("include_reasoning"),
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options,
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct VercelModelsResponse {
    #[serde(default)]
    data: Vec<VercelModel>,
}

impl VercelModelsResponse {
    fn into_model_metadata(self, provider: &ProviderId) -> Vec<BuiltInModelMetadata> {
        let mut models = self
            .data
            .into_iter()
            .filter_map(|model| model.into_model_metadata(provider))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }
}

#[derive(Debug, Deserialize)]
struct VercelModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    context_window: Option<usize>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(rename = "type", default)]
    model_type: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

impl VercelModel {
    fn into_model_metadata(self, provider: &ProviderId) -> Option<BuiltInModelMetadata> {
        if self.model_type.as_deref() != Some("language") {
            return None;
        }
        let id = self.id.trim();
        if id.is_empty() {
            return None;
        }
        let display_name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id)
            .to_string();
        let description = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("Remote discovered Vercel AI Gateway model metadata.")
            .to_string();
        let has_tag = |expected: &str| {
            self.tags
                .iter()
                .any(|tag| tag.eq_ignore_ascii_case(expected))
        };
        Some(BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider.clone(), id.to_string()),
            display_name,
            description,
            context_window_tokens: self.context_window,
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: self.max_tokens,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: ModelCapabilityFlags {
                image_input: has_tag("vision"),
                supports_reasoning: has_tag("reasoning"),
                // `tool-use` does not establish portable parallel tool-call semantics.
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests;

#[cfg(feature = "runtime-tests")]
#[doc(hidden)]
pub fn decode_opencode_go_models(
    provider: &ProviderId,
    payload: serde_json::Value,
) -> Result<Vec<BuiltInModelMetadata>> {
    Ok(serde_json::from_value::<OpenCodeGoModelsResponse>(payload)?.into_model_metadata(provider))
}
