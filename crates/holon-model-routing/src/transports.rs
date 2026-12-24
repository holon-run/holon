//! App configuration and compatibility constructors for the provider adapters.
use std::{collections::HashMap, path::Path};

use anyhow::Result;
use async_trait::async_trait;
use holon_provider::provider::transports as adapters;

use holon_config::{
    ModelRef, ModelRouteRef, ProviderId, ProviderRuntimeConfig, RuntimeModelCatalog, ServiceTier,
};
use holon_domain::{ContextConfig, ToolSpec};
use holon_model_catalog::{
    ModelRuntimeOverride, ModelVerbosity, ResolvedAnthropicCachePolicy, ResolvedRuntimeModelPolicy,
};
use holon_provider::provider::{
    AgentProvider, ContextRetryPreview, ContinuationScopeId, ProviderAttemptTimeline,
    ProviderBuiltinWebSearchCapability, ProviderContextManagementPolicy,
    ProviderGenerateImageRequest, ProviderGenerateImageResponse, ProviderInputTokenCountOutcome,
    ProviderNativeSearchFailure, ProviderNativeSearchOutcome, ProviderNativeWebSearchRequest,
    ProviderPromptCapability, ProviderQuotaIdentity, ProviderTurnRequest, ProviderTurnResponse,
    RemoteCompactionWindowState,
};

use crate::RoutingConfig;
pub(crate) use adapters::OpenAiCompactionPolicy;

const HOLON_VERSION: &str = env!("HOLON_PRODUCT_VERSION");

macro_rules! delegate_provider {
    ($name:ident) => {
        #[derive(Clone)]
        pub struct $name(adapters::$name);

        #[async_trait]
        impl AgentProvider for $name {
            async fn complete_turn(
                &self,
                request: ProviderTurnRequest,
            ) -> Result<ProviderTurnResponse> {
                self.0.complete_turn(request).await
            }

            fn transport_id(&self) -> Option<&'static str> {
                self.0.transport_id()
            }

            fn preview_context_retry(
                &self,
                previous: &ProviderTurnRequest,
                candidate: &ProviderTurnRequest,
            ) -> Option<ContextRetryPreview> {
                self.0.preview_context_retry(previous, candidate)
            }

            async fn count_request_input_tokens(
                &self,
                request: &ProviderTurnRequest,
            ) -> ProviderInputTokenCountOutcome {
                self.0.count_request_input_tokens(request).await
            }

            fn quota_identity(&self) -> Option<ProviderQuotaIdentity> {
                self.0.quota_identity()
            }

            fn select_model_lineage(
                &self,
                model_ref: &ModelRouteRef,
            ) -> Option<std::sync::Arc<dyn AgentProvider>> {
                self.0.select_model_lineage(model_ref)
            }

            async fn generate_image(
                &self,
                request: ProviderGenerateImageRequest,
            ) -> Result<ProviderGenerateImageResponse> {
                self.0.generate_image(request).await
            }

            fn prompt_capabilities(&self) -> Vec<ProviderPromptCapability> {
                self.0.prompt_capabilities()
            }

            fn supports_freeform_grammar_tools(&self) -> bool {
                self.0.supports_freeform_grammar_tools()
            }

            fn prompt_tool_specs(&self, tools: &[ToolSpec]) -> Vec<ToolSpec> {
                self.0.prompt_tool_specs(tools)
            }

            fn builtin_web_search(&self) -> Option<ProviderBuiltinWebSearchCapability> {
                self.0.builtin_web_search()
            }

            async fn probe_builtin_web_search(
                &self,
                request: ProviderNativeWebSearchRequest,
            ) -> Result<()> {
                self.0.probe_builtin_web_search(request).await
            }

            async fn native_web_search(
                &self,
                request: ProviderNativeWebSearchRequest,
                query: &str,
            ) -> std::result::Result<ProviderNativeSearchOutcome, ProviderNativeSearchFailure> {
                self.0.native_web_search(request, query).await
            }

            fn context_management_policy(&self) -> Option<ProviderContextManagementPolicy> {
                self.0.context_management_policy()
            }

            fn remote_compaction_window_state(
                &self,
                scope: &ContinuationScopeId,
            ) -> Option<RemoteCompactionWindowState> {
                self.0.remote_compaction_window_state(scope)
            }

            fn reset_remote_continuation_state(&self, scope: &ContinuationScopeId) {
                self.0.reset_remote_continuation_state(scope);
            }

            fn resolved_image_input_support(&self) -> Option<bool> {
                self.0.resolved_image_input_support()
            }

            async fn complete_turn_with_diagnostics(
                &self,
                request: ProviderTurnRequest,
            ) -> Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)> {
                self.0.complete_turn_with_diagnostics(request).await
            }

            #[cfg(any(test, feature = "runtime-tests"))]
            fn configured_model_refs(&self) -> Vec<String> {
                self.0.configured_model_refs()
            }
        }
    };
}

delegate_provider!(OpenAiProvider);

impl OpenAiProvider {
    pub fn from_config<'a>(config: impl Into<RoutingConfig<'a>>, model: &str) -> Result<Self> {
        let config = config.into();
        let provider_config = config
            .catalog
            .providers
            .get(&ProviderId::openai())
            .ok_or_else(|| anyhow::anyhow!("missing openai provider config"))?;
        let policy = openai_model_policy_from_config(&config, ProviderId::openai(), model);
        Self::from_runtime_config_with_compaction_policy_and_context_window(
            provider_config,
            model,
            policy.runtime_max_output_tokens,
            policy.context_window_tokens,
            config.home_dir,
            OpenAiCompactionPolicy {
                trigger_input_tokens:
                    holon_domain::default_openai_remote_compaction_trigger_estimated_tokens(
                        policy.prompt_budget_estimated_tokens,
                    )
                    .min(policy.compaction_trigger_estimated_tokens) as u64,
            },
        )
    }

    pub fn from_runtime_config(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        trace_home_dir: &Path,
    ) -> Result<Self> {
        let policy =
            openai_model_policy_for_runtime_config(provider_config, model, max_output_tokens);
        Self::from_runtime_config_with_compaction_policy_and_context_window(
            provider_config,
            model,
            policy.runtime_max_output_tokens,
            policy.context_window_tokens,
            trace_home_dir,
            OpenAiCompactionPolicy {
                trigger_input_tokens:
                    holon_domain::default_openai_remote_compaction_trigger_estimated_tokens(
                        policy.prompt_budget_estimated_tokens,
                    )
                    .min(policy.compaction_trigger_estimated_tokens) as u64,
            },
        )
    }

    pub fn from_runtime_config_with_compaction_policy_and_context_window(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        context_window_tokens: Option<usize>,
        trace_home_dir: &Path,
        compaction_policy: OpenAiCompactionPolicy,
    ) -> Result<Self> {
        adapters::OpenAiProvider::from_runtime_config_with_compaction_policy_and_context_window(
            provider_config,
            model,
            max_output_tokens,
            context_window_tokens,
            trace_home_dir,
            compaction_policy,
            HOLON_VERSION,
        )
        .map(Self)
    }

    pub(crate) fn with_service_tier(self, tier: Option<ServiceTier>) -> Self {
        Self(self.0.with_service_tier(tier))
    }
}

delegate_provider!(OpenAiChatCompletionsProvider);

impl OpenAiChatCompletionsProvider {
    pub fn from_config<'a>(config: impl Into<RoutingConfig<'a>>, model: &str) -> Result<Self> {
        let config = config.into();
        let provider_config = config
            .catalog
            .providers
            .get(&ProviderId::openai())
            .ok_or_else(|| anyhow::anyhow!("missing openai provider config"))?;
        let policy = openai_model_policy_from_config(&config, ProviderId::openai(), model);
        Self::from_resolved_runtime_config_with_context_window(
            provider_config,
            model,
            policy.runtime_max_output_tokens,
            policy.context_window_tokens,
            config.home_dir,
        )
    }

    pub fn from_runtime_config(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        trace_home_dir: &Path,
    ) -> Result<Self> {
        let policy =
            openai_model_policy_for_runtime_config(provider_config, model, max_output_tokens);
        Self::from_resolved_runtime_config_with_context_window(
            provider_config,
            model,
            policy.runtime_max_output_tokens,
            policy.context_window_tokens,
            trace_home_dir,
        )
    }

    pub(crate) fn from_resolved_runtime_config_with_context_window(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        resolved_max_output_tokens: u32,
        context_window_tokens: Option<usize>,
        trace_home_dir: &Path,
    ) -> Result<Self> {
        adapters::OpenAiChatCompletionsProvider::from_resolved_runtime_config_with_context_window(
            provider_config,
            model,
            resolved_max_output_tokens,
            context_window_tokens,
            trace_home_dir,
            HOLON_VERSION,
        )
        .map(Self)
    }

    pub(crate) fn with_service_tier(self, tier: Option<ServiceTier>) -> Self {
        Self(self.0.with_service_tier(tier))
    }
}

delegate_provider!(OpenAiCodexProvider);

impl OpenAiCodexProvider {
    pub fn from_config<'a>(config: impl Into<RoutingConfig<'a>>, model: &str) -> Result<Self> {
        let config = config.into();
        let provider_config = config
            .catalog
            .providers
            .get(&ProviderId::openai_codex())
            .ok_or_else(|| anyhow::anyhow!("missing openai-codex provider config"))?;
        let policy = openai_model_policy_from_config(&config, ProviderId::openai_codex(), model);
        Self::from_runtime_config_with_compaction_policy_and_context_window(
            provider_config,
            model,
            policy.runtime_max_output_tokens,
            policy.context_window_tokens,
            config.home_dir,
            OpenAiCompactionPolicy {
                trigger_input_tokens:
                    holon_domain::default_openai_remote_compaction_trigger_estimated_tokens(
                        policy.prompt_budget_estimated_tokens,
                    )
                    .min(policy.compaction_trigger_estimated_tokens) as u64,
            },
            policy.verbosity,
            policy.capabilities.supports_reasoning,
        )
    }

    pub fn from_runtime_config(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        trace_home_dir: &Path,
        supports_reasoning: bool,
    ) -> Result<Self> {
        let policy =
            openai_model_policy_for_runtime_config(provider_config, model, max_output_tokens);
        Self::from_runtime_config_with_compaction_policy_and_context_window(
            provider_config,
            model,
            policy.runtime_max_output_tokens,
            policy.context_window_tokens,
            trace_home_dir,
            OpenAiCompactionPolicy {
                trigger_input_tokens:
                    holon_domain::default_openai_remote_compaction_trigger_estimated_tokens(
                        policy.prompt_budget_estimated_tokens,
                    )
                    .min(policy.compaction_trigger_estimated_tokens) as u64,
            },
            policy.verbosity,
            supports_reasoning,
        )
    }

    pub fn from_runtime_config_with_compaction_policy_and_context_window(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        context_window_tokens: Option<usize>,
        trace_home_dir: &Path,
        compaction_policy: OpenAiCompactionPolicy,
        verbosity: Option<ModelVerbosity>,
        supports_reasoning: bool,
    ) -> Result<Self> {
        adapters::OpenAiCodexProvider::from_runtime_config_with_compaction_policy_and_context_window(provider_config, model, max_output_tokens, context_window_tokens, trace_home_dir, compaction_policy, verbosity, supports_reasoning, HOLON_VERSION).map(Self)
    }

    pub(crate) fn with_service_tier(self, tier: Option<ServiceTier>) -> Self {
        Self(self.0.with_service_tier(tier))
    }
}

delegate_provider!(AnthropicProvider);

impl AnthropicProvider {
    pub fn from_config<'a>(config: impl Into<RoutingConfig<'a>>) -> Result<Self> {
        Self::from_config_with_model(config, "claude-sonnet-4-6")
    }

    pub fn from_config_with_model<'a>(
        config: impl Into<RoutingConfig<'a>>,
        model: &str,
    ) -> Result<Self> {
        let config = config.into();
        let provider_config = config
            .catalog
            .providers
            .get(&ProviderId::anthropic())
            .ok_or_else(|| anyhow::anyhow!("missing anthropic provider config"))?;
        Self::from_runtime_config(
            provider_config,
            model,
            config.catalog.runtime_max_output_tokens,
            config.home_dir,
            true,
        )
    }

    pub fn from_runtime_config(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        trace_home_dir: &Path,
        supports_reasoning: bool,
    ) -> Result<Self> {
        adapters::AnthropicProvider::from_runtime_config(
            provider_config,
            model,
            max_output_tokens,
            trace_home_dir,
            supports_reasoning,
            HOLON_VERSION,
        )
        .map(Self)
    }

    pub fn from_runtime_config_with_context_window(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        context_window_tokens: Option<usize>,
        trace_home_dir: &Path,
        supports_reasoning: bool,
    ) -> Result<Self> {
        adapters::AnthropicProvider::from_runtime_config_with_context_window(
            provider_config,
            model,
            max_output_tokens,
            context_window_tokens,
            trace_home_dir,
            supports_reasoning,
            HOLON_VERSION,
        )
        .map(Self)
    }

    pub(crate) fn with_cache_policy(
        self,
        policy: ResolvedAnthropicCachePolicy,
        model_route: String,
    ) -> Self {
        Self(self.0.with_cache_policy(policy, model_route))
    }
}

delegate_provider!(GeminiProvider);

impl GeminiProvider {
    pub fn from_runtime_config(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        trace_home_dir: &Path,
    ) -> Result<Self> {
        adapters::GeminiProvider::from_runtime_config(
            provider_config,
            model,
            max_output_tokens,
            trace_home_dir,
            HOLON_VERSION,
        )
        .map(Self)
    }

    pub fn from_runtime_config_with_context_window(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        context_window_tokens: Option<usize>,
        trace_home_dir: &Path,
    ) -> Result<Self> {
        adapters::GeminiProvider::from_runtime_config_with_context_window(
            provider_config,
            model,
            max_output_tokens,
            context_window_tokens,
            trace_home_dir,
            HOLON_VERSION,
        )
        .map(Self)
    }
}

fn openai_model_policy_from_config(
    config: &RoutingConfig<'_>,
    provider: ProviderId,
    model: &str,
) -> ResolvedRuntimeModelPolicy {
    let route_ref = config
        .catalog
        .providers
        .get(&provider)
        .map(|provider_config| {
            ModelRouteRef::new(
                provider_config.route_provider.clone(),
                provider_config.route_endpoint.clone(),
                model,
            )
        })
        .unwrap_or_else(|| ModelRouteRef::from_legacy_model_ref(&ModelRef::new(provider, model)));
    RuntimeModelCatalog::from_config(config)
        .resolved_model_policy(&config.context, Some(&route_ref))
}

fn openai_model_policy_for_runtime_config(
    provider_config: &ProviderRuntimeConfig,
    model: &str,
    max_output_tokens: u32,
) -> ResolvedRuntimeModelPolicy {
    let model_ref = ModelRef::new(provider_config.route_provider.clone(), model);
    let route_ref = ModelRouteRef::new(
        provider_config.route_provider.clone(),
        provider_config.route_endpoint.clone(),
        model,
    );
    let mut model_overrides = HashMap::new();
    model_overrides.insert(
        model_ref,
        ModelRuntimeOverride {
            runtime_max_output_tokens: Some(max_output_tokens),
            ..ModelRuntimeOverride::default()
        },
    );
    RuntimeModelCatalog {
        model_overrides,
        configured_runtime_max_output_tokens: max_output_tokens,
        ..RuntimeModelCatalog::default()
    }
    .resolved_model_policy(&ContextConfig::default(), Some(&route_ref))
}

#[cfg(test)]
mod tests;
