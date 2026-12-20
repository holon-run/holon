use super::*;
use crate::config::ProviderRuntimeConfig;
use std::path::Path;

impl OpenAiProvider {
    pub fn from_runtime_config(
        config: &ProviderRuntimeConfig,
        model: &str,
        output: u32,
        home: &Path,
        version: &'static str,
    ) -> Result<Self> {
        Self::from_runtime_config_with_compaction_policy_and_context_window(
            config,
            model,
            output,
            None,
            home,
            OpenAiCompactionPolicy {
                trigger_input_tokens: u64::MAX,
            },
            version,
        )
    }
}

impl OpenAiChatCompletionsProvider {
    pub fn from_runtime_config(
        config: &ProviderRuntimeConfig,
        model: &str,
        output: u32,
        home: &Path,
        version: &'static str,
    ) -> Result<Self> {
        Self::from_resolved_runtime_config_with_context_window(
            config, model, output, None, home, version,
        )
    }
}

impl OpenAiCodexProvider {
    pub fn from_runtime_config(
        config: &ProviderRuntimeConfig,
        model: &str,
        output: u32,
        home: &Path,
        reasoning: bool,
        version: &'static str,
    ) -> Result<Self> {
        Self::from_runtime_config_with_compaction_policy_and_context_window(
            config,
            model,
            output,
            None,
            home,
            OpenAiCompactionPolicy {
                trigger_input_tokens: u64::MAX,
            },
            Some(holon_domain::model_values::ModelVerbosity::Low),
            reasoning,
            version,
        )
    }
}
