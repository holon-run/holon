//! Assemble providers and model availability from resolved application inputs.

use std::path::Path;

use holon_config::{ModelCatalogConfig, ModelCatalogSource};
use holon_domain::ContextConfig;

pub mod catalog;
pub mod diagnostics;
pub mod exposure;
pub mod media;
pub mod model_query;
mod registry;
mod transports;

pub use registry::build_provider_for_route;
pub use transports::{
    AnthropicProvider, GeminiProvider, OpenAiChatCompletionsProvider, OpenAiCodexProvider,
    OpenAiProvider,
};

/// Inputs shared by model selection, availability, and provider construction.
pub struct RoutingConfig<'a> {
    pub catalog: ModelCatalogConfig<'a>,
    pub context: ContextConfig,
    pub home_dir: &'a Path,
}

impl ModelCatalogSource for RoutingConfig<'_> {
    fn model_catalog_config(&self) -> ModelCatalogConfig<'_> {
        self.catalog
    }
}

#[cfg(test)]
mod tests;
