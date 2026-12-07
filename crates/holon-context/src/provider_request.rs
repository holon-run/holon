//! Provider request construction from captured prompt data and authorized image reads.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use holon_domain::{execution_types::ExecutionSnapshot, ToolSpec};
use holon_provider::provider::{
    provider_transport_error_with_code, ContinuationScopeId, ConversationMessage,
    PromptContentBlock, ProviderFailureClassification, ProviderFailureKind, ProviderImageData,
    ProviderNativeWebSearchRequest, ProviderPromptCache, ProviderPromptFrame, ProviderSessionId,
    ProviderTurnRequest, RetryDisposition,
};
use tracing::debug;

use crate::{
    effective_prompt::RenderedPrompt, render_section_blocks, shared_prefix_len, PromptSection,
    PromptStability,
};

pub struct AttachmentBytes {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub media_type: String,
}

/// Scoped access supplied by the caller. Resolving a reference precedes the
/// scan limit check. Reading and encoding happen only after their budget gates.
pub trait MarkdownImageSource {
    fn resolve(&self, alt: &str, src: &str) -> anyhow::Result<Option<(PathBuf, PathBuf)>>;
    fn byte_len(&self, path: &Path) -> Option<u64>;
    fn read(&self, path: &Path) -> anyhow::Result<AttachmentBytes>;
    fn encode(&self, bytes: Vec<u8>) -> anyhow::Result<ProviderImageData>;
}

// Runtime attachment limits, not vendor-specific limits. Base64 expansion of
// 20 MiB leaves room for prompt/tool JSON under common 32 MiB request limits.
pub const MAX_INLINE_IMAGES: usize = 8;
const MAX_INLINE_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
// Content deduplication must not permit unbounded reads of different files.
const MAX_MARKDOWN_IMAGE_READS: usize = 16;

pub fn build_provider_prompt_frame(effective_prompt: &RenderedPrompt) -> ProviderPromptFrame {
    let (system_blocks, context_blocks) = build_prompt_content_blocks(
        &effective_prompt.system_sections,
        &effective_prompt.context_sections,
    );
    ProviderPromptFrame::structured(
        effective_prompt.rendered_system_prompt.clone(),
        system_blocks,
        context_blocks,
        Some(prompt_cache_from_effective_prompt(effective_prompt)),
    )
}

/// Build the first request with images admitted by the captured execution scope.
pub fn build_provider_turn_request(
    prompt: &RenderedPrompt,
    available_tools: Vec<ToolSpec>,
    native_web_search: Option<ProviderNativeWebSearchRequest>,
    images: Option<&dyn MarkdownImageSource>,
) -> anyhow::Result<ProviderTurnRequest> {
    let frame = build_provider_prompt_frame(prompt);
    let mut conversation = vec![ConversationMessage::UserBlocks(
        frame.context_blocks.clone(),
    )];
    if let Some(images) = images {
        conversation.extend(markdown_image_messages_from_sections(
            &prompt.context_sections,
            images,
            MAX_INLINE_IMAGES,
            MAX_INLINE_IMAGE_BYTES,
        )?);
    }
    Ok(build_continuation_request(
        ContinuationScopeId::new(prompt.cache_identity.agent_id.clone()),
        None,
        frame,
        conversation,
        available_tools,
        native_web_search,
    ))
}

/// Builds a provider turn request from accumulated conversation state.
///
/// This is used for subsequent turns in a multi-turn conversation where
/// we need to pass the full conversation history to the provider.
pub fn build_continuation_request(
    continuation_scope_id: Option<ContinuationScopeId>,
    provider_session_id: Option<ProviderSessionId>,
    prompt_frame: ProviderPromptFrame,
    conversation: Vec<ConversationMessage>,
    available_tools: Vec<ToolSpec>,
    native_web_search: Option<ProviderNativeWebSearchRequest>,
) -> ProviderTurnRequest {
    ProviderTurnRequest {
        dispatch_guard: None,
        material: Default::default(),
        continuation_scope_id,
        provider_session_id,
        prompt_frame,
        conversation,
        tools: available_tools,
        native_web_search,
        response_format: None,
    }
}

fn prompt_cache_from_effective_prompt(effective_prompt: &RenderedPrompt) -> ProviderPromptCache {
    ProviderPromptCache {
        agent_id: effective_prompt.cache_identity.agent_id.clone(),
        prompt_cache_key: effective_prompt.cache_identity.prompt_cache_key.clone(),
        context_fingerprint: effective_prompt.cache_identity.context_fingerprint.clone(),
        compression_epoch: effective_prompt.cache_identity.compression_epoch,
    }
}

fn build_prompt_content_blocks(
    system_sections: &[PromptSection],
    context_sections: &[PromptSection],
) -> (Vec<PromptContentBlock>, Vec<PromptContentBlock>) {
    let mut system_blocks = section_slice_to_prompt_blocks(system_sections);
    let mut context_blocks = section_slice_to_prompt_blocks(context_sections);

    // Layout and cache scope are independent. A late Stable footer is not
    // evidence of a cross-task shared prefix.
    if let Some(block) = shared_prefix_len(system_sections)
        .checked_sub(1)
        .and_then(|index| system_blocks.get_mut(index))
        .filter(|block| block.stability != PromptStability::TurnScoped)
    {
        block.cache_breakpoint = true;
    }
    // Spend at most one further system/context marker; the transport reserves
    // the remaining two for frozen turn context and rolling history.
    if let Some(block) = system_blocks
        .iter_mut()
        .chain(context_blocks.iter_mut())
        .rev()
        .find(|block| block.stability != PromptStability::TurnScoped)
    {
        block.cache_breakpoint = true;
    }

    (system_blocks, context_blocks)
}

fn markdown_image_messages_from_sections(
    sections: &[PromptSection],
    source: &dyn MarkdownImageSource,
    max_images: usize,
    max_bytes: u64,
) -> anyhow::Result<Vec<ConversationMessage>> {
    let mut messages = Vec::new();
    let mut paths = HashSet::new();
    let mut hashes = HashSet::new();
    let mut inline_bytes = 0u64;
    let mut duplicates = 0usize;
    let mut omitted_history = 0usize;
    // Required images that exceed the budget degrade to path references
    // instead of failing the whole turn; their src strings are surfaced to
    // the model so it knows which references carry no inline pixels.
    let mut degraded_required: Vec<String> = Vec::new();
    // Current input reserves capacity first. A history reference to the same
    // image must not make a current attachment optional.
    for optional_history in [false, true] {
        for section in sections.iter().filter(|section| {
            matches!(
                section.id.as_str(),
                "recent_turns" | "relevant_episode_memory" | "current_work_item_process_trace"
            ) == optional_history
        }) {
            for image in markdown_image_refs(&section.content) {
                let Some((path, canonical)) = source.resolve(image.alt, image.src)? else {
                    continue;
                };
                if paths.contains(&canonical) {
                    duplicates += 1;
                    continue;
                }
                if paths.len() >= MAX_MARKDOWN_IMAGE_READS {
                    if optional_history {
                        omitted_history += 1;
                        continue;
                    }
                    return Err(image_budget_error(
                        "image_scan_budget_exceeded",
                        format!(
                            "required markdown images exceed runtime read budget: \
                             max_paths={MAX_MARKDOWN_IMAGE_READS}; reduce current image references"
                        ),
                        [("max_paths", MAX_MARKDOWN_IMAGE_READS.to_string())],
                    ));
                }
                paths.insert(canonical);
                // Do not read further optional payloads after exhaustion.
                // read_visual_reference also bounds files changed after stat.
                if optional_history
                    && (hashes.len() >= max_images
                        || source
                            .byte_len(&path)
                            .is_some_and(|len| len > max_bytes.saturating_sub(inline_bytes)))
                {
                    omitted_history += 1;
                    continue;
                }
                let read_image = match source.read(&path) {
                    Ok(read_image) => read_image,
                    Err(error) if optional_history => {
                        debug!(path = %path.display(), %error, "omitting unavailable historical image");
                        omitted_history += 1;
                        continue;
                    }
                    Err(error) => {
                        return Err(image_input_error(
                            "image_input_invalid",
                            format!("required markdown image cannot be attached: {error}"),
                        ));
                    }
                };
                if hashes.contains(&read_image.sha256) {
                    duplicates += 1;
                    continue;
                }
                let next_bytes = inline_bytes.saturating_add(read_image.bytes.len() as u64);
                if hashes.len() >= max_images || next_bytes > max_bytes {
                    if optional_history {
                        omitted_history += 1;
                    } else {
                        degraded_required.push(image.src.to_string());
                    }
                    continue;
                }
                inline_bytes = next_bytes;
                hashes.insert(read_image.sha256);
                let data_base64 = source.encode(read_image.bytes)?;
                messages.push(ConversationMessage::UserImage {
                    prompt: if image.alt.trim().is_empty() {
                        format!("Image from {}", image.src)
                    } else {
                        image.alt.trim().to_string()
                    },
                    media_type: read_image.media_type,
                    data_base64,
                    optional_history,
                });
            }
        }
    }
    debug!(
        image_count = hashes.len(),
        decoded_bytes = inline_bytes,
        duplicates,
        omitted_history,
        degraded_required = degraded_required.len(),
        scanned_paths = paths.len(),
        max_scanned_paths = MAX_MARKDOWN_IMAGE_READS,
        max_images,
        max_bytes,
        "assembled bounded markdown image attachments"
    );
    if omitted_history > 0 {
        messages.push(ConversationMessage::UserText(format!(
            "[Holon image attachment budget: omitted {omitted_history} optional historical \
             image attachment(s) that exceeded the budget or could not be read. \
             Original references and any existing text/observations remain; omitted \
             pixels are not available in this request. Attached {} unique image(s), \
             {inline_bytes} decoded bytes; limits {max_images} images / {max_bytes} bytes.]",
            hashes.len(),
        )));
    }
    if !degraded_required.is_empty() {
        messages.push(ConversationMessage::UserText(format!(
            "[Holon image attachment budget: {} required markdown image(s) exceeded the \
             runtime attachment budget and were not inlined: {}. Original path references \
             remain in the message text; use ViewImage to read them on demand. Attached {} \
             unique image(s), {inline_bytes} decoded bytes; limits {max_images} images / \
             {max_bytes} bytes.]",
            degraded_required.len(),
            degraded_required.join(", "),
            hashes.len(),
        )));
    }
    Ok(messages)
}

fn image_input_error(code: &str, message: String) -> anyhow::Error {
    provider_transport_error_with_code(
        ProviderFailureClassification {
            kind: ProviderFailureKind::ContractError,
            disposition: RetryDisposition::FailFast,
        },
        Some(code),
        None,
        None,
        message,
    )
}

/// Builds a locally-typed contract error and attaches bounded evidence that
/// operator-facing presentation may surface (see `runtime_error`). The values
/// are runtime budget numbers, never provider payload text.
fn image_budget_error(
    code: &str,
    message: String,
    details: impl IntoIterator<Item = (&'static str, String)>,
) -> anyhow::Error {
    holon_provider::provider::retry::set_provider_transport_details(
        image_input_error(code, message),
        details
            .into_iter()
            .map(|(key, value)| (key.to_string(), value)),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MarkdownImageRef<'a> {
    alt: &'a str,
    src: &'a str,
}

fn markdown_image_refs(text: &str) -> impl Iterator<Item = MarkdownImageRef<'_>> {
    let mut offset = 0usize;
    std::iter::from_fn(move || {
        while offset + 4 <= text.len() {
            let Some(start) = text[offset..].find("![") else {
                break;
            };
            let alt_start = offset + start + 2;
            let Some(alt_end_rel) = text[alt_start..].find(']') else {
                break;
            };
            let alt_end = alt_start + alt_end_rel;
            let src_open = alt_end + 1;
            if text[src_open..].starts_with('(') {
                let src_start = src_open + 1;
                if let Some(src_end_rel) = text[src_start..].find(')') {
                    let src_end = src_start + src_end_rel;
                    let src = text[src_start..src_end]
                        .split_whitespace()
                        .next()
                        .unwrap_or_default();
                    if !src.is_empty() {
                        let image = MarkdownImageRef {
                            alt: &text[alt_start..alt_end],
                            src,
                        };
                        offset = src_end + 1;
                        return Some(image);
                    }
                    offset = src_end + 1;
                    continue;
                }
            }
            offset = alt_end + 1;
        }
        None
    })
}

pub fn resolve_markdown_image_src(src: &str, execution: &ExecutionSnapshot) -> Option<PathBuf> {
    if src.starts_with("workspace://") {
        let reference = holon_system::parse_workspace_uri(src).ok()?;
        let root = if let Some(root_id) = reference.execution_root_id.as_deref() {
            let root_ref = execution.execution_roots.iter().find(|root| {
                root.execution_root_id == root_id && root.workspace_id == reference.workspace_id
            })?;
            root_ref.filesystem_path.as_path()
        } else {
            workspace_root_for_id(&reference.workspace_id, execution)?
        };
        return holon_system::resolve_path_within_root(root, &reference.path).ok();
    }
    if src.contains("://") {
        return None;
    }
    let path = PathBuf::from(holon_system::decode_percent_encoded_path(src).ok()?);
    if path.is_absolute() {
        path_is_allowed(&path, execution).then_some(path)
    } else {
        resolve_relative_path(&execution.cwd, src)
    }
}

fn workspace_root_for_id<'a>(
    workspace_id: &str,
    execution: &'a ExecutionSnapshot,
) -> Option<&'a Path> {
    if execution.workspace_id.as_deref() == Some(workspace_id) {
        return Some(&execution.workspace_anchor);
    }
    execution
        .attached_workspaces
        .iter()
        .find(|(id, _)| id == workspace_id)
        .map(|(_, path)| path.as_path())
}

fn resolve_relative_path(root: &Path, relative: &str) -> Option<PathBuf> {
    let decoded = holon_system::decode_percent_encoded_path(relative).ok()?;
    let relative = Path::new(&decoded);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return None;
    }
    holon_system::resolve_path_within_root(root, &decoded).ok()
}

fn path_is_allowed(path: &Path, execution: &ExecutionSnapshot) -> bool {
    holon_system::path_is_within_root(path, &execution.workspace_anchor)
        || execution
            .attached_workspaces
            .iter()
            .any(|(_, root)| holon_system::path_is_within_root(path, root))
        || execution
            .execution_roots
            .iter()
            .any(|root| holon_system::path_is_within_root(path, &root.filesystem_path))
}

fn section_slice_to_prompt_blocks(sections: &[PromptSection]) -> Vec<PromptContentBlock> {
    render_section_blocks(sections)
        .into_iter()
        .zip(sections)
        .map(|(text, section)| PromptContentBlock {
            text,
            stability: section.stability,
            cache_breakpoint: false,
        })
        .collect()
}

#[cfg(test)]
mod tests;
