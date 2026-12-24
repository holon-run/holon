use super::*;
use holon_model_catalog::{
    AnthropicCacheControlSource, ModelMetadataConstraint, ModelMetadataConstraintKind,
    ModelMetadataConstraintSource, ModelMetadataField, ReasoningEffortValidationError,
    ResolvedAnthropicCachePolicy,
};
use std::collections::HashSet;

#[doc(hidden)]
pub const VIEW_IMAGE_CONTRACT_VERSION: &str = "view_image.v2";

#[cfg(test)]
#[path = "route_cache_tests.rs"]
mod route_cache_tests;

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct ResolvedViewImageVisionSelection {
    pub selection: ViewImageVisionSelection,
    pub selected_route: Option<ModelRouteRef>,
    pub primary_route: ModelRouteRef,
}

pub use holon_domain::model_values::{
    ModelRef, ModelRouteCapability, ModelRouteRef, ProviderEndpointId, ResolvedModelCapabilities,
};

#[doc(hidden)]
pub fn authenticated_model_route_candidates(
    providers: &ProviderRegistry,
    model_overrides: &HashMap<ModelRef, ModelRuntimeOverride>,
) -> Vec<ModelRouteRef> {
    let catalog = BuiltInModelCatalog::default();
    authenticated_provider_ids(providers)
        .into_iter()
        .filter_map(|provider| {
            catalog.preferred_route_for_provider(&provider).or_else(|| {
                preferred_override_model_for_provider(&provider, model_overrides)
                    .map(|model_ref| ModelRouteRef::from_legacy_model_ref(&model_ref))
            })
        })
        .collect()
}

fn resolve_model_capabilities(
    policy: &mut ResolvedRuntimeModelPolicy,
    transport: ProviderTransportKind,
) -> ResolvedModelCapabilities {
    let intrinsic = policy.capabilities.intrinsic();
    let endpoint = holon_model_catalog::EndpointModelPolicy {
        accepted_parameters: resolved_parameter_contracts(policy),
        anthropic_cache: None,
    };
    let (image_input, image_output) = apply_policy_transport_constraints(policy, transport);
    let transport = transport.capabilities();
    ResolvedModelCapabilities {
        agent_turn: policy.agent_turn,
        decision_capable: policy.decision_capable,
        image_input,
        image_output,
        intrinsic,
        endpoint,
        transport,
    }
}

fn apply_policy_transport_constraints(
    policy: &mut ResolvedRuntimeModelPolicy,
    transport: ProviderTransportKind,
) -> (bool, bool) {
    let transport = transport.capabilities();
    let image_input = constrain_transport_capability(
        policy,
        ModelMetadataField::ImageInput,
        policy.capabilities.image_input,
        transport.image_input,
    );
    let image_output = constrain_transport_capability(
        policy,
        ModelMetadataField::ImageGeneration,
        policy.capabilities.image_generation,
        transport.image_output,
    );
    (image_input, image_output)
}

fn constrain_transport_capability(
    policy: &mut ResolvedRuntimeModelPolicy,
    field: ModelMetadataField,
    model_supports: bool,
    transport_supports: bool,
) -> bool {
    let effective = model_supports && transport_supports;
    if model_supports && !transport_supports {
        let constraint = ModelMetadataConstraint {
            field,
            kind: ModelMetadataConstraintKind::Disabled,
            source: ModelMetadataConstraintSource::TransportCapability,
            requested: "true".to_string(),
            effective: "false".to_string(),
        };
        if !policy.evidence.constraints.contains(&constraint) {
            policy.evidence.constraints.push(constraint);
        }
    }
    effective
}

fn resolved_parameter_contracts(
    policy: &ResolvedRuntimeModelPolicy,
) -> Vec<holon_model_catalog::ModelParameterSupport> {
    let mut parameters = Vec::new();
    if !policy.reasoning_effort_options.is_empty() {
        parameters.push(holon_model_catalog::ModelParameterSupport {
            name: "reasoning_effort".to_string(),
            allowed_values: policy.reasoning_effort_options.clone(),
        });
    }
    if policy.max_output_tokens_upper_limit.is_some() || policy.runtime_max_output_tokens > 0 {
        parameters.push(holon_model_catalog::ModelParameterSupport {
            name: "max_output_tokens".to_string(),
            allowed_values: Vec::new(),
        });
    }
    parameters
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProviderEndpointConfig {
    pub provider: ProviderId,
    pub endpoint: ProviderEndpointId,
    pub runtime_config: ProviderRuntimeConfig,
}

impl ResolvedProviderEndpointConfig {
    pub fn from_provider_runtime_config(runtime_config: ProviderRuntimeConfig) -> Self {
        Self {
            provider: runtime_config.id.clone(),
            endpoint: ProviderEndpointId::default_endpoint(),
            runtime_config,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModelRoute {
    pub service_tier: Option<ServiceTier>,
    pub route_ref: ModelRouteRef,
    pub model_ref: ModelRef,
    pub endpoint: ResolvedProviderEndpointConfig,
    pub policy: ResolvedRuntimeModelPolicy,
    pub capabilities: ResolvedModelCapabilities,
    pub requested_capability: ModelRouteCapability,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResolvedModelRouteMetadata {
    pub route_ref: ModelRouteRef,
    pub model_ref: ModelRef,
    pub endpoint: ResolvedProviderEndpointConfig,
    pub policy: ResolvedRuntimeModelPolicy,
    pub capabilities: ResolvedModelCapabilities,
}

/// Resolution failure for an explicit `provider@endpoint/model` route ref.
///
/// Separates "this route does not exist" from "the route exists but is not
/// currently usable", so write-time and load-time callers can reject a bad
/// reference instead of silently degrading to the default endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteResolutionError {
    /// Canonicalized route ref that failed to resolve.
    pub route_ref: ModelRouteRef,
    pub provider: ProviderId,
    pub endpoint: ProviderEndpointId,
    /// Endpoints currently resolvable for `provider` (sorted, deduplicated).
    pub available_endpoints: Vec<ProviderEndpointId>,
    /// Set when `provider` is a plan alias (`<provider>-<plan>`): the base
    /// provider and endpoint the caller should address instead.
    pub plan_alias: Option<(ProviderId, ProviderEndpointId)>,
    /// Set when the route resolves to an endpoint that cannot serve the
    /// requested capability.
    pub unsupported_capability: Option<ModelRouteCapability>,
}

impl std::fmt::Display for RouteResolutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(capability) = self.unsupported_capability {
            return write!(
                f,
                "model route {} resolves to provider `{}` endpoint `{}` but does not support the requested {capability:?} capability",
                self.route_ref.as_string(),
                self.provider.as_str(),
                self.endpoint.as_str(),
            );
        }
        if let Some((base_provider, base_endpoint)) = &self.plan_alias {
            return write!(
                f,
                "model route {} uses plan alias provider `{}`; \
                 address the plan with `{}@{}/{}` (provider@endpoint/model) instead",
                self.route_ref.as_string(),
                self.provider.as_str(),
                base_provider.as_str(),
                base_endpoint.as_str(),
                self.route_ref.model,
            );
        }
        if self.available_endpoints.is_empty() {
            return write!(
                f,
                "model route {} references provider `{}`, which has no configured endpoints; \
                 configure `providers.{}.endpoints.<name>` plus a plan, \
                 then use `{}@<endpoint>/{}`",
                self.route_ref.as_string(),
                self.provider.as_str(),
                self.provider.as_str(),
                self.provider.as_str(),
                self.route_ref.model,
            );
        }
        let available = self
            .available_endpoints
            .iter()
            .map(|endpoint| endpoint.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        write!(
            f,
            "model route {} references unknown endpoint `{}` for provider `{}`; \
             available endpoints: {available}. \
             Use `{}@<endpoint>/{}`, or add `providers.{}.plans.<plan>.endpoint={}`",
            self.route_ref.as_string(),
            self.endpoint.as_str(),
            self.provider.as_str(),
            self.provider.as_str(),
            self.route_ref.model,
            self.provider.as_str(),
            self.endpoint.as_str(),
        )
    }
}

impl std::error::Error for RouteResolutionError {}

impl ResolvedModelRoute {
    pub fn provider_config(&self) -> &ProviderRuntimeConfig {
        &self.endpoint.runtime_config
    }

    pub fn provider_name(&self) -> &str {
        self.endpoint.provider.as_str()
    }

    pub fn validate_reasoning_effort(
        &self,
        value: &str,
    ) -> Result<(), ReasoningEffortValidationError> {
        if !self.policy.reasoning_effort_options.is_empty() {
            return self.policy.validate_reasoning_effort(value);
        }

        match value {
            "none" | "low" | "medium" | "high" | "xhigh" | "max" => Ok(()),
            _ => Err(ReasoningEffortValidationError::new(format!(
                "invalid reasoning_effort '{value}'; must be one of none, low, medium, high, xhigh, max"
            ))),
        }
    }
}

#[doc(hidden)]
pub fn resolve_image_generation_model(
    stored_config: &HolonConfigFile,
) -> Result<Option<ModelRouteRef>> {
    if let Ok(value) = env::var("HOLON_IMAGE_GENERATION_MODEL") {
        return parse_image_generation_model_ref(&value);
    }
    if let Some(value) = &stored_config.image_generation.default {
        return parse_image_generation_model_ref(value);
    }
    Ok(None)
}

fn parse_image_generation_model_ref(value: &str) -> Result<Option<ModelRouteRef>> {
    if value.trim().eq_ignore_ascii_case("auto") {
        Ok(None)
    } else {
        ModelRouteRef::parse_compatible(value).map(Some)
    }
}

/// Effective model settings borrowed from the application configuration.
#[derive(Clone, Copy)]
pub struct ModelCatalogConfig<'a> {
    pub stored_config: &'a HolonConfigFile,
    pub default_model: &'a ModelRouteRef,
    pub fallback_models: &'a [ModelRouteRef],
    pub vision_model: Option<&'a ModelRouteRef>,
    pub image_generation_model: Option<&'a ModelRouteRef>,
    pub vision_candidate_models: &'a [ModelRouteRef],
    pub disable_provider_fallback: bool,
    pub providers: &'a ProviderRegistry,
    pub model_discovery_cache: &'a holon_provider::model_discovery::ModelDiscoveryCacheFile,
    pub validated_model_overrides: &'a HashMap<ModelRef, ModelRuntimeOverride>,
    pub validated_unknown_model_fallback: Option<&'a ModelRuntimeOverride>,
    /// Providers the operator explicitly refreshed in this runtime session.
    /// An explicit refresh is an operator opt-in, so the refreshed provider
    /// keeps serving its discovered models even when it is not declared in
    /// `config.json`.
    pub explicitly_refreshed_providers: Option<&'a HashSet<ProviderId>>,
    pub runtime_max_output_tokens: u32,
}

impl ModelCatalogConfig<'_> {
    /// Whether this provider may run automatic model discovery and supply
    /// cached models.
    ///
    /// Built-in providers with `CredentialKind::None` need no credential, so a
    /// missing credential cannot tell "ready to use" from "the user actually
    /// runs this service". Probing their default loopback address on every
    /// gateway start records whatever unrelated service happens to listen
    /// there into the shared discovery cache. Automatic discovery is therefore
    /// limited to providers the operator opted into by declaring
    /// `providers.<id>` in `config.json` or by referencing the provider from a
    /// configured model route or model override. Providers that require a
    /// credential but are not anonymous-access built-ins keep the historical
    /// behavior; a missing credential already prevents discovery.
    pub fn provider_auto_discovery_allowed(&self, provider: &ProviderRuntimeConfig) -> bool {
        // Anonymous-access built-ins opt into a loopback endpoint, so requiring
        // a credential does not make automatic discovery safe on its own: they
        // still need an explicit declaration or a route reference.
        if provider.auth.kind != CredentialKind::None
            && !holon_domain::model_values::built_in_provider_allows_anonymous_access(
                provider.route_provider.as_str(),
            )
        {
            return true;
        }
        self.provider_explicitly_opted_in(provider)
    }

    /// Startup discovery must not contact a local llama-server just because a
    /// route was configured. Discovery for it is an explicitly targeted operation.
    pub fn provider_background_discovery_allowed(&self, provider: &ProviderRuntimeConfig) -> bool {
        provider.route_provider.as_str() != "llamacpp"
            && self.provider_auto_discovery_allowed(provider)
    }

    /// Why an explicit operator-initiated model refresh must skip one provider.
    ///
    /// The manual sweep names no provider (unlike
    /// `holon config models refresh --provider <id>`), so it does not inherit
    /// the automatic gate's pass-through for providers that merely declare a
    /// credential kind: that pass-through assumes auto discovery fails fast on
    /// a missing credential, while an untimed manual sweep would anonymously
    /// probe undeclared remote endpoints. Only an explicit operator opt-in
    /// (declaration, route reference, or a prior explicit refresh) admits a
    /// provider. The reason string is the one reported in the refresh
    /// diagnostics.
    pub fn explicit_model_discovery_refresh_exclusion(
        &self,
        provider: &ProviderRuntimeConfig,
        configured: Option<&ProviderDiscoveryConfig>,
    ) -> Option<&'static str> {
        if provider.route_provider.as_str() == "llamacpp" {
            return Some("discovery_not_allowed");
        }
        holon_provider::model_discovery::explicit_refresh_exclusion(
            provider,
            configured,
            self.provider_explicitly_opted_in(provider),
        )
    }

    /// Whether the operator explicitly opted into this provider by declaring
    /// `providers.<id>` in `config.json`, referencing it from a configured
    /// model route or model override, or explicitly refreshing it in this
    /// runtime session.
    fn provider_explicitly_opted_in(&self, provider: &ProviderRuntimeConfig) -> bool {
        self.stored_config.providers.contains_key(&provider.id)
            || self
                .explicitly_referenced_provider_ids()
                .contains(&provider.id)
            || self
                .explicitly_refreshed_providers
                .is_some_and(|providers| providers.contains(&provider.id))
    }

    /// Provider ids referenced by configured model routes or model overrides.
    fn explicitly_referenced_provider_ids(&self) -> HashSet<ProviderId> {
        std::iter::once(self.default_model)
            .chain(self.fallback_models.iter())
            .chain(self.vision_model)
            .chain(self.image_generation_model)
            .chain(self.vision_candidate_models.iter())
            .map(|route| route.provider.clone())
            .chain(
                self.validated_model_overrides
                    .keys()
                    .map(|model| model.provider.clone()),
            )
            .collect()
    }
}

pub trait ModelCatalogSource {
    fn model_catalog_config(&self) -> ModelCatalogConfig<'_>;
}

impl<T: ModelCatalogSource> ModelCatalogSource for std::sync::Arc<T> {
    fn model_catalog_config(&self) -> ModelCatalogConfig<'_> {
        self.as_ref().model_catalog_config()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeModelCatalog {
    pub route_options: BTreeMap<String, ModelRouteOptions>,
    pub default_model: ModelRouteRef,
    pub fallback_models: Vec<ModelRouteRef>,
    pub vision_model: Option<ModelRouteRef>,
    pub image_generation_model: Option<ModelRouteRef>,
    pub vision_candidate_models: Vec<ModelRouteRef>,
    pub disable_provider_fallback: bool,
    pub provider_endpoints: Vec<ResolvedProviderEndpointConfig>,
    pub built_in_catalog: BuiltInModelCatalog,
    /// Discovered models keyed by their full route identity. Endpoint is part
    /// of the key so sibling endpoints of one provider cannot overwrite each
    /// other's model lists.
    pub discovered_models: HashMap<ModelRouteRef, BuiltInModelMetadata>,
    pub model_overrides: HashMap<ModelRef, ModelRuntimeOverride>,
    pub model_route_overrides: HashMap<ModelRouteRef, ModelRouteRuntimeOverride>,
    pub provider_cache_overrides: HashMap<ProviderId, bool>,
    pub unknown_model_fallback: Option<ModelRuntimeOverride>,
    pub configured_runtime_max_output_tokens: u32,
    pub context_budget_overrides: ContextBudgetOverrides,
}

#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct ModelListCatalog<'a> {
    pub default_model: &'a ModelRouteRef,
    pub fallback_models: &'a [ModelRouteRef],
    pub route_options: &'a BTreeMap<String, ModelRouteOptions>,
    pub disable_provider_fallback: bool,
    pub built_in_catalog: &'a BuiltInModelCatalog,
}

impl<'a> ModelListCatalog<'a> {
    #[doc(hidden)]
    pub fn from_config(config: &'a impl ModelCatalogSource) -> Self {
        let config = config.model_catalog_config();
        Self {
            default_model: config.default_model,
            fallback_models: config.fallback_models,
            route_options: &config.stored_config.model.route_options,
            disable_provider_fallback: config.disable_provider_fallback,
            built_in_catalog: BuiltInModelCatalog::shared(),
        }
    }

    #[doc(hidden)]
    pub fn route_service_tier(self, route: &ModelRouteRef) -> Option<ServiceTier> {
        let model_ref = route.model_ref();
        let canonical = self.built_in_catalog.canonical_model_ref(&model_ref);
        self.route_options
            .get(&format!(
                "{}@{}/{}",
                route.provider.as_str(),
                route.endpoint.as_str(),
                canonical.model
            ))
            .and_then(|o| o.service_tier)
    }

    #[doc(hidden)]
    pub fn try_route_service_tier(self, route: &ModelRouteRef) -> Result<Option<ServiceTier>> {
        let model_ref = route.model_ref();
        let canonical = self.built_in_catalog.canonical_model_ref(&model_ref);
        // Canonicalization changes only the model name in the route lookup.
        let key_len = route
            .provider
            .as_str()
            .len()
            .saturating_add(route.endpoint.as_str().len())
            .saturating_add(canonical.model.len())
            .saturating_add(2);
        let mut key = String::new();
        key.try_reserve_exact(key_len)?;
        key.push_str(route.provider.as_str());
        key.push('@');
        key.push_str(route.endpoint.as_str());
        key.push('/');
        key.push_str(&canonical.model);
        Ok(self.route_options.get(&key).and_then(|o| o.service_tier))
    }

    #[doc(hidden)]
    pub fn provider_chain_refs(
        self,
        model_override: Option<&'a ModelRouteRef>,
    ) -> impl Iterator<Item = &'a ModelRouteRef> {
        let effective = model_override.unwrap_or(self.default_model);
        // No implicit default fallback; keep the first occurrence of each route.
        std::iter::once(effective).chain(
            self.fallback_models
                .iter()
                .take(if self.disable_provider_fallback {
                    0
                } else {
                    self.fallback_models.len()
                })
                .enumerate()
                .filter_map(move |(index, model)| {
                    (model != effective && !self.fallback_models[..index].contains(model))
                        .then_some(model)
                }),
        )
    }

    #[doc(hidden)]
    pub fn provider_chain_for_turn_refs(
        self,
        model_override: Option<&'a ModelRouteRef>,
        pending_fallback_model: Option<&'a ModelRouteRef>,
    ) -> impl Iterator<Item = &'a ModelRouteRef> {
        let start = pending_fallback_model.and_then(|pending| {
            self.provider_chain_refs(model_override)
                .position(|route| route == pending)
        });
        let unmatched = pending_fallback_model.filter(|_| start.is_none());
        unmatched
            .into_iter()
            .chain(
                self.provider_chain_refs(model_override)
                    .skip(if unmatched.is_some() {
                        usize::MAX
                    } else {
                        start.unwrap_or(0)
                    }),
            )
    }
}

impl<'a> From<&'a RuntimeModelCatalog> for ModelListCatalog<'a> {
    fn from(catalog: &'a RuntimeModelCatalog) -> Self {
        Self {
            default_model: &catalog.default_model,
            fallback_models: &catalog.fallback_models,
            route_options: &catalog.route_options,
            disable_provider_fallback: catalog.disable_provider_fallback,
            built_in_catalog: &catalog.built_in_catalog,
        }
    }
}

impl RuntimeModelCatalog {
    pub fn route_service_tier(&self, route: &ModelRouteRef) -> Option<ServiceTier> {
        ModelListCatalog::from(self).route_service_tier(route)
    }

    #[doc(hidden)]
    pub fn try_route_service_tier(&self, route: &ModelRouteRef) -> Result<Option<ServiceTier>> {
        ModelListCatalog::from(self).try_route_service_tier(route)
    }

    #[doc(hidden)]
    pub fn canonicalize_model_route_ref(&self, route_ref: &ModelRouteRef) -> ModelRouteRef {
        canonicalize_route_ref(&self.built_in_catalog, route_ref)
    }

    pub fn from_config(config: &impl ModelCatalogSource) -> Self {
        Self::from_catalog_config(config.model_catalog_config())
    }

    /// Build the catalog with the providers the operator explicitly refreshed
    /// in this session treated as opted in.
    ///
    /// An explicit refresh is a foreground operator action, unlike the
    /// background probing this gate protects against, so its result stays
    /// visible for the rest of the session.
    pub fn from_config_with_explicit_refreshes(
        config: &impl ModelCatalogSource,
        providers: &HashSet<ProviderId>,
    ) -> Self {
        let mut catalog_config = config.model_catalog_config();
        catalog_config.explicitly_refreshed_providers = Some(providers);
        Self::from_catalog_config(catalog_config)
    }

    fn from_catalog_config(config: ModelCatalogConfig<'_>) -> Self {
        let mut provider_endpoints = config
            .providers
            .iter()
            .filter_map(|(provider, config)| {
                resolved_provider_endpoint_config(provider.clone(), config.clone()).ok()
            })
            .collect::<Vec<_>>();
        if let Some(default) = provider_endpoints.iter().find(|endpoint| {
            endpoint.provider.as_str() == "deepseek"
                && endpoint.endpoint == ProviderEndpointId::default_endpoint()
        }) {
            let mut runtime_config = deepseek_responses_runtime_config(&default.runtime_config);
            if let Some(stored) = config.stored_config.providers.get(&default.provider) {
                runtime_config.headers =
                    effective_provider_headers(stored, &runtime_config.route_endpoint)
                        .expect("provider header budgets were validated during config load");
                runtime_config.timeouts =
                    effective_provider_timeouts(stored, &runtime_config.route_endpoint);
            }
            provider_endpoints.push(ResolvedProviderEndpointConfig {
                provider: default.provider.clone(),
                endpoint: runtime_config.route_endpoint.clone(),
                runtime_config,
            });
        }
        // `discovery: disabled` stops future refreshes, and a cache written
        // while discovery was enabled must not keep supplying models either:
        // otherwise the catalog would serve metadata that the current config
        // explicitly opted out of. The same applies to credential-free
        // providers that were never opted into automatic discovery: an
        // already-polluted cache entry (for example one recorded while another
        // service listened on the provider's default port) stays on disk but is
        // not loaded into the catalog.
        //
        // Discovery coverage is evaluated at the route-provider level: a
        // protocol sub-endpoint such as `opencode-go-messages` (route identity
        // `opencode-go@messages`) is `StaticOnly` itself, but the listing that
        // attributes models to it is fetched by the same route provider on the
        // same base. The main entry's runtime config is therefore the
        // discovery authority for its sub-endpoints; a sub-endpoint's own
        // `discovery: None` no longer drops its cache entries. Adding
        // `discovery` config to the sub-endpoint would be a configuration
        // illusion and stays unsupported.
        let main_route_providers: HashMap<ProviderId, &ProviderRuntimeConfig> = provider_endpoints
            .iter()
            .filter(|endpoint| endpoint.runtime_config.id == endpoint.provider)
            .map(|endpoint| (endpoint.provider.clone(), &endpoint.runtime_config))
            .collect();
        let discovery_blocked_endpoints = provider_endpoints
            .iter()
            .filter(|endpoint| {
                let authority = main_route_providers
                    .get(&endpoint.provider)
                    .copied()
                    .unwrap_or(&endpoint.runtime_config);
                let discovery_authority = if endpoint.provider.as_str() == "llamacpp" {
                    &endpoint.runtime_config
                } else {
                    authority
                };
                let configured =
                    resolved_provider_discovery(config.stored_config, discovery_authority);
                !holon_provider::model_discovery::provider_supports_model_discovery(
                    discovery_authority,
                    configured.as_ref(),
                ) || !config.provider_auto_discovery_allowed(authority)
            })
            .map(|endpoint| (endpoint.provider.clone(), endpoint.endpoint.clone()))
            .collect::<HashSet<_>>();
        let llamacpp_sources = provider_endpoints
            .iter()
            .filter(|endpoint| endpoint.provider.as_str() == "llamacpp")
            .filter_map(|endpoint| {
                let provider = &endpoint.runtime_config;
                let configured = resolved_provider_discovery(config.stored_config, provider);
                let url = holon_provider::model_discovery::provider_models_url(
                    provider,
                    configured.as_ref(),
                )
                .ok()?;
                Some((endpoint.endpoint.clone(), url))
            })
            .collect::<HashMap<_, _>>();
        Self {
            route_options: config.stored_config.model.route_options.clone(),
            default_model: config.default_model.clone(),
            fallback_models: config.fallback_models.to_vec(),
            vision_model: config.vision_model.cloned(),
            image_generation_model: config.image_generation_model.cloned(),
            vision_candidate_models: config.vision_candidate_models.to_vec(),
            disable_provider_fallback: config.disable_provider_fallback,
            provider_endpoints,
            built_in_catalog: BuiltInModelCatalog::default(),
            discovered_models: config
                .model_discovery_cache
                .models_from_entries(|key, entry| {
                    // A reused endpoint name does not authorize stale metadata
                    // after the selected llama-server address changes.
                    key.provider().as_str() != "llamacpp"
                        || llamacpp_sources
                            .get(key.endpoint())
                            .map(String::as_str)
                            .is_some_and(|url| entry.source_url.as_deref() == Some(url))
                })
                .into_iter()
                .filter(|(route, _)| {
                    !discovery_blocked_endpoints
                        .contains(&(route.provider.clone(), route.endpoint.clone()))
                })
                .collect::<HashMap<_, _>>(),
            model_overrides: config.validated_model_overrides.clone(),
            model_route_overrides: resolve_model_route_overrides(config.stored_config)
                .expect("model route overrides were validated when loading config"),
            provider_cache_overrides: explicit_provider_cache_overrides(config.stored_config),
            unknown_model_fallback: config.validated_unknown_model_fallback.cloned(),
            configured_runtime_max_output_tokens: config.runtime_max_output_tokens,
            context_budget_overrides: config.stored_config.runtime.context_budget_overrides,
        }
    }

    pub fn resolve_model_route(
        &self,
        base_context_config: &ContextConfig,
        model_ref: &ModelRef,
        requested_capability: ModelRouteCapability,
    ) -> Option<ResolvedModelRoute> {
        let canonical_ref = self.built_in_catalog.canonicalize_model_ref(model_ref);
        let model_ref = &canonical_ref;

        let endpoint = self.resolve_endpoint_for_model(model_ref)?;
        let route_ref = ModelRouteRef::new(
            endpoint.provider.clone(),
            endpoint.endpoint.clone(),
            model_ref.model.clone(),
        );
        let metadata = self.resolve_explicit_model_metadata(base_context_config, &route_ref)?;
        if !metadata.capabilities.supports(requested_capability) {
            return None;
        }
        Some(ResolvedModelRoute {
            service_tier: self.route_service_tier(&metadata.route_ref),
            route_ref: metadata.route_ref,
            model_ref: metadata.model_ref,
            endpoint: metadata.endpoint,
            policy: metadata.policy,
            capabilities: metadata.capabilities,
            requested_capability,
        })
    }

    pub fn resolve_explicit_model_route(
        &self,
        base_context_config: &ContextConfig,
        route_ref: &ModelRouteRef,
        requested_capability: ModelRouteCapability,
    ) -> Option<ResolvedModelRoute> {
        self.try_resolve_explicit_model_route(base_context_config, route_ref, requested_capability)
            .ok()
    }

    /// Checked variant of [`Self::resolve_explicit_model_route`].
    ///
    /// Returns a [`RouteResolutionError`] when the provider/endpoint pair does
    /// not resolve, so write-time and load-time callers can surface a
    /// diagnosable error instead of degrading silently.
    pub fn try_resolve_explicit_model_route(
        &self,
        base_context_config: &ContextConfig,
        route_ref: &ModelRouteRef,
        requested_capability: ModelRouteCapability,
    ) -> std::result::Result<ResolvedModelRoute, RouteResolutionError> {
        let metadata = self.try_resolve_explicit_model_metadata(base_context_config, route_ref)?;
        if !metadata.capabilities.supports(requested_capability) {
            return Err(RouteResolutionError {
                route_ref: metadata.route_ref.clone(),
                provider: metadata.route_ref.provider.clone(),
                endpoint: metadata.route_ref.endpoint.clone(),
                available_endpoints: vec![metadata.route_ref.endpoint.clone()],
                plan_alias: None,
                unsupported_capability: Some(requested_capability),
            });
        }
        Ok(ResolvedModelRoute {
            service_tier: self.route_service_tier(&metadata.route_ref),
            route_ref: metadata.route_ref,
            model_ref: metadata.model_ref,
            endpoint: metadata.endpoint,
            policy: metadata.policy,
            capabilities: metadata.capabilities,
            requested_capability,
        })
    }

    #[doc(hidden)]
    pub fn resolve_explicit_model_metadata(
        &self,
        base_context_config: &ContextConfig,
        route_ref: &ModelRouteRef,
    ) -> Option<ResolvedModelRouteMetadata> {
        self.try_resolve_explicit_model_metadata(base_context_config, route_ref)
            .ok()
    }

    /// Checked variant of [`Self::resolve_explicit_model_metadata`].
    #[doc(hidden)]
    pub fn try_resolve_explicit_model_metadata(
        &self,
        base_context_config: &ContextConfig,
        route_ref: &ModelRouteRef,
    ) -> std::result::Result<ResolvedModelRouteMetadata, RouteResolutionError> {
        let canonical_route_ref = self.canonicalize_model_route_ref(route_ref);
        let canonical_model_ref = canonical_route_ref.model_ref();
        let endpoint = self
            .provider_endpoints
            .iter()
            .find(|endpoint| {
                endpoint.provider == canonical_route_ref.provider
                    && endpoint.endpoint == canonical_route_ref.endpoint
            })
            .ok_or_else(|| self.route_resolution_error(&canonical_route_ref))?;
        let mut policy =
            self.resolved_model_policy_for_route(base_context_config, &canonical_route_ref);
        let mut capabilities =
            resolve_model_capabilities(&mut policy, endpoint.runtime_config.transport);
        if endpoint.runtime_config.transport == ProviderTransportKind::AnthropicMessages {
            capabilities.endpoint.anthropic_cache = Some(
                self.resolve_anthropic_cache_policy(&canonical_route_ref, &endpoint.runtime_config),
            );
        }
        let service_tiers = supported_service_tiers(&canonical_route_ref, &endpoint.runtime_config);
        if !service_tiers.is_empty() {
            capabilities.endpoint.accepted_parameters.push(
                holon_model_catalog::ModelParameterSupport {
                    name: "service_tier".into(),
                    allowed_values: service_tiers.allowed_values(),
                },
            );
        }
        let mut endpoint = endpoint.clone();
        if canonical_route_ref.provider.as_str() == "deepseek"
            && canonical_route_ref.endpoint.as_str() == "responses"
            && endpoint.runtime_config.transport == ProviderTransportKind::OpenAiResponses
        {
            // Responses search is model-specific, not an endpoint-wide capability.
            endpoint.runtime_config.builtin_web_search =
                if canonical_model_ref.model == "deepseek-v4-pro" {
                    endpoint
                        .runtime_config
                        .builtin_web_search
                        .take()
                        .filter(|search| search.enabled)
                        .map(|mut search| {
                            search.advertised_tool_type = "web_search".into();
                            search
                        })
                } else {
                    None
                };
        }
        Ok(ResolvedModelRouteMetadata {
            route_ref: canonical_route_ref,
            model_ref: canonical_model_ref,
            endpoint,
            policy,
            capabilities,
        })
    }

    /// Build a diagnosable error for a route that did not match any resolved
    /// provider endpoint.
    fn route_resolution_error(&self, canonical_route_ref: &ModelRouteRef) -> RouteResolutionError {
        // A plan alias (`<provider>-<plan>`) appears in the registry with an
        // `id` distinct from its `route_provider`. Detect that case so we can
        // point the caller at the addressable `provider@endpoint/model` form.
        let plan_alias = self
            .provider_endpoints
            .iter()
            .find(|endpoint| {
                endpoint.runtime_config.id == canonical_route_ref.provider
                    && endpoint.runtime_config.id != endpoint.runtime_config.route_provider
            })
            .map(|endpoint| {
                (
                    endpoint.runtime_config.route_provider.clone(),
                    endpoint.runtime_config.route_endpoint.clone(),
                )
            });
        let mut available_endpoints = self
            .provider_endpoints
            .iter()
            .filter(|endpoint| endpoint.provider == canonical_route_ref.provider)
            .map(|endpoint| endpoint.endpoint.clone())
            .collect::<Vec<_>>();
        available_endpoints.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        available_endpoints.dedup();
        RouteResolutionError {
            route_ref: canonical_route_ref.clone(),
            provider: canonical_route_ref.provider.clone(),
            endpoint: canonical_route_ref.endpoint.clone(),
            available_endpoints,
            plan_alias,
            unsupported_capability: None,
        }
    }

    /// True when an explicit override names a `provider@endpoint` pair that no
    /// longer resolves. Execution degrades to the default model instead of
    /// failing; callers surface this flag so the degradation stays visible.
    pub fn model_override_unresolved(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
    ) -> bool {
        model_override.is_some_and(|route| {
            self.try_resolve_explicit_model_metadata(base_context_config, route)
                .is_err()
        })
    }

    fn resolve_anthropic_cache_policy(
        &self,
        route: &ModelRouteRef,
        endpoint: &ProviderRuntimeConfig,
    ) -> ResolvedAnthropicCachePolicy {
        let (cache_control, source) = self
            .model_route_overrides
            .get(route)
            .and_then(ModelRouteRuntimeOverride::anthropic_cache_control)
            .map(|value| (value, AnthropicCacheControlSource::RouteOverride))
            .or_else(|| {
                self.provider_cache_overrides
                    .get(&endpoint.id)
                    .copied()
                    .map(|value| (value, AnthropicCacheControlSource::ProviderOverride))
            })
            .or_else(|| {
                self.built_in_catalog
                    .get_route(route)
                    .and_then(|policy| policy.cache_capabilities.as_ref())
                    .and_then(|cache| cache.cache_control)
                    .map(|value| (value, AnthropicCacheControlSource::RouteBuiltin))
            })
            .unwrap_or_else(|| {
                if holon_domain::model_values::provider_definition(endpoint.id.as_str()).is_some()
                    || holon_domain::model_values::provider_definition(
                        endpoint.route_provider.as_str(),
                    )
                    .is_some()
                {
                    (
                        endpoint.context_management.cache_capabilities.cache_control,
                        AnthropicCacheControlSource::EndpointBuiltin,
                    )
                } else {
                    (true, AnthropicCacheControlSource::CompatibilityDefault)
                }
            });
        ResolvedAnthropicCachePolicy {
            cache_control,
            source,
        }
    }

    /// Resolve the provider endpoint config for a (possibly canonical) model ref.
    /// Uses the canonical model's preferred route when available to find the
    /// correct endpoint among multiple endpoints under the same provider.
    fn resolve_endpoint_for_model(
        &self,
        model_ref: &ModelRef,
    ) -> Option<&ResolvedProviderEndpointConfig> {
        let route = self.preferred_model_route(model_ref);
        self.provider_endpoints.iter().find(|endpoint| {
            endpoint.provider == route.provider && endpoint.endpoint == route.endpoint
        })
    }

    fn preferred_model_route(&self, model_ref: &ModelRef) -> ModelRouteRef {
        let model_ref = self.built_in_catalog.canonicalize_model_ref(model_ref);
        self.built_in_catalog
            .preferred_route_for_model(&model_ref)
            .unwrap_or_else(|| {
                let endpoint = self
                    .discovered_route_for_model(&model_ref)
                    .map(|route| route.endpoint)
                    .unwrap_or_else(ProviderEndpointId::default_endpoint);
                ModelRouteRef::new(model_ref.provider, endpoint, model_ref.model)
            })
    }

    /// Deterministic discovered route for a model id.
    ///
    /// The same model id may be advertised by several endpoints of one
    /// provider. The default endpoint wins; otherwise the lowest endpoint id is
    /// used so the choice is stable and testable.
    fn discovered_route_for_model(&self, model_ref: &ModelRef) -> Option<ModelRouteRef> {
        self.discovered_models
            .keys()
            .filter(|route| route.provider == model_ref.provider && route.model == model_ref.model)
            .min_by(|left, right| {
                let left_default = left.endpoint.as_str() == ProviderEndpointId::DEFAULT;
                let right_default = right.endpoint.as_str() == ProviderEndpointId::DEFAULT;
                right_default
                    .cmp(&left_default)
                    .then_with(|| left.endpoint.cmp(&right.endpoint))
            })
            .cloned()
    }

    pub fn provider_chain(&self, model_override: Option<&ModelRouteRef>) -> Vec<ModelRouteRef> {
        self.provider_chain_refs(model_override).cloned().collect()
    }

    #[doc(hidden)]
    pub fn provider_chain_refs<'a>(
        &'a self,
        model_override: Option<&'a ModelRouteRef>,
    ) -> impl Iterator<Item = &'a ModelRouteRef> {
        ModelListCatalog::from(self).provider_chain_refs(model_override)
    }

    pub fn provider_chain_for_turn(
        &self,
        model_override: Option<&ModelRouteRef>,
        pending_fallback_model: Option<&ModelRouteRef>,
    ) -> Vec<ModelRouteRef> {
        ModelListCatalog::from(self)
            .provider_chain_for_turn_refs(model_override, pending_fallback_model)
            .cloned()
            .collect()
    }

    pub fn effective_model(&self, model_override: Option<&ModelRouteRef>) -> ModelRouteRef {
        model_override
            .cloned()
            .unwrap_or_else(|| self.default_model.clone())
    }

    pub fn resolved_model_policy(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
    ) -> ResolvedRuntimeModelPolicy {
        let route_ref = model_override.unwrap_or(&self.default_model);
        let mut policy = self.resolved_model_policy_for_route(base_context_config, route_ref);
        if let Some(endpoint) = self.provider_endpoints.iter().find(|endpoint| {
            endpoint.provider == route_ref.provider && endpoint.endpoint == route_ref.endpoint
        }) {
            apply_policy_transport_constraints(&mut policy, endpoint.runtime_config.transport);
        }
        policy
    }

    #[doc(hidden)]
    pub fn try_resolved_model_policy(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
    ) -> Result<ResolvedRuntimeModelPolicy> {
        let route = model_override.unwrap_or(&self.default_model);
        let model_ref = route.model_ref();
        let canonical = self.built_in_catalog.canonical_model_ref(&model_ref);
        let canonical_route = ModelRouteRef::new(
            route.provider.clone(),
            route.endpoint.clone(),
            canonical.model.clone(),
        );
        let mut policy = self.built_in_catalog.try_resolve_route_policy(
            &canonical_route,
            &self.model_overrides,
            &self.discovered_models,
            self.unknown_model_fallback.as_ref(),
            base_context_config,
            self.configured_runtime_max_output_tokens,
        )?;
        if let Some(endpoint) = self.provider_endpoints.iter().find(|endpoint| {
            endpoint.provider == route.provider && endpoint.endpoint == route.endpoint
        }) {
            let transport = endpoint.runtime_config.transport.capabilities();
            for (field, model_supports, transport_supports) in [
                (
                    ModelMetadataField::ImageInput,
                    policy.capabilities.image_input,
                    transport.image_input,
                ),
                (
                    ModelMetadataField::ImageGeneration,
                    policy.capabilities.image_generation,
                    transport.image_output,
                ),
            ] {
                constrain_transport_capability(
                    &mut policy,
                    field,
                    model_supports,
                    transport_supports,
                );
            }
        }
        Ok(policy)
    }

    #[doc(hidden)]
    pub fn resolved_model_policy_for_route(
        &self,
        base_context_config: &ContextConfig,
        route_ref: &ModelRouteRef,
    ) -> ResolvedRuntimeModelPolicy {
        let base_context_config = self.context_config_for_resolution(base_context_config);
        let canonical_model_ref = self
            .built_in_catalog
            .canonicalize_model_ref(&route_ref.model_ref());
        let canonical_route_ref = ModelRouteRef::new(
            route_ref.provider.clone(),
            route_ref.endpoint.clone(),
            canonical_model_ref.model,
        );
        self.built_in_catalog.resolve_route_policy(
            &canonical_route_ref,
            &self.model_overrides,
            &self.discovered_models,
            self.unknown_model_fallback.as_ref(),
            &base_context_config,
            self.configured_runtime_max_output_tokens,
        )
    }

    pub fn resolved_context_config(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
    ) -> ContextConfig {
        let policy = self.resolved_model_policy(base_context_config, model_override);
        let mut resolved = base_context_config.clone();
        resolved.prompt_budget_estimated_tokens = policy.prompt_budget_estimated_tokens;
        resolved.compaction_trigger_estimated_tokens = policy.compaction_trigger_estimated_tokens;
        resolved.compaction_keep_recent_estimated_tokens =
            policy.compaction_keep_recent_estimated_tokens;
        resolved
    }

    fn context_config_for_resolution(&self, base: &ContextConfig) -> ContextConfig {
        let mut context = base.clone();
        context.budget_overrides = ContextBudgetOverrides {
            prompt_budget_estimated_tokens: self
                .context_budget_overrides
                .prompt_budget_estimated_tokens
                .or(base.budget_overrides.prompt_budget_estimated_tokens),
            compaction_trigger_estimated_tokens: self
                .context_budget_overrides
                .compaction_trigger_estimated_tokens
                .or(base.budget_overrides.compaction_trigger_estimated_tokens),
            compaction_keep_recent_estimated_tokens: self
                .context_budget_overrides
                .compaction_keep_recent_estimated_tokens
                .or(base
                    .budget_overrides
                    .compaction_keep_recent_estimated_tokens),
        };
        context
    }

    pub fn available_models(&self) -> Vec<BuiltInModelMetadata> {
        let mut model_refs = self
            .built_in_catalog
            .list()
            .into_iter()
            .map(|model| model.model_ref)
            .collect::<HashSet<_>>();
        model_refs.extend(self.discovered_models.keys().map(|route| route.model_ref()));
        model_refs.extend(self.model_overrides.keys().cloned());
        let base_context_config = ContextConfig::default();
        let mut models = model_refs
            .into_iter()
            .map(|model_ref| self.resolved_catalog_entry(&base_context_config, &model_ref))
            .collect::<Vec<_>>();
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        models
    }

    fn resolved_catalog_entry(
        &self,
        base_context_config: &ContextConfig,
        model_ref: &ModelRef,
    ) -> BuiltInModelMetadata {
        let base_context_config = self.context_config_for_resolution(base_context_config);
        let canonical_model_ref = self.built_in_catalog.canonicalize_model_ref(model_ref);
        self.built_in_catalog.resolve_catalog_entry(
            &canonical_model_ref,
            &self.model_overrides,
            &self.discovered_models,
            self.unknown_model_fallback.as_ref(),
            &base_context_config,
            self.configured_runtime_max_output_tokens,
        )
    }

    pub fn available_model_routes(&self) -> Vec<ModelRouteRef> {
        let mut routes = self.built_in_catalog.list_routes();
        for model in self.available_models() {
            if !routes
                .iter()
                .any(|route| route.model_ref() == model.model_ref)
            {
                routes.push(self.preferred_model_route(&model.model_ref));
            }
        }
        routes.sort_by_key(ModelRouteRef::as_string);
        routes.dedup();
        routes
    }

    pub fn select_view_image_vision_model(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
        pending_fallback_model: Option<&ModelRouteRef>,
    ) -> ViewImageVisionSelection {
        self.select_view_image_vision_model_with_route(
            base_context_config,
            model_override,
            pending_fallback_model,
        )
        .selection
    }

    #[doc(hidden)]
    pub fn select_view_image_vision_model_with_route(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
        pending_fallback_model: Option<&ModelRouteRef>,
    ) -> ResolvedViewImageVisionSelection {
        let chain = self.provider_chain_for_turn(model_override, pending_fallback_model);
        let primary = chain
            .first()
            .cloned()
            .unwrap_or_else(|| self.effective_model(model_override));
        if let Some(model_ref) = &self.vision_model {
            return self.select_view_image_vision_model_from_candidates_with_route(
                base_context_config,
                primary,
                vec![model_ref.clone()],
                "explicit_vision_model_supports_image_input",
                "explicit_vision_model_unavailable",
            );
        }

        let mut candidates = Vec::new();
        candidates.push(primary.clone());
        for model_ref in &self.vision_candidate_models {
            if !candidates.iter().any(|existing| existing == model_ref) {
                candidates.push(model_ref.clone());
            }
        }
        for model_ref in chain {
            if !candidates.iter().any(|existing| existing == &model_ref) {
                candidates.push(model_ref);
            }
        }
        let mut discovered = self.discovered_models.keys().cloned().collect::<Vec<_>>();
        discovered.sort_by_key(ModelRouteRef::as_string);
        for model_ref in discovered {
            if !candidates.iter().any(|existing| existing == &model_ref) {
                candidates.push(model_ref);
            }
        }

        self.select_view_image_vision_model_from_candidates_with_route(
            base_context_config,
            primary,
            candidates,
            "auto_discovered_vision_model_supports_image_input",
            "no_configured_model_supports_view_image_observation",
        )
    }

    #[doc(hidden)]
    pub fn select_view_image_vision_model_for_call(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
        pending_fallback_model: Option<&ModelRouteRef>,
        requested: &ModelRouteRef,
    ) -> ResolvedViewImageVisionSelection {
        let primary = self
            .provider_chain_for_turn(model_override, pending_fallback_model)
            .into_iter()
            .next()
            .unwrap_or_else(|| self.effective_model(model_override));
        let mut resolved = self.select_view_image_vision_model_from_candidates_with_route(
            base_context_config,
            primary,
            vec![requested.clone()],
            "requested_vision_model_supports_image_input",
            "requested_vision_model_unavailable",
        );
        resolved.selection.requested_model =
            Some(self.canonicalize_model_route_ref(requested).as_string());
        resolved.selection.selection_source = Some("explicit_call".to_string());
        resolved
    }

    pub(crate) fn select_view_image_vision_model_from_candidates_with_route(
        &self,
        base_context_config: &ContextConfig,
        primary: ModelRouteRef,
        model_refs: Vec<ModelRouteRef>,
        selected_adapter_reason: &str,
        unavailable_reason: &str,
    ) -> ResolvedViewImageVisionSelection {
        let primary = self.canonicalize_model_route_ref(&primary);
        let mut canonical_model_refs = Vec::with_capacity(model_refs.len());
        for route_ref in model_refs {
            let route_ref = self.canonicalize_model_route_ref(&route_ref);
            if !canonical_model_refs.contains(&route_ref) {
                canonical_model_refs.push(route_ref);
            }
        }

        let mut candidates = Vec::new();
        let mut selected = None;

        for route_ref in &canonical_model_refs {
            let resolved = self.resolve_explicit_model_metadata(base_context_config, route_ref);
            let policy = resolved
                .as_ref()
                .map(|route| route.policy.clone())
                .unwrap_or_else(|| {
                    self.resolved_model_policy(base_context_config, Some(route_ref))
                });
            let image_input = policy.capabilities.image_input;
            let supported_transport = resolved.as_ref().is_some_and(|route| {
                ModelRouteCapability::VisionObservation
                    .transport_supports(route.endpoint.runtime_config.transport)
            });
            let reason = if !image_input {
                "model_lacks_image_input"
            } else if supported_transport {
                "model_advertises_image_input"
            } else {
                "provider_transport_unsupported_for_view_image_observation"
            };
            candidates.push(ViewImageVisionCandidate {
                provider: route_ref.provider.as_str().to_string(),
                model: route_ref.model.clone(),
                model_ref: route_ref.as_string(),
                image_input,
                reason: reason.to_string(),
            });
            if resolved.is_some_and(|route| route.capabilities.image_input) && selected.is_none() {
                selected = Some(route_ref.clone());
            }
        }

        let Some(selected) = selected else {
            return ResolvedViewImageVisionSelection {
                selection: ViewImageVisionSelection {
                    selected_mode: ViewImageSelectedMode::Unavailable,
                    requested_model: None,
                    resolved_model: None,
                    selection_source: Some(
                        if self.vision_model.is_some() {
                            "vision_default"
                        } else {
                            "automatic"
                        }
                        .to_string(),
                    ),
                    contract_version: Some(VIEW_IMAGE_CONTRACT_VERSION.to_string()),
                    vision_provider: None,
                    vision_model: None,
                    selection_reason: unavailable_reason.to_string(),
                    primary_provider: Some(primary.provider.as_str().to_string()),
                    primary_model: Some(primary.model.clone()),
                    candidates,
                },
                selected_route: None,
                primary_route: primary,
            };
        };

        let primary_supports_image = selected == primary;
        ResolvedViewImageVisionSelection {
            selection: ViewImageVisionSelection {
                requested_model: None,
                resolved_model: Some(selected.as_string()),
                selection_source: Some(
                    if self.vision_model.is_some() {
                        "vision_default"
                    } else {
                        "automatic"
                    }
                    .to_string(),
                ),
                contract_version: Some(VIEW_IMAGE_CONTRACT_VERSION.to_string()),
                selected_mode: if primary_supports_image {
                    ViewImageSelectedMode::NativeImageWithObservation
                } else {
                    ViewImageSelectedMode::VisionAdapter
                },
                vision_provider: Some(selected.provider.as_str().to_string()),
                vision_model: Some(selected.model.clone()),
                selection_reason: if primary_supports_image {
                    "current_primary_model_supports_image_input"
                } else {
                    selected_adapter_reason
                }
                .to_string(),
                primary_provider: Some(primary.provider.as_str().to_string()),
                primary_model: Some(primary.model.clone()),
                candidates,
            },
            selected_route: Some(selected),
            primary_route: primary,
        }
    }

    pub fn select_generate_image_route(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
        pending_fallback_model: Option<&ModelRouteRef>,
    ) -> Option<ResolvedModelRoute> {
        let candidates = self
            .image_generation_model
            .clone()
            .map(|model_ref| vec![model_ref])
            .unwrap_or_else(|| {
                self.provider_chain_for_turn(model_override, pending_fallback_model)
            });
        candidates.into_iter().find_map(|model_ref| {
            self.resolve_explicit_model_route(
                base_context_config,
                &model_ref,
                ModelRouteCapability::ImageGeneration,
            )
        })
    }

    /// An explicit per-call route never joins the default/fallback candidate chain.
    pub fn select_generate_image_route_for_call(
        &self,
        base_context_config: &ContextConfig,
        requested_route: Option<&ModelRouteRef>,
        model_override: Option<&ModelRouteRef>,
        pending_fallback_model: Option<&ModelRouteRef>,
    ) -> Option<ResolvedModelRoute> {
        if let Some(route) = requested_route {
            return self.resolve_explicit_model_route(
                base_context_config,
                route,
                ModelRouteCapability::ImageGeneration,
            );
        }
        self.select_generate_image_route(
            base_context_config,
            model_override,
            pending_fallback_model,
        )
    }

    pub fn select_generate_image_model(
        &self,
        base_context_config: &ContextConfig,
        model_override: Option<&ModelRouteRef>,
        pending_fallback_model: Option<&ModelRouteRef>,
    ) -> Option<ModelRouteRef> {
        self.select_generate_image_route(
            base_context_config,
            model_override,
            pending_fallback_model,
        )
        .map(|route| route.route_ref)
    }
}

fn deepseek_responses_runtime_config(default: &ProviderRuntimeConfig) -> ProviderRuntimeConfig {
    let base_url = deepseek_responses_base_url(&default.base_url);
    // Official search support must not leak into a private default-derived endpoint.
    let builtin_web_search = (base_url == "https://api.deepseek.com/v1")
        .then(|| default.builtin_web_search.clone())
        .flatten();
    ProviderRuntimeConfig {
        headers: Default::default(),
        timeouts: Default::default(),
        id: default.id.clone(),
        route_provider: default.route_provider.clone(),
        route_endpoint: ProviderEndpointId::parse("responses").expect("valid built-in endpoint"),
        transport: ProviderTransportKind::OpenAiResponses,
        base_url,
        auth: default.auth.clone(),
        credential: default.credential.clone(),
        credential_store_path: default.credential_store_path.clone(),
        codex_home: None,
        originator: None,
        reasoning_effort: default.reasoning_effort.clone(),
        context_management: Default::default(),
        builtin_web_search,
    }
}

fn deepseek_responses_base_url(default_base_url: &str) -> String {
    let base_url = default_base_url.trim_end_matches('/');
    if let Some(prefix) = base_url.strip_suffix("/anthropic") {
        format!("{prefix}/v1")
    } else if base_url.ends_with("/v1") {
        base_url.to_string()
    } else {
        format!("{base_url}/v1")
    }
}

impl Default for RuntimeModelCatalog {
    fn default() -> Self {
        Self {
            route_options: BTreeMap::new(),
            default_model: ModelRouteRef::parse("openai@default/gpt-5.4")
                .expect("valid default model route ref"),
            fallback_models: Vec::new(),
            vision_model: None,
            image_generation_model: None,
            vision_candidate_models: Vec::new(),
            disable_provider_fallback: false,
            provider_endpoints: Vec::new(),
            built_in_catalog: BuiltInModelCatalog::default(),
            discovered_models: HashMap::new(),
            model_overrides: HashMap::new(),
            model_route_overrides: HashMap::new(),
            provider_cache_overrides: HashMap::new(),
            unknown_model_fallback: None,
            configured_runtime_max_output_tokens: 8192,
            context_budget_overrides: ContextBudgetOverrides::default(),
        }
    }
}

#[doc(hidden)]
pub fn resolve_model_catalog(
    stored_config: &HolonConfigFile,
) -> Result<HashMap<ModelRef, ModelRuntimeOverride>> {
    stored_config
        .models
        .catalog
        .iter()
        .map(|(model_ref, override_config)| {
            Ok((
                ModelRef::parse(model_ref)?,
                validate_model_runtime_override(override_config.clone())?,
            ))
        })
        .collect()
}

fn canonicalize_route_ref(catalog: &BuiltInModelCatalog, route: &ModelRouteRef) -> ModelRouteRef {
    let model = catalog.canonicalize_model_ref(&route.model_ref());
    let (provider, legacy_endpoint) = built_in_provider_endpoint_identity(&route.provider)
        .expect("valid built-in route identity");
    let endpoint =
        if provider != route.provider && route.endpoint == ProviderEndpointId::default_endpoint() {
            legacy_endpoint
        } else {
            route.endpoint.clone()
        };
    ModelRouteRef::new(provider, endpoint, model.model)
}

#[doc(hidden)]
pub fn resolve_model_route_overrides(
    stored_config: &HolonConfigFile,
) -> Result<HashMap<ModelRouteRef, ModelRouteRuntimeOverride>> {
    let catalog = BuiltInModelCatalog::default();
    let mut resolved: HashMap<ModelRouteRef, ModelRouteRuntimeOverride> = HashMap::new();
    for (key, policy) in &stored_config.models.routes {
        let route = ModelRouteRef::parse(key)
            .with_context(|| format!("invalid models.routes key {key}"))?;
        if route
            .model
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '*' | '?' | '[' | ']' | '{' | '}'))
        {
            return Err(anyhow!(
                "invalid models.routes key {key}; expected an exact model id, not a pattern"
            ));
        }
        let route = canonicalize_route_ref(&catalog, &route);
        if let Some(previous) = resolved.get(&route) {
            if previous.anthropic_cache_control() != policy.anthropic_cache_control() {
                return Err(anyhow!(
                    "conflicting models.routes aliases for {}",
                    route.as_string()
                ));
            }
        } else {
            resolved.insert(route, policy.clone());
        }
    }
    Ok(resolved)
}

#[doc(hidden)]
pub fn explicit_provider_cache_overrides(config: &HolonConfigFile) -> HashMap<ProviderId, bool> {
    let mut overrides = HashMap::new();
    for (id, provider) in &config.providers {
        if let Some(cache) = provider.cache_capabilities {
            overrides.insert(id.clone(), cache.cache_control);
        }
    }
    // Plan aliases materialize after explicit provider ids, inheriting their base policy.
    for (id, provider) in &config.providers {
        let inherited_cache_control = overrides.get(id).copied();
        for (plan_id, plan) in &provider.plans {
            if plan.endpoint.is_some() {
                if let Ok(alias) = ProviderId::parse(&format!("{}-{plan_id}", id.as_str())) {
                    if let Some(cache_control) = inherited_cache_control {
                        overrides.insert(alias, cache_control);
                    } else {
                        overrides.remove(&alias);
                    }
                }
            }
        }
    }
    overrides
}

#[doc(hidden)]
pub fn validate_optional_model_runtime_override(
    override_config: Option<ModelRuntimeOverride>,
) -> Result<Option<ModelRuntimeOverride>> {
    override_config
        .map(validate_model_runtime_override)
        .transpose()
        .map(|value| value.filter(|entry| !entry.is_empty()))
}

/// A configured fallback entry: an explicit route ref or the `auto` marker,
/// which expands to one preferred route per authenticated provider.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum FallbackEntry {
    Auto,
    Route(ModelRouteRef),
}

pub(crate) fn parse_fallback_entry(value: &str) -> Result<FallbackEntry> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("auto") {
        return Ok(FallbackEntry::Auto);
    }
    ModelRouteRef::parse_compatible(trimmed).map(FallbackEntry::Route)
}

pub(crate) fn parse_fallback_entry_list(raw_value: &str) -> Result<Vec<FallbackEntry>> {
    let trimmed = raw_value.trim();
    if trimmed.starts_with('[') {
        let values: Vec<String> =
            serde_json::from_str(trimmed).context("expected a JSON string array")?;
        let parsed: Vec<FallbackEntry> = values
            .iter()
            .map(|s| s.trim())
            .filter(|value| !value.is_empty())
            .map(parse_fallback_entry)
            .collect::<Result<Vec<_>>>()?;
        if parsed.is_empty() {
            return Err(anyhow!("model ref list must not be empty"));
        }
        return Ok(parsed);
    }
    let values = raw_value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(parse_fallback_entry)
        .collect::<Result<Vec<_>>>()?;
    if values.is_empty() {
        return Err(anyhow!("model ref list must not be empty"));
    }
    Ok(values)
}

#[doc(hidden)]
pub fn resolve_model_selection_for_load_mode(
    explicit_default: Option<ModelRouteRef>,
    explicit_fallbacks: Option<Vec<FallbackEntry>>,
    providers: &ProviderRegistry,
    model_overrides: &HashMap<ModelRef, ModelRuntimeOverride>,
    skip_authenticated_model_resolution: bool,
) -> Result<(ModelRouteRef, Vec<ModelRouteRef>)> {
    if skip_authenticated_model_resolution {
        let default_model = explicit_default.unwrap_or_else(|| {
            ModelRouteRef::new(
                ProviderId::openai(),
                ProviderEndpointId::default_endpoint(),
                "unknown",
            )
        });
        // Auto entries cannot expand without authenticated providers; keep
        // only explicit routes in modes that skip authenticated resolution.
        let fallback_models = explicit_fallbacks
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| match entry {
                FallbackEntry::Route(route) => Some(route),
                FallbackEntry::Auto => None,
            })
            .collect();
        return Ok((
            default_model.clone(),
            dedupe_fallback_models(fallback_models),
        ));
    }

    resolve_model_selection_from_explicit(
        explicit_default,
        explicit_fallbacks,
        providers,
        model_overrides,
    )
}

#[doc(hidden)]
pub fn resolve_model_selection_from_explicit(
    explicit_default: Option<ModelRouteRef>,
    explicit_fallbacks: Option<Vec<FallbackEntry>>,
    providers: &ProviderRegistry,
    model_overrides: &HashMap<ModelRef, ModelRuntimeOverride>,
) -> Result<(ModelRouteRef, Vec<ModelRouteRef>)> {
    let needs_auth_candidates = explicit_default.is_none()
        || explicit_fallbacks
            .as_ref()
            .map(|entries| entries.iter().any(|entry| *entry == FallbackEntry::Auto))
            .unwrap_or(true);
    let auth_candidates = if needs_auth_candidates {
        authenticated_model_route_candidates(providers, model_overrides)
    } else {
        Vec::new()
    };

    let default_model = explicit_default
        .or_else(|| auth_candidates.first().cloned())
        .ok_or_else(|| {
            anyhow!(
                "no default model configured and no authenticated provider with a known model is available; set HOLON_MODEL or model.default, or configure provider credentials"
            )
        })?;
    // Unset fallbacks default to auto; auto entries expand in place to the
    // authenticated candidates without excluding the default model.
    let fallback_entries = explicit_fallbacks.unwrap_or_else(|| vec![FallbackEntry::Auto]);
    let mut fallback_models = Vec::new();
    for entry in fallback_entries {
        match entry {
            FallbackEntry::Auto => fallback_models.extend(auth_candidates.iter().cloned()),
            FallbackEntry::Route(route) => fallback_models.push(route),
        }
    }

    Ok((
        default_model.clone(),
        dedupe_fallback_models(fallback_models),
    ))
}

#[doc(hidden)]
pub fn resolve_default_model(stored_config: &HolonConfigFile) -> Result<Option<ModelRouteRef>> {
    if let Ok(value) = env::var("HOLON_MODEL") {
        return ModelRouteRef::parse_compatible(&value).map(Some);
    }
    if let Some(value) = &stored_config.model.default {
        return ModelRouteRef::parse_compatible(value).map(Some);
    }
    Ok(None)
}

#[doc(hidden)]
pub fn resolve_fallback_models(
    stored_config: &HolonConfigFile,
) -> Result<Option<Vec<FallbackEntry>>> {
    if let Ok(value) = env::var("HOLON_MODEL_FALLBACKS") {
        Ok(Some(parse_fallback_entry_list(&value)?))
    } else if !stored_config.model.fallbacks.is_empty() {
        Ok(Some(
            stored_config
                .model
                .fallbacks
                .iter()
                .map(|value| parse_fallback_entry(value))
                .collect::<Result<Vec<_>>>()?,
        ))
    } else {
        Ok(None)
    }
}

#[doc(hidden)]
pub fn resolve_vision_model(stored_config: &HolonConfigFile) -> Result<Option<ModelRouteRef>> {
    if let Ok(value) = env::var("HOLON_VISION_MODEL") {
        return ModelRouteRef::parse_compatible(&value).map(Some);
    }
    if let Some(value) = &stored_config.vision.default {
        return ModelRouteRef::parse_compatible(value).map(Some);
    }
    Ok(None)
}

pub(crate) fn authenticated_provider_ids(providers: &ProviderRegistry) -> Vec<ProviderId> {
    let mut provider_ids = providers
        .values()
        .filter(|provider| provider_has_usable_auth(provider))
        .map(|provider| provider.id.clone())
        .collect::<Vec<_>>();
    provider_ids.sort_by(|left, right| {
        provider_auth_priority(left)
            .cmp(&provider_auth_priority(right))
            .then_with(|| left.as_str().cmp(right.as_str()))
    });

    provider_ids
}

#[doc(hidden)]
pub fn provider_has_usable_auth(provider: &ProviderRuntimeConfig) -> bool {
    match provider.auth.source {
        CredentialSource::Env => {
            provider.has_configured_credential()
                || holon_domain::model_values::built_in_provider_allows_anonymous_access(
                    provider.route_provider.as_str(),
                )
        }
        CredentialSource::AuthProfile => {
            provider.has_configured_credential()
                || (provider.id.is_openai_codex()
                    && provider.auth.profile.as_deref() == Some(OPENAI_CODEX_CREDENTIAL_PROFILE)
                    && provider
                        .codex_home
                        .as_deref()
                        .map(|home| {
                            codex_cli_auth_file_exists(home)
                                && load_codex_cli_credential(home).is_ok()
                        })
                        .unwrap_or(false))
        }
        CredentialSource::ExternalCli => {
            provider.auth.external.as_deref() == Some("codex_cli")
                && provider
                    .codex_home
                    .as_deref()
                    .map(|home| {
                        codex_cli_auth_file_exists(home) && load_codex_cli_credential(home).is_ok()
                    })
                    .unwrap_or(false)
        }
        CredentialSource::None => provider.auth.kind == CredentialKind::None,
        CredentialSource::CredentialProcess => false,
    }
}

pub(crate) fn provider_auth_priority(provider: &ProviderId) -> usize {
    match provider.as_str() {
        ProviderId::OPENAI_CODEX => 0,
        ProviderId::OPENAI => 1,
        ProviderId::ANTHROPIC => 2,
        ProviderId::GEMINI => 3,
        _ => 100,
    }
}

pub(crate) fn preferred_override_model_for_provider(
    provider: &ProviderId,
    model_overrides: &HashMap<ModelRef, ModelRuntimeOverride>,
) -> Option<ModelRef> {
    let mut models = model_overrides
        .keys()
        .filter(|model| model.provider == *provider)
        .cloned()
        .collect::<Vec<_>>();
    models.sort_by_key(ModelRef::as_string);
    models.into_iter().next()
}

pub(crate) fn dedupe_fallback_models(configured: Vec<ModelRouteRef>) -> Vec<ModelRouteRef> {
    configured.into_iter().fold(Vec::new(), |mut acc, model| {
        if !acc.iter().any(|existing| existing == &model) {
            acc.push(model);
        }
        acc
    })
}

#[cfg(test)]
mod tests;

pub(crate) fn parse_model_catalog_value(
    raw_value: &str,
) -> Result<BTreeMap<String, ModelRuntimeOverride>> {
    let parsed: BTreeMap<String, ModelRuntimeOverride> =
        serde_json::from_str(raw_value).context("models.catalog expects a JSON object")?;
    let mut validated = BTreeMap::new();
    for (model_ref, override_config) in parsed {
        ModelRef::parse(&model_ref)?;
        validated.insert(model_ref, validate_model_runtime_override(override_config)?);
    }
    Ok(validated)
}

pub(crate) fn parse_model_route_overrides_value(
    raw_value: &str,
) -> Result<BTreeMap<String, ModelRouteRuntimeOverride>> {
    let routes: BTreeMap<String, ModelRouteRuntimeOverride> =
        serde_json::from_str(raw_value).context("models.routes expects a JSON object")?;
    let config = HolonConfigFile {
        models: ModelsConfigFile {
            routes,
            ..Default::default()
        },
        ..Default::default()
    };
    resolve_model_route_overrides(&config)?;
    Ok(config.models.routes)
}

pub(crate) fn parse_optional_model_runtime_override(
    raw_value: &str,
) -> Result<Option<ModelRuntimeOverride>> {
    if raw_value.trim().eq_ignore_ascii_case("null") {
        return Ok(None);
    }
    let parsed: ModelRuntimeOverride =
        serde_json::from_str(raw_value).context("expected a JSON object or null")?;
    validate_optional_model_runtime_override(Some(parsed))
}

pub(crate) fn validate_model_runtime_override(
    override_config: ModelRuntimeOverride,
) -> Result<ModelRuntimeOverride> {
    if let Some(percent) = override_config.effective_context_window_percent {
        if percent == 0 || percent > 100 {
            return Err(anyhow!(
                "effective_context_window_percent expects an integer from 1 to 100"
            ));
        }
    }
    if let (Some(window), Some(prompt_budget)) = (
        override_config.context_window_tokens,
        override_config.prompt_budget_estimated_tokens,
    ) {
        if prompt_budget > window {
            return Err(anyhow!(
                "prompt_budget_estimated_tokens must not exceed context_window_tokens"
            ));
        }
    }
    if let (Some(trigger), Some(prompt_budget)) = (
        override_config.compaction_trigger_estimated_tokens,
        override_config.prompt_budget_estimated_tokens,
    ) {
        if trigger > prompt_budget {
            return Err(anyhow!(
                "compaction_trigger_estimated_tokens must not exceed prompt_budget_estimated_tokens"
            ));
        }
    }
    if let (Some(keep_recent), Some(trigger)) = (
        override_config.compaction_keep_recent_estimated_tokens,
        override_config.compaction_trigger_estimated_tokens,
    ) {
        if keep_recent > trigger {
            return Err(anyhow!(
                "compaction_keep_recent_estimated_tokens must not exceed compaction_trigger_estimated_tokens"
            ));
        }
    }
    if override_config.is_empty() {
        return Ok(ModelRuntimeOverride::default());
    }
    Ok(override_config)
}

pub(crate) fn ensure_unknown_model_fallback(
    config: &mut HolonConfigFile,
) -> &mut ModelRuntimeOverride {
    config
        .model
        .unknown_fallback
        .get_or_insert_with(ModelRuntimeOverride::default)
}

pub(crate) fn clear_unknown_model_fallback_field(
    config: &mut HolonConfigFile,
    clear: impl FnOnce(&mut ModelRuntimeOverride),
) {
    if let Some(value) = config.model.unknown_fallback.as_mut() {
        clear(value);
        if value.is_empty() {
            config.model.unknown_fallback = None;
        }
    }
}
