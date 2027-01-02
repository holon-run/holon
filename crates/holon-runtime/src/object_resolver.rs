use std::sync::Arc;

use anyhow::{bail, Result};
use serde_json::Value;

use crate::{
    object_query_cache::ObjectQueryCache,
    storage::AppStorage,
    types::{
        BriefContentSource, BriefRecord, MessageEnvelope, ToolExecutionRecord, TranscriptEntry,
        TranscriptEntryKind, TurnRecord,
    },
};

#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedRuntimeObject {
    Message(MessageEnvelope),
    TranscriptEntry(TranscriptEntry),
    Brief(ResolvedBrief),
    Turn(TurnRecord),
    ToolExecution(ResolvedToolExecution),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedBrief {
    pub record: BriefRecord,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedToolExecution {
    pub record: ToolExecutionRecord,
    pub selector: Option<ToolExecutionSelector>,
    pub selected: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecutionSelector {
    Input,
    Output,
    Summary,
}

impl ToolExecutionSelector {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "input" => Ok(Self::Input),
            "output" => Ok(Self::Output),
            "summary" => Ok(Self::Summary),
            _ => bail!("unsupported tool_execution selector: {value}"),
        }
    }
}

pub struct RuntimeObjectResolver<'a> {
    storage: &'a AppStorage,
    cache: Option<Arc<ObjectQueryCache>>,
}

impl<'a> RuntimeObjectResolver<'a> {
    pub fn new(storage: &'a AppStorage) -> Self {
        Self {
            storage,
            cache: None,
        }
    }

    pub fn with_cache(storage: &'a AppStorage, cache: Arc<ObjectQueryCache>) -> Self {
        Self {
            storage,
            cache: Some(cache),
        }
    }

    pub fn resolve_ref(&self, object_ref: &str) -> Result<Option<ResolvedRuntimeObject>> {
        // Check cache first
        if let Some(cache) = &self.cache {
            if let Some(cached) = cache.get(object_ref) {
                // Deletion boundary: cached objects for removed evidence must
                // not resurrect content; verify the main database first.
                if self.cached_ref_still_authoritative(object_ref)? {
                    return Ok(Some(cached));
                }
            }
        }

        let Some((kind, rest)) = object_ref.split_once(':') else {
            bail!("runtime object ref must use kind:id syntax: {object_ref}");
        };
        if rest.trim().is_empty() {
            bail!("runtime object ref is missing id: {object_ref}");
        }

        let result = match kind {
            "message" => Ok(self
                .resolve_message(rest)?
                .map(ResolvedRuntimeObject::Message)),
            "transcript" => Ok(self
                .resolve_transcript_entry(rest)?
                .map(ResolvedRuntimeObject::TranscriptEntry)),
            "brief" => Ok(self.resolve_brief(rest)?.map(ResolvedRuntimeObject::Brief)),
            "turn" => Ok(self.resolve_turn(rest)?.map(ResolvedRuntimeObject::Turn)),
            "tool_execution" => Ok(self
                .resolve_tool_execution_ref(rest)?
                .map(ResolvedRuntimeObject::ToolExecution)),
            _ => bail!("unsupported runtime object ref kind: {kind}"),
        };

        // Populate cache on success
        if let (Some(cache), Ok(Some(ref obj))) = (&self.cache, &result) {
            cache.insert(object_ref.to_string(), obj.clone());
        }

        result
    }

    /// Batch resolve multiple object refs, using cache and batch DB reads where available.
    pub fn resolve_refs(
        &self,
        object_refs: &[String],
    ) -> Result<Vec<(String, Option<ResolvedRuntimeObject>)>> {
        let mut results = Vec::with_capacity(object_refs.len());
        let mut uncached = Vec::new();

        // Check cache first for all refs
        for object_ref in object_refs {
            if let Some(cache) = &self.cache {
                if let Some(cached) = cache.get(object_ref) {
                    if self.cached_ref_still_authoritative(object_ref)? {
                        results.push((object_ref.clone(), Some(cached)));
                    } else {
                        results.push((object_ref.clone(), None));
                    }
                    continue;
                }
            }
            uncached.push(object_ref.clone());
            results.push((object_ref.clone(), None));
        }

        // Resolve uncached refs
        for object_ref in &uncached {
            if let Ok(Some(obj)) = self.resolve_ref_uncached(object_ref) {
                if let Some(cache) = &self.cache {
                    cache.insert(object_ref.clone(), obj.clone());
                }
                // Update results
                for (ref_key, ref_val) in &mut results {
                    if ref_key == object_ref && ref_val.is_none() {
                        *ref_val = Some(obj.clone());
                        break;
                    }
                }
            }
        }

        Ok(results)
    }

    /// Verifies a cache hit still matches authoritative storage. Evidence
    /// removed by turn-content deletion must never be served from the
    /// in-memory cache. `turn:` refs keep resolving: TurnRecords survive
    /// deletion with erased payloads.
    fn cached_ref_still_authoritative(&self, object_ref: &str) -> Result<bool> {
        let Some((kind, rest)) = object_ref.split_once(':') else {
            return Ok(true);
        };
        if rest.trim().is_empty() {
            return Ok(true);
        }
        let table = match kind {
            "message" => "messages",
            "transcript" => "transcript_entries",
            "brief" => "briefs",
            "tool_execution" => "tool_executions",
            _ => return Ok(true),
        };
        let Some(db) = self.storage.runtime_db()? else {
            return Ok(true);
        };
        db.with_read(|connection| {
            let exists: bool = connection.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE evidence_id = ?1)"),
                rusqlite::params![rest],
                |row| row.get(0),
            )?;
            Ok(exists)
        })
    }

    fn resolve_ref_uncached(&self, object_ref: &str) -> Result<Option<ResolvedRuntimeObject>> {
        let Some((kind, rest)) = object_ref.split_once(':') else {
            bail!("runtime object ref must use kind:id syntax: {object_ref}");
        };
        if rest.trim().is_empty() {
            bail!("runtime object ref is missing id: {object_ref}");
        }

        match kind {
            "message" => Ok(self
                .resolve_message(rest)?
                .map(ResolvedRuntimeObject::Message)),
            "transcript" => Ok(self
                .resolve_transcript_entry(rest)?
                .map(ResolvedRuntimeObject::TranscriptEntry)),
            "brief" => Ok(self.resolve_brief(rest)?.map(ResolvedRuntimeObject::Brief)),
            "turn" => Ok(self.resolve_turn(rest)?.map(ResolvedRuntimeObject::Turn)),
            "tool_execution" => Ok(self
                .resolve_tool_execution_ref(rest)?
                .map(ResolvedRuntimeObject::ToolExecution)),
            _ => bail!("unsupported runtime object ref kind: {kind}"),
        }
    }

    pub fn resolve_message(&self, message_id: &str) -> Result<Option<MessageEnvelope>> {
        self.storage.read_message_by_id(message_id)
    }

    pub fn resolve_transcript_entry(&self, entry_id: &str) -> Result<Option<TranscriptEntry>> {
        self.storage.read_transcript_entry_by_id(entry_id)
    }

    pub fn resolve_transcript_text(&self, entry: &TranscriptEntry) -> Result<Option<String>> {
        if entry.kind == TranscriptEntryKind::IncomingMessage {
            if let Some(message_id) = entry.related_message_id.as_deref() {
                if let Some(message) = self.resolve_message(message_id)? {
                    return Ok(message_body_text(&message.body));
                }
            }
        }
        Ok(transcript_text(entry))
    }

    pub fn resolve_brief(&self, brief_id: &str) -> Result<Option<ResolvedBrief>> {
        let Some(record) = self.storage.read_brief_by_id(brief_id)? else {
            return Ok(None);
        };
        let content = self.resolve_brief_content(&record)?;
        Ok(Some(ResolvedBrief { record, content }))
    }

    pub fn resolve_brief_content(&self, brief: &BriefRecord) -> Result<String> {
        match &brief.content_source {
            BriefContentSource::Inline => Ok(brief.text.clone()),
            BriefContentSource::TranscriptEntry { entry_id, .. } => {
                let Some(entry) = self.resolve_transcript_entry(entry_id)? else {
                    return Ok(brief.text.clone());
                };
                let incoming_message = if entry.kind == TranscriptEntryKind::IncomingMessage {
                    entry
                        .related_message_id
                        .as_deref()
                        .map(|id| self.resolve_message(id))
                        .transpose()?
                        .flatten()
                } else {
                    None
                };
                Ok(resolve_brief_content_from_preloaded(
                    brief,
                    Some(&entry),
                    incoming_message.as_ref(),
                ))
            }
        }
    }

    pub fn resolve_turn(&self, turn_id: &str) -> Result<Option<TurnRecord>> {
        self.storage.read_turn_by_id(turn_id)
    }

    pub fn resolve_tool_execution_ref(&self, value: &str) -> Result<Option<ResolvedToolExecution>> {
        let mut parts = value.splitn(2, ':');
        let tool_execution_id = parts.next().unwrap_or_default();
        let selector = parts.next().map(ToolExecutionSelector::parse).transpose()?;
        self.resolve_tool_execution(tool_execution_id, selector)
    }

    pub fn resolve_tool_execution(
        &self,
        tool_execution_id: &str,
        selector: Option<ToolExecutionSelector>,
    ) -> Result<Option<ResolvedToolExecution>> {
        let Some(record) = self.storage.read_tool_execution_by_id(tool_execution_id)? else {
            return Ok(None);
        };
        let selected = selector.map(|selector| match selector {
            ToolExecutionSelector::Input => record.input.clone(),
            ToolExecutionSelector::Output => record.output.clone(),
            ToolExecutionSelector::Summary => Value::String(record.summary.clone()),
        });
        Ok(Some(ResolvedToolExecution {
            record,
            selector,
            selected,
        }))
    }
}

pub use holon_domain::transcript_text;
pub(crate) use holon_domain::transcript_text_projection;

pub(crate) fn resolve_brief_content_from_preloaded(
    brief: &BriefRecord,
    transcript_entry: Option<&TranscriptEntry>,
    incoming_message: Option<&MessageEnvelope>,
) -> String {
    match &brief.content_source {
        BriefContentSource::Inline => brief.text.clone(),
        BriefContentSource::TranscriptEntry { .. } => {
            let Some(entry) = transcript_entry else {
                return brief.text.clone();
            };
            let resolved = if entry.kind == TranscriptEntryKind::IncomingMessage {
                if let Some(message) = incoming_message {
                    message_body_text(&message.body)
                } else {
                    transcript_text(entry)
                }
            } else {
                transcript_text(entry)
            };
            resolved.unwrap_or_else(|| brief.text.clone())
        }
    }
}

fn message_body_text(body: &crate::types::MessageBody) -> Option<String> {
    match body {
        crate::types::MessageBody::Text { text }
        | crate::types::MessageBody::Brief { text, .. } => {
            (!text.trim().is_empty()).then(|| text.clone())
        }
        crate::types::MessageBody::Json { value } => serde_json::to_string(value).ok(),
    }
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
