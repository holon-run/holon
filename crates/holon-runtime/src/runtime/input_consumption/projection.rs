//! Select a recoverable representation before admitting a new source.

use anyhow::Result;
use serde::ser::SerializeMap;
use sha2::{Digest, Sha256};
use std::{borrow::Cow, fmt};

use crate::types::{
    AuthorityClass, IdleInputBatchItem, MessageBody, MessageEnvelope, MessageKind, MessageOrigin,
};

use super::{BATCH_HEADER, INPUT_BATCH_BYTES};
use crate::runtime::RuntimeHandle;
#[cfg(test)]
use crate::{context::estimate_text_tokens, storage::AppStorage};

/// The source body is qualified by the current finite IdleRead cut.
pub(in crate::runtime) fn qualified_item_after(
    read: &super::read::IdleRead<'_, '_>,
    message: &MessageEnvelope,
    token_limit: usize,
    byte_limit: usize,
    preceding: &str,
) -> Result<Option<IdleInputBatchItem>> {
    read.with_message(&message.id, |original| {
        if !same_source(original, message) {
            return Ok(None);
        }
        project_item_after(message, token_limit, byte_limit, preceding)
    })
    .map(Option::flatten)
}

fn same_source(original: &MessageEnvelope, message: &MessageEnvelope) -> bool {
    original.agent_id == message.agent_id
        && original.body == message.body
        && original.origin == message.origin
        && original.authority_class == message.authority_class
        && original.routing_context == message.routing_context
        && original.source_refs == message.source_refs
        && original.work_item_id == message.work_item_id
        && original.task_id == message.task_id
}

const FULL_BODY: &str = "  representation: full\n  body:\n";
const PREVIEW_BODY: &str = "  representation: bounded_preview\n  body preview:\n";

/// The same fragments feed capacity measurement and final materialization.
#[derive(Clone, Copy)]
pub(crate) struct ProjectionText<'a>([&'a str; 4]);

impl fmt::Display for ProjectionText<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for part in self.0 {
            formatter.write_str(part)?;
        }
        Ok(())
    }
}

impl ProjectionText<'_> {
    pub(crate) fn measure_with_token_units(self) -> Result<(usize, u64)> {
        let mut bytes = 0usize;
        let mut units = 0u64;
        for part in self.0 {
            bytes = bytes
                .checked_add(part.len())
                .ok_or_else(material_overflow)?;
            units = units
                .checked_add(holon_domain::token_estimate::text_token_units(part))
                .ok_or_else(material_overflow)?;
        }
        Ok((bytes, units))
    }

    pub(crate) fn measure(self) -> Result<(usize, usize)> {
        let mut bytes = 0usize;
        let mut chars = 0usize;
        for part in self.0 {
            bytes = bytes
                .checked_add(part.len())
                .ok_or_else(material_overflow)?;
            chars = chars
                .checked_add(part.chars().count())
                .ok_or_else(material_overflow)?;
        }
        Ok((bytes, chars))
    }

    fn matches(self, mut text: &str) -> bool {
        for part in self.0 {
            let Some(rest) = text.strip_prefix(part) else {
                return false;
            };
            text = rest;
        }
        text.is_empty()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ProjectionView<'a> {
    pub message_id: &'a str,
    pub source_ref: &'a str,
    pub rendered: ProjectionText<'a>,
}

impl<'a> From<&'a IdleInputBatchItem> for ProjectionView<'a> {
    fn from(item: &'a IdleInputBatchItem) -> Self {
        Self {
            message_id: &item.message_id,
            source_ref: &item.source_ref,
            rendered: ProjectionText([&item.rendered, "", "", ""]),
        }
    }
}

fn material_overflow() -> anyhow::Error {
    anyhow::anyhow!("ResourceExhausted: input projection material overflow")
}

fn owned_text(parts: &[&str]) -> Result<String> {
    let bytes = parts.iter().try_fold(0usize, |bytes, part| {
        bytes.checked_add(part.len()).ok_or_else(material_overflow)
    })?;
    let mut text = String::with_capacity(bytes);
    for part in parts {
        text.push_str(part);
    }
    Ok(text)
}

fn serialized_text(value: &impl serde::Serialize) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}

struct DigestWriter(Sha256);

impl std::io::Write for DigestWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// Preserve the original Value object's sorted JSON keys without cloning its
// string/map fields. Only nested typed objects need canonicalization scratch.
struct ProjectionProvenance<'a> {
    message: &'a MessageEnvelope,
    content_version: &'a str,
    source_ref: &'a str,
    origin: &'a serde_json::Value,
    routing: &'a serde_json::Value,
}

impl serde::Serialize for ProjectionProvenance<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let message = self.message;
        let mut map = serializer.serialize_map(Some(18))?;
        map.serialize_entry("admission_context", &message.admission_context)?;
        map.serialize_entry("agent_id", &message.agent_id)?;
        map.serialize_entry("authority_class", &message.effective_authority_class())?;
        map.serialize_entry("causation_id", &message.causation_id)?;
        map.serialize_entry("content_version", self.content_version)?;
        map.serialize_entry("correlation_id", &message.correlation_id)?;
        map.serialize_entry("created_at", &message.created_at)?;
        map.serialize_entry("delivery_surface", &message.delivery_surface)?;
        map.serialize_entry("full_metadata_source_ref", self.source_ref)?;
        map.serialize_entry("id", &message.id)?;
        map.serialize_entry("kind", &message.kind)?;
        map.serialize_entry("origin", self.origin)?;
        map.serialize_entry("priority", &message.priority)?;
        map.serialize_entry("projection_version", &1u8)?;
        map.serialize_entry("routing_context", self.routing)?;
        map.serialize_entry("source_refs", &message.source_refs)?;
        map.serialize_entry("task_id", &message.task_id)?;
        map.serialize_entry("work_item_id", &message.work_item_id)?;
        map.end()
    }
}

struct PreparedProjection<'a> {
    message_id: &'a str,
    source_ref: String,
    prefix: String,
    suffix: String,
    body: Cow<'a, str>,
    body_chars: usize,
    // None requires the complete body. Some(0) permits only a source reference.
    preview_limit: Option<usize>,
}

fn is_routed_agent_reply(message: &MessageEnvelope) -> bool {
    message.effective_authority_class() == AuthorityClass::RuntimeInstruction
        && matches!(&message.origin, MessageOrigin::System { subsystem } if subsystem == "agent_message")
        && crate::wake_contract::is_agent_message(message)
        && message.routing_context.as_ref().is_some_and(|route| {
            route.message_id == message.id
                && route.recipient_agent_id == message.agent_id
                && route.sender_agent_id.is_some()
                && route.original_sender_agent_id.is_none()
                && route
                    .in_reply_to_message_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty())
        })
}

impl<'a> PreparedProjection<'a> {
    fn new(message: &'a MessageEnvelope) -> Result<Self> {
        let source_ref = owned_text(&["message:", &message.id])?;
        let mut digest = DigestWriter(Sha256::new());
        serde_json::to_writer(&mut digest, &message.body)?;
        let hash = digest.0.finalize();
        let mut content_version = [0u8; 71];
        content_version[..7].copy_from_slice(b"sha256:");
        for (index, byte) in hash.iter().enumerate() {
            content_version[7 + index * 2] = b"0123456789abcdef"[usize::from(*byte >> 4)];
            content_version[8 + index * 2] = b"0123456789abcdef"[usize::from(*byte & 15)];
        }
        let origin = serde_json::to_value(&message.origin)?;
        let routing = serde_json::to_value(&message.routing_context)?;
        let provenance = serialized_text(&ProjectionProvenance {
            message,
            content_version: std::str::from_utf8(&content_version)?,
            source_ref: &source_ref,
            origin: &origin,
            routing: &routing,
        })?;
        let reply = crate::context::render_message_reply_expectation_context(message);
        let prefix = owned_text(&[
            "- reply_context_id: ",
            &message.id,
            "\n  source_ref: ",
            &source_ref,
            "\n  provenance: ",
            &provenance,
            "\n",
            reply.as_deref().unwrap_or(""),
            if reply.is_some() { "\n" } else { "" },
        ])?;
        let suffix = owned_text(&[
            "\n[bounded preview; original not fully read; retrieve with MemoryGet(",
            &source_ref,
            ")]\n",
        ])?;
        let body = match &message.body {
            MessageBody::Text { text } | MessageBody::Brief { text, .. } => {
                Cow::Borrowed(text.as_str())
            }
            MessageBody::Json { value } => Cow::Owned(serialized_text(value)?),
        };
        let body_chars = body.chars().count();
        let preview_limit = if matches!(message.origin, MessageOrigin::Operator { .. })
            || message.kind == MessageKind::OperatorPrompt
        {
            None
        } else if matches!(
            message.effective_authority_class(),
            AuthorityClass::ExternalEvidence | AuthorityClass::IntegrationSignal
        ) || message.kind == MessageKind::TaskResult
        {
            Some(body_chars)
        } else if is_routed_agent_reply(message) {
            // The route and retrieval notice can stand alone; a prefix of an
            // instruction cannot. Apply the same limit on recovery.
            Some(0)
        } else {
            None
        };
        Ok(Self {
            message_id: &message.id,
            source_ref,
            prefix,
            suffix,
            body,
            body_chars,
            preview_limit,
        })
    }

    fn full(&self) -> ProjectionView<'_> {
        self.view(FULL_BODY, &self.body, "\n")
    }

    fn preview(&self, chars: usize) -> ProjectionView<'_> {
        let boundary = self
            .body
            .char_indices()
            .nth(chars)
            .map_or(self.body.len(), |(offset, _)| offset);
        self.view(PREVIEW_BODY, &self.body[..boundary], &self.suffix)
    }

    fn limited(&self, chars: usize) -> ProjectionView<'_> {
        match self.preview_limit {
            Some(limit) if chars < self.body_chars => self.preview(chars.min(limit)),
            _ => self.full(),
        }
    }

    fn view<'b>(&'b self, header: &'b str, body: &'b str, suffix: &'b str) -> ProjectionView<'b> {
        ProjectionView {
            message_id: self.message_id,
            source_ref: &self.source_ref,
            rendered: ProjectionText([&self.prefix, header, body, suffix]),
        }
    }
}

fn materialize(view: ProjectionView<'_>) -> Result<IdleInputBatchItem> {
    Ok(IdleInputBatchItem {
        message_id: owned_text(&[view.message_id])?,
        source_ref: owned_text(&[view.source_ref])?,
        rendered: owned_text(&view.rendered.0)?,
    })
}

fn text_tokens(parts: &[&str]) -> Option<usize> {
    parts
        .iter()
        .try_fold(0u64, |units, part| {
            units.checked_add(holon_domain::token_estimate::text_token_units(part))
        })
        .map(holon_domain::token_estimate::units_to_tokens)
}

#[derive(Clone, Copy)]
pub(crate) struct InputBudget {
    pub tokens: usize,
    pub bytes: usize,
}

#[cfg(test)]
impl From<usize> for InputBudget {
    fn from(bytes: usize) -> Self {
        Self {
            tokens: usize::MAX,
            bytes,
        }
    }
}

impl InputBudget {
    pub(crate) fn fits(&self, section: &str, content: &str) -> bool {
        text_tokens(&["## ", section, "\n", content, "\n\n"])
            .is_some_and(|tokens| tokens <= self.tokens)
    }

    pub(crate) fn fits_idle(&self, current: &str, pending: Option<&str>) -> bool {
        let pending_tokens = pending.map_or(Some(0), |text| {
            text_tokens(&["## pending_task_results\n", text, "\n\n"])
        });
        let Some(pending_tokens) = pending_tokens else {
            return false;
        };
        self.fits_idle_tokens(current, pending_tokens)
    }

    pub(crate) fn fits_idle_tokens(&self, current: &str, pending_tokens: usize) -> bool {
        text_tokens(&["## current_input\n", current, "\n\n"])
            .and_then(|tokens| tokens.checked_add(pending_tokens))
            .is_some_and(|tokens| tokens <= self.tokens)
    }
}

#[cfg(test)]
pub(crate) fn admitted_item(
    storage: &AppStorage,
    agent_id: &str,
    message_id: &str,
) -> Result<Option<IdleInputBatchItem>> {
    let Some(db) = storage.runtime_db()? else {
        return Ok(None);
    };
    Ok(db
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)?
        .and_then(|state| {
            state
                .open_attempt()
                .filter(|attempt| attempt.source_message_id.as_deref() == Some(message_id))
                .and_then(|attempt| attempt.input_projection.clone())
        }))
}

impl RuntimeHandle {
    pub(in crate::runtime) async fn prepare_input_projection(
        &self,
        message: &MessageEnvelope,
        state: &crate::types::AgentState,
        continuation: Option<&crate::types::ContinuationResolution>,
        expected: Option<&std::sync::Arc<super::super::resident_state::AgentSnapshot>>,
    ) -> Result<Option<IdleInputBatchItem>> {
        let mut config = self.current_context_config().await;
        config.prompt_budget_estimated_tokens = config
            .prompt_budget_estimated_tokens
            .checked_sub(crate::prompt::time::RUNTIME_TIME_RESERVED_TOKENS)
            .ok_or_else(|| anyhow::anyhow!("context budget cannot reserve runtime time"))?;
        // The scheduler may supply a pre-Claim binding. It selects the budget
        // owner only; loaded acquisition always captures the real publication.
        let work_item_id = state
            .current_execution_binding
            .as_ref()
            .map_or(state.current_work_item_id.as_deref(), |binding| {
                binding.work_item_id.as_deref()
            });
        let tokens = self
            .prepare_input_admission_tokens(
                message,
                continuation,
                crate::context::ContextAdmissionPlan {
                    work_item_id,
                    token_budget: config.prompt_budget_estimated_tokens,
                },
                expected,
            )
            .await?;
        let Some(tokens) = tokens else {
            return Ok(None);
        };
        project_item_after(
            message,
            tokens,
            INPUT_BATCH_BYTES.saturating_sub(BATCH_HEADER.len()),
            &format!("## current_input\n{BATCH_HEADER}\n\n"),
        )
    }
}

#[cfg(test)]
pub(in crate::runtime) fn persisted_item(
    storage: &AppStorage,
    message: &MessageEnvelope,
    token_limit: usize,
    byte_limit: usize,
) -> Result<Option<IdleInputBatchItem>> {
    let Some(original) = storage.read_message_by_id(&message.id)? else {
        return Ok(None);
    };
    if !input_projection_source_matches(&original, message) {
        return Ok(None);
    }
    project_item_after(message, token_limit, byte_limit, "")
}

pub(in crate::runtime) fn input_projection_source_matches(
    original: &MessageEnvelope,
    message: &MessageEnvelope,
) -> bool {
    original.id == message.id
        && original.agent_id == message.agent_id
        && original.body == message.body
        && original.origin == message.origin
        && original.authority_class == message.authority_class
        && original.routing_context == message.routing_context
        && original.source_refs == message.source_refs
        && original.work_item_id == message.work_item_id
        && original.task_id == message.task_id
}

#[cfg(test)]
pub(crate) fn project_item(
    message: &MessageEnvelope,
    token_limit: usize,
    byte_limit: usize,
) -> Result<Option<IdleInputBatchItem>> {
    project_item_after(message, token_limit, byte_limit, "")
}

fn project_item_after(
    message: &MessageEnvelope,
    token_limit: usize,
    byte_limit: usize,
    preceding: &str,
) -> Result<Option<IdleInputBatchItem>> {
    project_item_limited(message, token_limit, byte_limit, preceding, None)
}

fn project_item_limited(
    message: &MessageEnvelope,
    token_limit: usize,
    byte_limit: usize,
    preceding: &str,
    preview_chars: Option<usize>,
) -> Result<Option<IdleInputBatchItem>> {
    let source = PreparedProjection::new(message)?;
    let preceding_units = holon_domain::token_estimate::text_token_units(preceding);
    let fits = |view: ProjectionView<'_>| -> Result<bool> {
        let (bytes, units) = view.rendered.measure_with_token_units()?;
        let total_units = preceding_units
            .checked_add(units)
            .ok_or_else(material_overflow)?;
        let total_tokens = holon_domain::token_estimate::units_to_tokens(total_units);
        Ok(bytes <= byte_limit && total_tokens <= token_limit)
    };
    let selected = if fits(source.full())?
        && (preview_chars.is_none_or(|limit| limit >= source.body_chars)
            || source.preview_limit.is_none())
    {
        source.full()
    } else {
        // Instructions must not become partial executable requests.
        let Some(limit) = source.preview_limit else {
            return Ok(None);
        };
        if !fits(source.preview(0))? {
            return Ok(None);
        }
        let (mut low, mut high) = (0, preview_chars.unwrap_or(usize::MAX).min(limit));
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if fits(source.preview(mid))? {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        source.preview(low)
    };
    Ok(Some(materialize(selected)?))
}

/// Validate the selected content and provenance against the immutable original.
pub(crate) fn validate_projection(
    message: &MessageEnvelope,
    item: &IdleInputBatchItem,
) -> Result<()> {
    let source = PreparedProjection::new(message)?;
    if item.message_id == message.id
        && item.source_ref == source.source_ref
        && source.full().rendered.matches(&item.rendered)
    {
        return Ok(());
    }
    let preview = item
        .rendered
        .strip_prefix(&source.prefix)
        .and_then(|text| text.strip_prefix(PREVIEW_BODY))
        .and_then(|text| text.strip_suffix(&source.suffix));
    if item.message_id != message.id
        || item.source_ref != source.source_ref
        || !preview
            .zip(source.preview_limit)
            .is_some_and(|(text, limit)| {
                source.body.starts_with(text) && text.chars().count() <= limit
            })
    {
        anyhow::bail!(
            "source projection does not match original message {}",
            message.id
        );
    }
    Ok(())
}

/// Fit linked sources together without losing instruction bodies or metadata.
#[cfg(test)]
pub(in crate::runtime) fn persisted_group(
    storage: &AppStorage,
    messages: &[MessageEnvelope],
    fits: impl FnMut(&[ProjectionView<'_>]) -> Result<bool>,
) -> Result<Option<Vec<IdleInputBatchItem>>> {
    let mut sources = Vec::with_capacity(messages.len());
    for message in messages {
        let Some(original) = storage.read_message_by_id(&message.id)? else {
            return Ok(None);
        };
        if !same_source(&original, message) {
            return Ok(None);
        }
        sources.push(PreparedProjection::new(message)?);
    }
    fit_group(&sources, fits)
}

pub(in crate::runtime) fn qualified_group(
    read: &super::read::IdleRead<'_, '_>,
    messages: &[super::read::QualifiedMessageRead],
    fits: impl FnMut(&[ProjectionView<'_>]) -> Result<bool>,
) -> Result<Option<Vec<IdleInputBatchItem>>> {
    let mut sources = Vec::with_capacity(messages.len());
    for message in messages {
        if read.with_message(&message.id, |original| Ok(same_source(original, message)))?
            != Some(true)
        {
            return Ok(None);
        }
        sources.push(PreparedProjection::new(message)?);
    }
    fit_group(&sources, fits)
}

fn fit_group(
    sources: &[PreparedProjection<'_>],
    mut fits: impl FnMut(&[ProjectionView<'_>]) -> Result<bool>,
) -> Result<Option<Vec<IdleInputBatchItem>>> {
    let mut items = Vec::with_capacity(sources.len());
    items.extend(sources.iter().map(PreparedProjection::full));
    if !fits(&items)? {
        for (item, source) in items.iter_mut().zip(sources) {
            *item = source.limited(0);
        }
        if !fits(&items)? {
            return Ok(None);
        }
        for (index, source) in sources.iter().enumerate() {
            items[index] = source.full();
            if fits(&items)? {
                continue;
            }
            let (mut low, mut high) = (0, source.preview_limit.unwrap_or(0));
            while low < high {
                let mid = low + (high - low).div_ceil(2);
                items[index] = source.limited(mid);
                if fits(&items)? {
                    low = mid;
                } else {
                    high = mid - 1;
                }
            }
            items[index] = source.limited(low);
        }
    }
    let mut selected = Vec::with_capacity(items.len());
    for item in items {
        selected.push(materialize(item)?);
    }
    Ok(Some(selected))
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
