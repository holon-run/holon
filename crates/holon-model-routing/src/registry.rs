use std::{path::Path, sync::Arc};

use anyhow::Result;

use holon_config::{ProviderTransportKind, ResolvedModelRoute};

use super::{
    transports::{
        GeminiProvider, OpenAiChatCompletionsProvider, OpenAiCodexProvider, OpenAiCompactionPolicy,
        OpenAiProvider,
    },
    AnthropicProvider,
};

use holon_provider::provider::AgentProvider;

type ProviderBuilder = fn(&Path, &ResolvedModelRoute) -> Result<Arc<dyn AgentProvider>>;

pub(crate) struct ProviderTransportDefinition {
    pub(crate) kind: ProviderTransportKind,
    builder: ProviderBuilder,
}

const TRANSPORT_DEFINITIONS: &[ProviderTransportDefinition] = &[
    ProviderTransportDefinition {
        kind: ProviderTransportKind::OpenAiCodexResponses,
        builder: build_openai_codex_provider,
    },
    ProviderTransportDefinition {
        kind: ProviderTransportKind::OpenAiResponses,
        builder: build_openai_provider,
    },
    ProviderTransportDefinition {
        kind: ProviderTransportKind::OpenAiChatCompletions,
        builder: build_openai_chat_completions_provider,
    },
    ProviderTransportDefinition {
        kind: ProviderTransportKind::AnthropicMessages,
        builder: build_anthropic_provider,
    },
    ProviderTransportDefinition {
        kind: ProviderTransportKind::GeminiGenerateContent,
        builder: build_gemini_provider,
    },
    ProviderTransportDefinition {
        kind: ProviderTransportKind::AiEvaluationModel,
        builder: build_ai_evaluation_model_provider,
    },
];

#[cfg(test)]
fn provider_transport_definitions() -> &'static [ProviderTransportDefinition] {
    TRANSPORT_DEFINITIONS
}

fn provider_transport_definition(
    kind: ProviderTransportKind,
) -> &'static ProviderTransportDefinition {
    TRANSPORT_DEFINITIONS
        .iter()
        .find(|definition| definition.kind == kind)
        .expect("every provider transport kind must have one definition")
}

pub fn build_provider_for_route(
    home_dir: &Path,
    route: &ResolvedModelRoute,
) -> Result<Arc<dyn AgentProvider>> {
    (provider_transport_definition(route.provider_config().transport).builder)(home_dir, route)
}

/// The evaluation-model wire family only serves Decision requests. Agent turns
/// select their provider from this registry, so the missing builder is the
/// explicit boundary rather than an implicit failure somewhere deeper.
fn build_ai_evaluation_model_provider(
    _home_dir: &Path,
    route: &ResolvedModelRoute,
) -> Result<Arc<dyn AgentProvider>> {
    anyhow::bail!(
        "provider {} transport {} serves Decision requests only and cannot run agent turns",
        route.provider_config().id.as_str(),
        ProviderTransportKind::AiEvaluationModel.as_str()
    )
}

fn openai_compaction_policy(route: &ResolvedModelRoute) -> OpenAiCompactionPolicy {
    let remote_trigger = holon_domain::default_openai_remote_compaction_trigger_estimated_tokens(
        route.policy.prompt_budget_estimated_tokens,
    )
    .min(route.policy.compaction_trigger_estimated_tokens);
    OpenAiCompactionPolicy {
        trigger_input_tokens: remote_trigger as u64,
    }
}

fn build_openai_codex_provider(
    home_dir: &Path,
    route: &ResolvedModelRoute,
) -> Result<Arc<dyn AgentProvider>> {
    Ok(Arc::new(
        OpenAiCodexProvider::from_runtime_config_with_compaction_policy_and_context_window(
            route.provider_config(),
            &route.model_ref.model,
            route.policy.runtime_max_output_tokens,
            route.policy.context_window_tokens,
            home_dir,
            openai_compaction_policy(route),
            route.policy.verbosity,
            route.policy.capabilities.supports_reasoning,
        )?
        .with_service_tier(route.service_tier),
    ))
}

fn build_openai_provider(
    home_dir: &Path,
    route: &ResolvedModelRoute,
) -> Result<Arc<dyn AgentProvider>> {
    Ok(Arc::new(
        OpenAiProvider::from_runtime_config_with_compaction_policy_and_context_window(
            route.provider_config(),
            &route.model_ref.model,
            route.policy.runtime_max_output_tokens,
            route.policy.context_window_tokens,
            home_dir,
            openai_compaction_policy(route),
        )?
        .with_service_tier(route.service_tier),
    ))
}

fn build_anthropic_provider(
    home_dir: &Path,
    route: &ResolvedModelRoute,
) -> Result<Arc<dyn AgentProvider>> {
    let cache_policy = route.capabilities.endpoint.anthropic_cache.ok_or_else(|| {
        anyhow::anyhow!(
            "missing resolved Anthropic cache policy for {}",
            route.route_ref.as_string()
        )
    })?;
    Ok(Arc::new(
        AnthropicProvider::from_runtime_config_with_context_window(
            route.provider_config(),
            &route.model_ref.model,
            route.policy.runtime_max_output_tokens,
            route.policy.context_window_tokens,
            home_dir,
            route.policy.capabilities.supports_reasoning,
        )?
        .with_cache_policy(cache_policy, route.route_ref.as_string()),
    ))
}

fn build_openai_chat_completions_provider(
    home_dir: &Path,
    route: &ResolvedModelRoute,
) -> Result<Arc<dyn AgentProvider>> {
    Ok(Arc::new(
        OpenAiChatCompletionsProvider::from_resolved_runtime_config_with_context_window(
            route.provider_config(),
            &route.model_ref.model,
            route.policy.runtime_max_output_tokens,
            route.policy.context_window_tokens,
            home_dir,
        )?
        .with_service_tier(route.service_tier),
    ))
}

fn build_gemini_provider(
    home_dir: &Path,
    route: &ResolvedModelRoute,
) -> Result<Arc<dyn AgentProvider>> {
    Ok(Arc::new(
        GeminiProvider::from_runtime_config_with_context_window(
            route.provider_config(),
            &route.model_ref.model,
            route.policy.runtime_max_output_tokens,
            route.policy.context_window_tokens,
            home_dir,
        )?,
    ))
}

#[cfg(test)]
mod tests;
