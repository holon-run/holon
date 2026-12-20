//! Formatting and exact capacity trials for admitted terminal Task results.

use holon_domain::task_result_settlement::TaskResultSettlementRecord;
use std::{
    collections::BTreeSet,
    fmt::{self, Write as _},
};

use holon_domain::{
    agent_message_reply_reference, execution_protocol::TaskRejoinSource, IdleInputBatchItem,
    MessageEnvelope,
};

use super::{body_preview, message_header, message_routing_context, sanitize_inline};

/// Prompt fields borrowed from an authorized terminal result.
#[derive(Clone, Copy)]
pub struct TaskResultHeader<'a> {
    pub result_identity: &'a str,
    pub task_id: &'a str,
    pub task_status: &'a str,
    pub work_item_id: Option<&'a str>,
    pub source: &'a TaskRejoinSource,
    pub rejoin_generation: u64,
}

/// The observed message ID and its rendered text. Capacity trials can stream
/// borrowed fragments into the formatter without owning a combined String.
#[derive(Clone, Copy)]
pub struct TaskResultProjection<'a> {
    pub message_id: &'a str,
    pub rendered: &'a dyn fmt::Display,
}

impl<'a> From<&'a IdleInputBatchItem> for TaskResultProjection<'a> {
    fn from(item: &'a IdleInputBatchItem) -> Self {
        Self {
            message_id: &item.message_id,
            rendered: &item.rendered,
        }
    }
}

pub const PENDING_TASK_RESULT_PREVIEW_LINES: usize = 11;

/// Immutable bounded text, shared by the prompt and idle capacity trials.
pub struct PendingTaskResultPreview {
    lines: Vec<String>,
    result_identity: String,
    task_id: String,
    work_item_id: Option<String>,
    source_id: Option<String>,
    source_lines: std::ops::Range<usize>,
    reply_id: Option<String>,
    reply_ref_line: Option<usize>,
    reply_lines: std::ops::Range<usize>,
}

/// Structured canonical evidence emitted directly while rendering
/// `pending_task_results` (never parsed back from Markdown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTaskResultEvidence {
    pub start_byte: usize,
    pub result_identity: String,
    pub task_id: String,
    pub work_item_id: Option<String>,
    pub work_item_ref_start_byte: Option<usize>,
    pub rendered_source_message_id: Option<String>,
    pub source_start_byte: Option<usize>,
    pub rendered_reply_message_id: Option<String>,
    pub reply_start_byte: Option<usize>,
    pub rendered_reply_ref_message_id: Option<String>,
    pub reply_ref_start_byte: Option<usize>,
}

struct CountingWriter<'a, W> {
    inner: &'a mut W,
    bytes: usize,
}

impl<W: fmt::Write> fmt::Write for CountingWriter<'_, W> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.inner.write_str(s)?;
        self.bytes += s.len();
        Ok(())
    }
}

#[derive(Default)]
struct EntryByteOffsets {
    start_byte: usize,
    work_item_ref_start_byte: Option<usize>,
    source_start_byte: Option<usize>,
    reply_start_byte: Option<usize>,
    reply_ref_start_byte: Option<usize>,
}

/// Rendered `pending_task_results` text paired with its structured canonical
/// evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPendingTaskResults {
    pub content: String,
    pub evidence: Vec<PendingTaskResultEvidence>,
}

struct PendingTaskResultInline<'a>(&'a str);

impl std::fmt::Display for PendingTaskResultInline<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut words = self.0.split_whitespace();
        if let Some(first) = words.next() {
            formatter.write_str(first)?;
            for word in words {
                formatter.write_str(" ")?;
                formatter.write_str(word)?;
            }
        }
        Ok(())
    }
}

fn write_pending_task_result_header(
    record: TaskResultHeader<'_>,
    mut line: impl FnMut(std::fmt::Arguments<'_>) -> std::fmt::Result,
) -> std::fmt::Result {
    line(format_args!(
        "- result_identity: {}",
        PendingTaskResultInline(record.result_identity)
    ))?;
    line(format_args!(
        "  task_id: {}",
        PendingTaskResultInline(record.task_id)
    ))?;
    line(format_args!(
        "  task_status: {}",
        PendingTaskResultInline(record.task_status)
    ))?;
    if let Some(id) = record.work_item_id {
        line(format_args!("  owner: work_item:{id}"))
    } else {
        line(format_args!("  owner: agent_lifecycle"))
    }
}

fn write_pending_task_result_projection_header(
    record: TaskResultHeader<'_>,
    mut line: impl FnMut(std::fmt::Arguments<'_>) -> std::fmt::Result,
) -> std::fmt::Result {
    let (source_key, source_id) = match record.source {
        TaskRejoinSource::ParentTurn { parent_turn_id } => ("parent_turn_id", parent_turn_id),
        TaskRejoinSource::CommandCreation {
            command_creation_id,
        } => ("command_creation_id", command_creation_id),
    };
    line(format_args!(
        "  {source_key}: {}",
        PendingTaskResultInline(source_id)
    ))?;
    line(format_args!(
        "  rejoin_generation: {}",
        record.rejoin_generation
    ))
}

#[derive(Clone, Copy)]
enum PendingTaskResultPreviewEntry<'a> {
    Retained(&'a PendingTaskResultPreview),
    Projected {
        record: TaskResultHeader<'a>,
        source: TaskResultProjection<'a>,
        reply: Option<TaskResultProjection<'a>>,
    },
}

impl<'a> PendingTaskResultPreviewEntry<'a> {
    fn result_identity(self) -> &'a str {
        match self {
            Self::Retained(preview) => &preview.result_identity,
            Self::Projected { record, .. } => record.result_identity,
        }
    }

    fn task_id(self) -> &'a str {
        match self {
            Self::Retained(preview) => &preview.task_id,
            Self::Projected { record, .. } => record.task_id,
        }
    }

    fn work_item_id(self) -> Option<&'a str> {
        match self {
            Self::Retained(preview) => preview.work_item_id.as_deref(),
            Self::Projected { record, .. } => record.work_item_id,
        }
    }

    fn source_id(self) -> Option<&'a str> {
        match self {
            Self::Retained(preview) => preview.source_id.as_deref(),
            Self::Projected { source, .. } => Some(source.message_id),
        }
    }

    fn reply_id(self) -> Option<&'a str> {
        match self {
            Self::Retained(preview) => preview.reply_id.as_deref(),
            Self::Projected { reply, .. } => reply.map(|reply| reply.message_id),
        }
    }

    fn write<W: std::fmt::Write>(
        self,
        writer: &mut CountingWriter<'_, W>,
        show_source: bool,
        show_reply: bool,
    ) -> Result<EntryByteOffsets, std::fmt::Error> {
        let mut offsets = EntryByteOffsets {
            start_byte: writer.bytes + 1,
            ..EntryByteOffsets::default()
        };
        match self {
            Self::Retained(preview) => {
                for (index, line) in preview.lines.iter().enumerate() {
                    if (show_reply || !preview.reply_lines.contains(&index))
                        && (show_source || !preview.source_lines.contains(&index))
                    {
                        let line_start = writer.bytes + 1;
                        if index == 3 && preview.work_item_id.is_some() {
                            offsets.work_item_ref_start_byte = Some(line_start);
                        }
                        if preview.reply_ref_line == Some(index) {
                            offsets.reply_ref_start_byte = Some(line_start);
                        }
                        if show_source
                            && offsets.source_start_byte.is_none()
                            && preview.source_lines.contains(&index)
                        {
                            offsets.source_start_byte = Some(line_start);
                        }
                        if show_reply
                            && offsets.reply_start_byte.is_none()
                            && preview.reply_lines.contains(&index)
                        {
                            offsets.reply_start_byte = Some(line_start);
                        }
                        write!(writer, "\n{line}")?;
                    }
                }
            }
            Self::Projected {
                record,
                source,
                reply,
            } => {
                let mut line_index = 0usize;
                let mut line = |args: std::fmt::Arguments<'_>| {
                    let line_start = writer.bytes + 1;
                    if line_index == 3 && record.work_item_id.is_some() {
                        offsets.work_item_ref_start_byte = Some(line_start);
                    }
                    line_index += 1;
                    write!(writer, "\n{args}")
                };
                write_pending_task_result_header(record, &mut line)?;
                write_pending_task_result_projection_header(record, &mut line)?;
                if show_source {
                    offsets.source_start_byte = Some(writer.bytes + 1);
                    write!(writer, "\n{}", source.rendered)?;
                }
                if let Some(reply) = reply.filter(|_| show_reply) {
                    offsets.reply_start_byte = Some(writer.bytes + 1);
                    write!(writer, "\n{}", reply.rendered)?;
                }
            }
        }
        Ok(offsets)
    }
}

pub fn pending_task_result_preview(
    record: TaskResultHeader<'_>,
    message: Option<&MessageEnvelope>,
    reply: Option<&MessageEnvelope>,
    source_projection: Option<&IdleInputBatchItem>,
    reply_projection: Option<&IdleInputBatchItem>,
) -> PendingTaskResultPreview {
    // All optional fields fit this fixed shape; no growth copies prior lines.
    let mut lines = Vec::with_capacity(PENDING_TASK_RESULT_PREVIEW_LINES);
    write_pending_task_result_header(record, |line| {
        lines.push(line.to_string());
        Ok(())
    })
    .expect("String formatting cannot fail");
    if let Some(projection) = source_projection {
        write_pending_task_result_projection_header(record, |line| {
            lines.push(line.to_string());
            Ok(())
        })
        .expect("String formatting cannot fail");
        let source_start = lines.len();
        lines.push(projection.rendered.clone());
        let source_lines = source_start..lines.len();
        let reply_start = lines.len();
        if let Some(reply) = reply_projection {
            lines.push(reply.rendered.clone());
        }
        let reply_lines = reply_start..lines.len();
        return PendingTaskResultPreview {
            lines,
            result_identity: record.result_identity.to_owned(),
            task_id: record.task_id.to_owned(),
            work_item_id: record.work_item_id.map(str::to_owned),
            source_id: Some(projection.message_id.clone()),
            source_lines,
            reply_id: reply_projection.map(|reply| reply.message_id.clone()),
            reply_ref_line: None,
            reply_lines,
        };
    }
    let mut reply_lines = 0..0;
    let mut reply_ref_line = None;
    let reply_id = message.and_then(agent_message_reply_reference);
    if let Some(id) = reply_id {
        reply_ref_line = Some(lines.len());
        lines.push(format!(
            "  reply_source_ref: message:{}",
            sanitize_inline(id)
        ));
        let start = lines.len();
        if let Some(reply) = reply {
            lines.push(format!(
                "  received_agent_message: {}",
                message_header(reply)
            ));
            if let Some(route) = message_routing_context(reply) {
                lines.push(route);
            }
            lines.push(format!(
                "  reply_preview: {}",
                sanitize_inline(&body_preview(&reply.body))
            ));
        }
        reply_lines = start..lines.len();
    }
    let source_start = lines.len();
    if let Some(message) = message {
        lines.push(format!(
            "  summary: {}",
            sanitize_inline(&body_preview(&message.body))
        ));
        if let Some(output_ref) = message
            .source_refs
            .get("output_ref")
            .or_else(|| message.source_refs.get("stdout_ref"))
        {
            lines.push(format!("  output_ref: {}", sanitize_inline(output_ref)));
        }
    }
    let source_lines = source_start..lines.len();
    lines.push(format!(
        "  retrieval: use TaskStatus with task_id={} for exact lifecycle/result evidence; read only confirmed output refs/files boundedly",
        sanitize_inline(record.task_id)
    ));
    PendingTaskResultPreview {
        lines,
        result_identity: record.result_identity.to_owned(),
        task_id: record.task_id.to_owned(),
        work_item_id: record.work_item_id.map(str::to_owned),
        source_id: message.map(|message| message.id.clone()),
        source_lines,
        reply_id: reply_id.map(str::to_owned),
        reply_ref_line,
        reply_lines,
    }
}

fn write_pending_task_result_previews<'a>(
    writer: &mut impl std::fmt::Write,
    pending: impl Iterator<Item = &'a PendingTaskResultPreview> + Clone,
    count: usize,
    current_message: &MessageEnvelope,
    excluded_messages: &BTreeSet<String>,
    evidence_out: Option<&mut Vec<PendingTaskResultEvidence>>,
) -> std::fmt::Result {
    write_pending_task_result_preview_entries(
        writer,
        pending.map(PendingTaskResultPreviewEntry::Retained),
        count,
        current_message,
        excluded_messages,
        evidence_out,
    )
}

fn write_pending_task_result_preview_entries<'a>(
    writer: &mut impl std::fmt::Write,
    pending: impl Iterator<Item = PendingTaskResultPreviewEntry<'a>> + Clone,
    count: usize,
    current_message: &MessageEnvelope,
    excluded_messages: &BTreeSet<String>,
    mut evidence_out: Option<&mut Vec<PendingTaskResultEvidence>>,
) -> std::fmt::Result {
    if count == 0 {
        return Ok(());
    }
    let mut counting = CountingWriter {
        inner: writer,
        bytes: 0,
    };
    write!(counting, "Previously received terminal task results admitted to this execution (each result identity appears once):")?;
    // Revisit borrowed fragments instead of allocating dedup trees for each
    // capacity trial. Duplicate identities must not introduce new Message IDs.
    let unique = pending.clone().enumerate().filter(|(index, entry)| {
        !pending
            .clone()
            .take(*index)
            .any(|prior| prior.result_identity() == entry.result_identity())
    });
    for (index, entry) in unique.clone() {
        let seen = |id: &str| {
            pending
                .clone()
                .take(index)
                .enumerate()
                .any(|(prior_index, prior)| {
                    (prior.source_id() == Some(id) || prior.reply_id() == Some(id))
                        && !pending
                            .clone()
                            .take(prior_index)
                            .any(|first| first.result_identity() == prior.result_identity())
                })
        };
        let show_source = entry.source_id().is_some_and(|id| {
            id != current_message.id && !excluded_messages.contains(id) && !seen(id)
        });
        let show_reply = entry.reply_id().is_some_and(|id| {
            id != current_message.id
                && !excluded_messages.contains(id)
                && !seen(id)
                && !(show_source && entry.source_id() == Some(id))
        });
        let offsets = entry.write(&mut counting, show_source, show_reply)?;
        if let Some(evidence) = evidence_out.as_deref_mut() {
            let rendered_reply_message_id = show_reply
                .then(|| entry.reply_id().map(str::to_owned))
                .flatten();
            let rendered_reply_ref_message_id =
                if rendered_reply_message_id.is_none() && offsets.reply_ref_start_byte.is_some() {
                    entry.reply_id().map(str::to_owned)
                } else {
                    None
                };
            evidence.push(PendingTaskResultEvidence {
                start_byte: offsets.start_byte,
                result_identity: entry.result_identity().to_owned(),
                task_id: entry.task_id().to_owned(),
                work_item_id: entry.work_item_id().map(str::to_owned),
                work_item_ref_start_byte: offsets.work_item_ref_start_byte,
                rendered_source_message_id: show_source
                    .then(|| entry.source_id().map(str::to_owned))
                    .flatten(),
                source_start_byte: show_source.then_some(offsets.source_start_byte).flatten(),
                rendered_reply_message_id,
                reply_start_byte: show_reply
                    .then_some(offsets.reply_start_byte.or(offsets.reply_ref_start_byte))
                    .flatten(),
                rendered_reply_ref_message_id,
                reply_ref_start_byte: offsets.reply_ref_start_byte,
            });
        }
    }
    Ok(())
}

pub fn render_pending_task_result_previews<'a>(
    pending: impl ExactSizeIterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
) -> Option<String> {
    render_pending_task_result_previews_excluding(pending, current_message, &BTreeSet::new())
}

pub fn render_pending_task_result_previews_excluding<'a>(
    pending: impl ExactSizeIterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
    excluded_messages: &BTreeSet<String>,
) -> Option<String> {
    render_pending_task_result_previews_with_evidence(pending, current_message, excluded_messages)
        .map(|rendered| rendered.content)
}

pub fn render_pending_task_result_previews_with_evidence<'a>(
    pending: impl ExactSizeIterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
    excluded_messages: &BTreeSet<String>,
) -> Option<RenderedPendingTaskResults> {
    let count = pending.len();
    if count == 0 {
        return None;
    }
    let mut rendered = String::new();
    let mut evidence = Vec::new();
    write_pending_task_result_previews(
        &mut rendered,
        pending,
        count,
        current_message,
        excluded_messages,
        Some(&mut evidence),
    )
    .expect("String formatting cannot fail");
    Some(RenderedPendingTaskResults {
        content: rendered,
        evidence,
    })
}

pub fn pending_task_results_preview_bytes<'a>(
    pending: impl ExactSizeIterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
) -> usize {
    pending_task_results_preview_measure(pending, current_message).0
}

/// Exact bytes and Unicode scalar count from the final prompt formatter.
pub fn pending_task_results_preview_measure<'a>(
    pending: impl Iterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
) -> (usize, usize) {
    pending_task_result_preview_entries_measure(
        pending.map(PendingTaskResultPreviewEntry::Retained),
        current_message,
    )
}

/// Exact bytes and fixed-point token units from the final prompt formatter.
pub fn pending_task_results_preview_measure_token_units<'a>(
    pending: impl Iterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
) -> (usize, u64) {
    pending_task_result_preview_entries_measure_token_units(
        pending.map(PendingTaskResultPreviewEntry::Retained),
        current_message,
    )
}

pub fn measure_with_projected_result<'a, 'candidate>(
    pending: impl Iterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
    candidate: TaskResultHeader<'candidate>,
    source_projection: TaskResultProjection<'candidate>,
    reply_projection: Option<TaskResultProjection<'candidate>>,
) -> (usize, usize)
where
    'a: 'candidate,
{
    pending_task_result_preview_entries_measure(
        pending
            .map(|preview| PendingTaskResultPreviewEntry::Retained(preview))
            .chain(std::iter::once(PendingTaskResultPreviewEntry::Projected {
                record: candidate,
                source: source_projection,
                reply: reply_projection,
            })),
        current_message,
    )
}

pub fn measure_with_projected_result_token_units<'a, 'candidate>(
    pending: impl Iterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
    candidate: TaskResultHeader<'candidate>,
    source_projection: TaskResultProjection<'candidate>,
    reply_projection: Option<TaskResultProjection<'candidate>>,
) -> (usize, u64)
where
    'a: 'candidate,
{
    pending_task_result_preview_entries_measure_token_units(
        pending
            .map(|preview| PendingTaskResultPreviewEntry::Retained(preview))
            .chain(std::iter::once(PendingTaskResultPreviewEntry::Projected {
                record: candidate,
                source: source_projection,
                reply: reply_projection,
            })),
        current_message,
    )
}

fn pending_task_result_preview_entries_measure<'a>(
    pending: impl Iterator<Item = PendingTaskResultPreviewEntry<'a>> + Clone,
    current_message: &MessageEnvelope,
) -> (usize, usize) {
    struct TextCount(usize, usize);
    impl std::fmt::Write for TextCount {
        fn write_str(&mut self, value: &str) -> std::fmt::Result {
            self.0 = self.0.checked_add(value.len()).ok_or(std::fmt::Error)?;
            self.1 = self
                .1
                .checked_add(value.chars().count())
                .ok_or(std::fmt::Error)?;
            Ok(())
        }
    }
    let count = pending.clone().count();
    let mut text = TextCount(0, 0);
    match write_pending_task_result_preview_entries(
        &mut text,
        pending,
        count,
        current_message,
        &BTreeSet::new(),
        None,
    ) {
        Ok(()) => (text.0, text.1),
        Err(_) => (usize::MAX, usize::MAX),
    }
}

fn pending_task_result_preview_entries_measure_token_units<'a>(
    pending: impl Iterator<Item = PendingTaskResultPreviewEntry<'a>> + Clone,
    current_message: &MessageEnvelope,
) -> (usize, u64) {
    struct TokenUnitCount(usize, u64);
    impl std::fmt::Write for TokenUnitCount {
        fn write_str(&mut self, value: &str) -> std::fmt::Result {
            self.0 = self.0.checked_add(value.len()).ok_or(std::fmt::Error)?;
            self.1 = self
                .1
                .checked_add(holon_domain::token_estimate::text_token_units(value))
                .ok_or(std::fmt::Error)?;
            Ok(())
        }
    }
    let count = pending.clone().count();
    let mut text = TokenUnitCount(0, 0);
    match write_pending_task_result_preview_entries(
        &mut text,
        pending,
        count,
        current_message,
        &BTreeSet::new(),
        None,
    ) {
        Ok(()) => (text.0, text.1),
        Err(_) => (usize::MAX, u64::MAX),
    }
}

pub fn pending_settlement_preview(
    record: &TaskResultSettlementRecord,
    message: Option<&MessageEnvelope>,
    reply: Option<&MessageEnvelope>,
) -> PendingTaskResultPreview {
    pending_settlement_preview_with_projections(
        record,
        message,
        reply,
        record.source_projection.as_ref(),
        record.reply_projection.as_ref(),
    )
}

pub fn pending_settlement_preview_with_projections(
    record: &TaskResultSettlementRecord,
    message: Option<&MessageEnvelope>,
    reply: Option<&MessageEnvelope>,
    source_projection: Option<&IdleInputBatchItem>,
    reply_projection: Option<&IdleInputBatchItem>,
) -> PendingTaskResultPreview {
    pending_task_result_preview(
        task_result_header(record),
        message,
        reply,
        source_projection,
        reply_projection,
    )
}

pub fn task_result_header(record: &TaskResultSettlementRecord) -> TaskResultHeader<'_> {
    TaskResultHeader {
        result_identity: &record.result_identity,
        task_id: &record.task_id,
        task_status: &record.task_status,
        work_item_id: record.work_item_id.as_deref(),
        source: &record.source,
        rejoin_generation: record.rejoin_generation,
    }
}

#[cfg(test)]
mod tests;
