//! Runtime builder for provider turn requests.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use holon_context::provider_request::{self, AttachmentBytes, MarkdownImageSource};

use crate::{
    prompt::EffectivePrompt,
    provider::{
        AgentProvider, ProviderImageData, ProviderNativeWebSearchRequest, ProviderPromptFrame,
        ProviderSessionId, ProviderTurnRequest,
    },
    system::ExecutionSnapshot,
    tool::ToolSpec,
};

pub(super) use holon_context::provider_request::build_continuation_request;

pub(super) fn build_provider_prompt_frame(prompt: &EffectivePrompt) -> ProviderPromptFrame {
    provider_request::build_provider_prompt_frame(&prompt.rendered)
}

struct RuntimeMarkdownImages<'a> {
    execution: &'a ExecutionSnapshot,
}

impl MarkdownImageSource for RuntimeMarkdownImages<'_> {
    fn resolve(&self, _alt: &str, src: &str) -> anyhow::Result<Option<(PathBuf, PathBuf)>> {
        Ok(
            provider_request::resolve_markdown_image_src(src, self.execution).map(|path| {
                let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                (path, canonical)
            }),
        )
    }

    fn byte_len(&self, path: &Path) -> Option<u64> {
        std::fs::metadata(path).ok().map(|metadata| metadata.len())
    }

    fn read(&self, path: &Path) -> anyhow::Result<AttachmentBytes> {
        let image = crate::tool::tools::view_image::read_visual_reference(path)?;
        Ok(AttachmentBytes {
            bytes: image.bytes,
            sha256: image.visual_reference.sha256,
            media_type: image.visual_reference.mime,
        })
    }

    fn encode(&self, bytes: Vec<u8>) -> anyhow::Result<ProviderImageData> {
        Ok(base64::engine::general_purpose::STANDARD
            .encode(bytes)
            .into())
    }
}

pub(crate) fn build_initial_provider_turn_request(
    provider: &dyn AgentProvider,
    effective_prompt: &EffectivePrompt,
    available_tools: Vec<ToolSpec>,
    native_web_search: Option<ProviderNativeWebSearchRequest>,
    provider_session_id: Option<ProviderSessionId>,
) -> anyhow::Result<ProviderTurnRequest> {
    let source = RuntimeMarkdownImages {
        execution: &effective_prompt.execution,
    };
    let images = provider
        .resolved_image_input_support()
        .unwrap_or(true)
        .then_some(&source as &dyn MarkdownImageSource);
    let mut request = provider_request::build_provider_turn_request(
        &effective_prompt.rendered,
        available_tools,
        native_web_search,
        images,
    )?;
    request.provider_session_id = provider_session_id;
    Ok(request)
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod tests;
