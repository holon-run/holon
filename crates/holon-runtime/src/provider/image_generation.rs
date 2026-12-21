use serde_json::Value;

pub use holon_provider::provider::image_generation::*;

#[derive(Debug)]
pub(crate) struct GeneratedImageExecution {
    pub response: super::ProviderGenerateImageResponse,
    pub selection: Value,
    pub contract: ImageGenerationContract,
    pub parameters: ResolvedImageGenerationParameters,
}

#[cfg(all(test, holon_lib_test_shard = "c"))]
mod tests;
