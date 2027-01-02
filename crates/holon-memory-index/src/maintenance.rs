//! Bounded refresh and rebuild of the derived memory index.

use std::{collections::BTreeSet, fs, path::Path};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::{
    all_backfill_source_kinds, IndexStore, MemoryDocument, PendingSource, PreparedPendingSource,
    RebuildJob, MEMORY_INDEX_OUTBOX_CURSOR, MEMORY_INDEX_REBUILD_PHASE_CLEANUP_PENDING,
    MEMORY_INDEX_REBUILD_PHASE_CLEANUP_SEEN, MEMORY_INDEX_REBUILD_PHASE_FINALIZE,
    MEMORY_INDEX_REBUILD_PHASE_FINALIZE_COMMIT, MEMORY_INDEX_REBUILD_PHASE_PRUNE,
    MEMORY_INDEX_REBUILD_PHASE_PRUNE_REPAIR, MEMORY_INDEX_REBUILD_PHASE_PRUNE_REPAIRED,
    MEMORY_INDEX_REBUILD_PHASE_SCAN, MEMORY_INDEX_REBUILD_SOURCE_KIND,
};

pub struct RebuildStart {
    pub generation: String,
    pub runtime_high_watermark: i64,
    pub now: DateTime<Utc>,
}

/// A bounded request against the authoritative source named by the job.
pub struct RebuildPage<'a> {
    pub source_kind: &'a str,
    pub cursor: &'a str,
    pub document_offset: usize,
    pub limit: usize,
}

#[derive(Debug)]
pub struct RebuildSourceRecord {
    pub cursor: String,
    pub documents: Vec<MemoryDocument>,
    pub document_offset: usize,
    pub total_documents: usize,
}

/// Authority access and dirty marker handling are supplied by the caller.
pub trait RebuildSources {
    fn start(&self, agent_id: &str) -> Result<RebuildStart>;
    fn consume_initial_dirty_marker(&self, job: &RebuildJob) -> Result<()>;
    fn read_page(&self, page: RebuildPage<'_>) -> Result<Vec<RebuildSourceRecord>>;
    fn markdown_documents(&self) -> Result<MarkdownProjection>;
}

#[derive(Default)]
pub struct MarkdownProjection {
    pub documents: Vec<MemoryDocument>,
    pub failed_topics: BTreeSet<String>,
}

impl MarkdownProjection {
    pub fn failed(&self, source_ref: &str) -> bool {
        source_ref
            .strip_prefix("agent_memory:")
            .and_then(|suffix| suffix.split(':').next())
            .is_some_and(|topic| self.failed_topics.contains(topic))
    }
}

enum RebuildAdvance {
    Idle,
    Pending,
    ReadyToFinalize(RebuildJob),
}

pub struct IndexOutboxChange {
    pub change_seq: i64,
    pub source: PendingSource,
}

struct AppliedOutboxPrefix {
    acknowledged_through: i64,
    error: Option<anyhow::Error>,
}

/// Access to the authoritative outbox. Reads return an ordered page for one agent.
pub trait IndexOutbox {
    fn cursor_runtime_id(&self) -> String;
    fn read_after(
        &self,
        agent_id: &str,
        cursor: i64,
        limit: usize,
    ) -> Result<impl ExactSizeIterator<Item = IndexOutboxChange>>;
    fn delete_acknowledged_through(&self, agent_id: &str, through_change_seq: i64) -> Result<()>;
}

/// Runtime supplies canonical reads and the complete bounded curated Markdown projection.
pub trait MaintenanceSources: RebuildSources {
    fn agent_id(&self) -> &str;
    fn indexes_dir(&self) -> &Path;
    fn open_outbox(&self) -> Result<Option<impl IndexOutbox>>;
    fn prepare_pending_source(&self, source: &PendingSource) -> Result<PreparedPendingSource>;
}

#[derive(Default)]
pub struct OutboxConsumption {
    pub reached_limit: bool,
    pub error_count: usize,
}

pub fn dirty_filename_for_agent(agent_id: &str) -> String {
    let agent_key: String = agent_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    format!("memory.{agent_key}.dirty")
}

pub fn is_dirty(indexes_dir: &Path, agent_id: &str) -> bool {
    indexes_dir
        .join(dirty_filename_for_agent(agent_id))
        .exists()
}

pub fn consume_initial_dirty_marker(indexes_dir: &Path, job: &RebuildJob) -> Result<()> {
    let dirty_path = indexes_dir.join(dirty_filename_for_agent(&job.agent_id));
    if !dirty_path.exists() {
        return Ok(());
    }
    let consumed_path = dirty_path.with_extension(format!("rebuild-{}.dirty", job.generation));
    match fs::rename(dirty_path, &consumed_path) {
        Ok(()) => {
            let _ = fs::remove_file(consumed_path);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

impl IndexStore {
    pub fn agents_needing_backfill(
        &self,
        indexes_dir: &Path,
        extra_agent_ids: &[String],
    ) -> Result<Vec<String>> {
        let mut candidates = BTreeSet::new();
        candidates.extend(extra_agent_ids.iter().cloned());
        candidates.extend(self.agent_ids_with_cursors()?);
        candidates.extend(self.agent_ids_with_pending_sources()?);
        let mut needing = Vec::new();
        for agent_id in candidates {
            if is_dirty(indexes_dir, &agent_id)
                || !self.has_backfill_checkpoints_for_agent(&agent_id)?
                || self.has_stale_source_states_for_agent(&agent_id)?
            {
                needing.push(agent_id);
            }
        }
        Ok(needing)
    }

    pub fn rebuild(
        &mut self,
        sources: &impl MaintenanceSources,
        active_workspace_id: Option<&str>,
    ) -> Result<()> {
        const REBUILD_SLICE_LIMIT: usize = 500;
        self.enqueue_rebuild_intent(sources.agent_id(), active_workspace_id, "explicit_rebuild")?;
        while self.advance_rebuild(sources, REBUILD_SLICE_LIMIT)? {}
        Ok(())
    }

    pub fn refresh_bounded(
        &mut self,
        sources: &impl MaintenanceSources,
        active_workspace_id: Option<&str>,
        batch_limit: usize,
        consumption: &mut OutboxConsumption,
    ) -> Result<()> {
        let agent_id = sources.agent_id();
        let handled_rebuild = self.rebuild_job(agent_id)?.is_some()
            || !self.rebuild_intents_for_agent(agent_id)?.is_empty();
        self.advance_rebuild(sources, batch_limit.max(1))?;
        if !handled_rebuild {
            self.refresh_sources(sources, active_workspace_id, batch_limit, consumption)?;
        }
        Ok(())
    }

    pub fn refresh_sources(
        &mut self,
        sources: &impl MaintenanceSources,
        active_workspace_id: Option<&str>,
        batch_limit: usize,
        consumption: &mut OutboxConsumption,
    ) -> Result<()> {
        let agent_id = sources.agent_id();
        let prepare = |source: &PendingSource| sources.prepare_pending_source(source);
        let result = self.consume_outbox(sources, batch_limit, consumption);
        self.finish_write("memory_index.refresh_runtime_outbox", result)?;
        let result = self.consume_pending_sources(agent_id, batch_limit, &prepare);
        self.finish_write("memory_index.refresh_pending_sources", result)?;
        let result = self.consume_stale_sources(agent_id, batch_limit, &prepare);
        self.finish_write("memory_index.refresh_stale_sources", result)?;
        let result = self.repair_markdown_sources(agent_id, &sources.markdown_documents()?);
        self.finish_write("memory_index.repair_markdown_sources", result)?;
        if is_dirty(sources.indexes_dir(), agent_id) {
            tracing::debug!(
                agent_id,
                active_workspace_id,
                "memory index remains dirty; search returns bounded stale projection"
            );
        }
        Ok(())
    }

    fn advance_rebuild(
        &mut self,
        sources: &impl MaintenanceSources,
        slice_limit: usize,
    ) -> Result<bool> {
        let result = self
            .advance_rebuild_phases(sources, sources.agent_id(), slice_limit)
            .and_then(|advance| match advance {
                RebuildAdvance::Idle => Ok(false),
                RebuildAdvance::Pending => Ok(true),
                RebuildAdvance::ReadyToFinalize(job) => {
                    self.finalize_and_acknowledge_rebuild(sources, &job)?;
                    Ok(false)
                }
            });
        self.finish_write("memory_index.advance_rebuild", result)
    }

    fn finalize_and_acknowledge_rebuild(
        &self,
        sources: &impl MaintenanceSources,
        job: &RebuildJob,
    ) -> Result<()> {
        let outbox = sources
            .open_outbox()?
            .context("runtime database is required for memory index rebuild")?;
        let now = Utc::now();
        self.finalize_rebuild(job, &outbox.cursor_runtime_id(), now)?;
        if job.runtime_high_watermark > 0 {
            if let Err(error) =
                outbox.delete_acknowledged_through(&job.agent_id, job.runtime_high_watermark)
            {
                tracing::warn!(
                    agent_id = %job.agent_id,
                    through_change_seq = job.runtime_high_watermark,
                    error = %error,
                    "failed to delete memory index outbox rows acknowledged by rebuild"
                );
            }
        }
        tracing::info!(
            agent_id = %job.agent_id,
            generation = %job.generation,
            documents_processed = job.documents_processed,
            elapsed_ms = (now - job.started_at).num_milliseconds().max(0),
            "completed bounded memory index rebuild"
        );
        Ok(())
    }

    fn advance_rebuild_phases(
        &mut self,
        sources: &dyn RebuildSources,
        agent_id: &str,
        slice_limit: usize,
    ) -> Result<RebuildAdvance> {
        let mut remaining = slice_limit.max(1);
        let started_job = if self.rebuild_job(agent_id)?.is_none() {
            self.start_rebuild_job(sources, agent_id)?
        } else {
            false
        };
        let Some(initial_job) = self.rebuild_job(agent_id)? else {
            return Ok(RebuildAdvance::Idle);
        };
        if started_job {
            sources.consume_initial_dirty_marker(&initial_job)?;
        }
        loop {
            let Some(job) = self.rebuild_job(agent_id)? else {
                return Ok(RebuildAdvance::Idle);
            };
            let used = match job.phase.as_str() {
                MEMORY_INDEX_REBUILD_PHASE_SCAN => {
                    self.scan_rebuild_slice(sources, &job, remaining)?
                }
                MEMORY_INDEX_REBUILD_PHASE_PRUNE | MEMORY_INDEX_REBUILD_PHASE_PRUNE_REPAIRED => {
                    self.prune_rebuild_slice(&job, remaining)?
                }
                MEMORY_INDEX_REBUILD_PHASE_PRUNE_REPAIR => {
                    self.prune_rebuild_fts_repair_slice(&job, remaining)?
                }
                MEMORY_INDEX_REBUILD_PHASE_FINALIZE => {
                    // Also upgrades jobs persisted in the old unsliced final
                    // phase. Do not publish completion before cleanup resumes.
                    self.update_rebuild_phase(&job, MEMORY_INDEX_REBUILD_PHASE_CLEANUP_PENDING)?;
                    0
                }
                MEMORY_INDEX_REBUILD_PHASE_CLEANUP_PENDING => {
                    self.cleanup_rebuild_pending_slice(&job, remaining)?
                }
                MEMORY_INDEX_REBUILD_PHASE_CLEANUP_SEEN => {
                    self.cleanup_rebuild_seen_slice(&job, remaining)?
                }
                MEMORY_INDEX_REBUILD_PHASE_FINALIZE_COMMIT => {
                    return Ok(RebuildAdvance::ReadyToFinalize(job));
                }
                phase => anyhow::bail!(
                    "unsupported memory index rebuild phase {phase:?} for agent {}",
                    job.agent_id
                ),
            };
            remaining = remaining.saturating_sub(used);
            if used > 0 && remaining == 0 {
                return Ok(RebuildAdvance::Pending);
            }
        }
    }

    fn start_rebuild_job(&mut self, sources: &dyn RebuildSources, agent_id: &str) -> Result<bool> {
        let Some(_intent) = self.rebuild_intents_for_agent(agent_id)?.into_iter().next() else {
            return Ok(false);
        };
        let RebuildStart {
            generation,
            runtime_high_watermark,
            now,
        } = sources.start(agent_id)?;
        self.start_rebuild(agent_id, &generation, runtime_high_watermark, now)?;
        tracing::info!(
            agent_id = %agent_id,
            generation = %generation,
            runtime_high_watermark,
            "started bounded memory index rebuild"
        );
        Ok(true)
    }

    fn scan_rebuild_slice(
        &mut self,
        sources: &dyn RebuildSources,
        job: &RebuildJob,
        slice_limit: usize,
    ) -> Result<usize> {
        let source_kinds = all_backfill_source_kinds();
        if job.source_kind_index >= source_kinds.len() {
            self.update_rebuild_phase(job, MEMORY_INDEX_REBUILD_PHASE_PRUNE)?;
            return Ok(0);
        }
        let source_kind = source_kinds[job.source_kind_index];
        let page = RebuildPage {
            source_kind,
            cursor: &job.source_cursor,
            document_offset: job.source_offset,
            limit: slice_limit,
        };
        let records = if source_kind == "agent_memory_markdown" {
            let mut snapshot = sources.markdown_documents()?;
            if !snapshot.failed_topics.is_empty() {
                self.protect_failed_markdown_topics(&job.agent_id, &snapshot)?;
            }
            snapshot
                .documents
                .sort_by(|left, right| left.source_ref.cmp(&right.source_ref));
            snapshot
                .documents
                .into_iter()
                .filter(|doc| {
                    doc.source_ref.as_str() > page.cursor
                        || (page.document_offset > 0 && doc.source_ref == page.cursor)
                })
                .take(page.limit)
                .map(|document| RebuildSourceRecord {
                    cursor: document.source_ref.clone(),
                    documents: vec![document],
                    document_offset: 0,
                    total_documents: 1,
                })
                .collect()
        } else {
            sources.read_page(page)?
        };
        if records.is_empty() {
            let next_index = job.source_kind_index + 1;
            let phase = if next_index >= source_kinds.len() {
                MEMORY_INDEX_REBUILD_PHASE_PRUNE
            } else {
                MEMORY_INDEX_REBUILD_PHASE_SCAN
            };
            self.advance_rebuild_source_kind(job, next_index, phase)?;
            return Ok(0);
        }

        let mut remaining = slice_limit;
        let mut next_cursor = job.source_cursor.clone();
        let mut next_offset = job.source_offset;
        let mut steps = Vec::new();
        let mut empty_record_units = 0usize;
        for record in records {
            let offset = record.document_offset.min(record.total_documents);
            let available = record.total_documents.saturating_sub(offset);
            let take = record.documents.len().min(remaining);
            if take == 0 {
                empty_record_units = empty_record_units.saturating_add(1);
                remaining = remaining.saturating_sub(1);
                next_cursor = record.cursor;
                next_offset = 0;
                if remaining == 0 {
                    break;
                }
                continue;
            }
            let taken_docs: Vec<_> = record.documents.into_iter().take(take).collect();
            let last_idx = taken_docs.len() - 1;
            for (idx, doc) in taken_docs.into_iter().enumerate() {
                let (doc_cursor, doc_offset) = if idx < last_idx || take < available {
                    (record.cursor.clone(), offset + idx + 1)
                } else {
                    (record.cursor.clone(), 0)
                };
                let units = 1 + std::mem::take(&mut empty_record_units);
                steps.push((doc, doc_cursor, doc_offset, units));
            }
            remaining = remaining.saturating_sub(take);
            if take < available {
                next_cursor = record.cursor;
                next_offset = offset + take;
                break;
            }
            next_cursor = record.cursor;
            next_offset = 0;
            if remaining == 0 {
                break;
            }
        }

        let (docs_processed, used) = if steps.is_empty() {
            self.apply_rebuild_scan(job, &[], &next_cursor, next_offset)?;
            (0, slice_limit.saturating_sub(remaining))
        } else {
            let (docs, mut used_units) = self.apply_rebuild_scan_steps(job, &steps)?;
            if docs == steps.len() && empty_record_units > 0 {
                self.apply_rebuild_scan(job, &[], &next_cursor, next_offset)?;
                used_units = used_units.saturating_add(empty_record_units);
            }
            (docs, used_units)
        };
        tracing::debug!(
            agent_id = %job.agent_id,
            generation = %job.generation,
            source_kind,
            documents = docs_processed,
            "advanced bounded memory index rebuild scan"
        );
        Ok(used)
    }

    fn consume_pending_sources(
        &mut self,
        agent_id: &str,
        limit: usize,
        prepare: &dyn Fn(&PendingSource) -> Result<PreparedPendingSource>,
    ) -> Result<()> {
        let pending = self.pending_sources_for_agent_with_limit(agent_id, limit)?;
        for pending_source in pending {
            let source = &pending_source.source;
            if source.source_kind == MEMORY_INDEX_REBUILD_SOURCE_KIND {
                continue;
            }
            let prepared = prepare(source);
            self.consume_pending_source_snapshot(&pending_source, &prepared)?;
        }
        Ok(())
    }

    fn consume_stale_sources(
        &mut self,
        agent_id: &str,
        limit: usize,
        prepare: &dyn Fn(&PendingSource) -> Result<PreparedPendingSource>,
    ) -> Result<()> {
        let stale_sources = self.stale_source_states_for_agent_with_limit(agent_id, limit)?;
        for source in stale_sources {
            // Markdown layout changes must replace the entire agent set atomically.
            if source.source_kind == "agent_memory_markdown" {
                continue;
            }
            let prepared = match prepare(&source) {
                Ok(prepared) => prepared,
                Err(error) => {
                    tracing::warn!(
                        agent_id,
                        source_kind = %source.source_kind,
                        source_ref = %source.source_ref,
                        error = %error,
                        "skipping failed stale memory index source refresh"
                    );
                    continue;
                }
            };
            self.apply_stale_source(agent_id, &source, &prepared)?;
        }
        self.refresh_stale_meta(agent_id)
    }

    fn consume_outbox(
        &mut self,
        sources: &impl MaintenanceSources,
        limit: usize,
        consumption: &mut OutboxConsumption,
    ) -> Result<()> {
        *consumption = OutboxConsumption::default();
        let Some(outbox) = sources.open_outbox()? else {
            return Ok(());
        };
        let agent_id = sources.agent_id();
        let runtime_id = outbox.cursor_runtime_id();
        let cursor = self.cursor(&runtime_id, agent_id, MEMORY_INDEX_OUTBOX_CURSOR)?;
        let rows = outbox.read_after(agent_id, cursor, limit)?;
        let row_count = rows.len();
        let AppliedOutboxPrefix {
            acknowledged_through,
            error,
        } = self.apply_outbox_prefix(&runtime_id, agent_id, cursor, rows, &|source| {
            sources.prepare_pending_source(source)
        });

        // Include previously committed rows left behind by a crash or failed GC.
        // The failed row and its successors stay available for ordered retry.
        if acknowledged_through > 0 {
            if let Err(error) = outbox.delete_acknowledged_through(agent_id, acknowledged_through) {
                tracing::warn!(
                    agent_id,
                    through_change_seq = acknowledged_through,
                    error = %error,
                    "failed to delete consumed memory index outbox rows"
                );
            }
        }
        if let Some(error) = error {
            consumption.error_count = 1;
            tracing::warn!(
                agent_id,
                through_change_seq = acknowledged_through,
                error = ?error,
                "memory index outbox apply failed; retaining rows for ordered retry"
            );
            return Err(error);
        }
        consumption.reached_limit = limit > 0 && row_count >= limit;
        Ok(())
    }

    /// Apply rows in source order. Each successful index write and cursor
    /// update commit together before the row can be acknowledged.
    fn apply_outbox_prefix(
        &mut self,
        runtime_id: &str,
        agent_id: &str,
        cursor: i64,
        changes: impl Iterator<Item = IndexOutboxChange>,
        prepare: &dyn Fn(&PendingSource) -> Result<PreparedPendingSource>,
    ) -> AppliedOutboxPrefix {
        let mut last_successful_seq = cursor;
        for IndexOutboxChange { change_seq, source } in changes {
            let result = prepare(&source).and_then(|prepared| {
                self.apply_outbox_change(runtime_id, agent_id, &source, &prepared, change_seq)
            });
            if let Err(error) = result {
                return AppliedOutboxPrefix {
                    acknowledged_through: last_successful_seq,
                    error: Some(error.context(format!(
                        "agent_id={} change_seq={} source_kind={} source_ref={}",
                        agent_id, change_seq, source.source_kind, source.source_ref
                    ))),
                };
            }
            last_successful_seq = change_seq;
        }
        AppliedOutboxPrefix {
            acknowledged_through: last_successful_seq,
            error: None,
        }
    }
}
