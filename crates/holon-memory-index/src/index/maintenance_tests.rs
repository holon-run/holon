use std::cell::{Cell, RefCell};

use super::*;
use crate::maintenance::{
    consume_initial_dirty_marker, IndexOutbox, IndexOutboxChange, MaintenanceSources,
    OutboxConsumption, RebuildPage, RebuildSourceRecord, RebuildSources, RebuildStart,
};
use crate::test_support::{maintenance_test_documents, maintenance_test_job};
use tempfile::tempdir;

const AGENT_ID: &str = "default";
const RUNTIME_ID: &str = "test-runtime";

struct TestSources<'a> {
    indexes_dir: &'a Path,
    sequences: RefCell<Vec<i64>>,
    acknowledgments: RefCell<Vec<i64>>,
    failed_sequence: Cell<Option<i64>>,
    rebuild_watermark: i64,
    document: Option<MemoryDocument>,
}

impl<'a> TestSources<'a> {
    fn new(indexes_dir: &'a Path) -> Self {
        Self {
            indexes_dir,
            sequences: RefCell::default(),
            acknowledgments: RefCell::default(),
            failed_sequence: Cell::default(),
            rebuild_watermark: 0,
            document: None,
        }
    }
}

impl IndexOutbox for &TestSources<'_> {
    fn cursor_runtime_id(&self) -> String {
        RUNTIME_ID.into()
    }

    fn read_after(
        &self,
        agent_id: &str,
        cursor: i64,
        limit: usize,
    ) -> Result<impl ExactSizeIterator<Item = IndexOutboxChange>> {
        assert_eq!(agent_id, AGENT_ID);
        let rows: Vec<_> = self
            .sequences
            .borrow()
            .iter()
            .copied()
            .filter(|&sequence| sequence > cursor)
            .take(limit)
            .collect();
        Ok(rows.into_iter().map(|change_seq| {
            let source_ref = format!("message:{change_seq}");
            IndexOutboxChange {
                change_seq,
                source: PendingSource {
                    document_key: document_key_for(AGENT_ID, &source_ref),
                    source_ref,
                    source_kind: "message".into(),
                    source_id: change_seq.to_string(),
                    operation: "delete".into(),
                },
            }
        }))
    }

    fn delete_acknowledged_through(&self, agent_id: &str, through_change_seq: i64) -> Result<()> {
        assert_eq!(agent_id, AGENT_ID);
        let reader = IndexStore::open_reader_in(self.indexes_dir, WriterMetrics::default())?;
        assert!(
            reader.cursor(RUNTIME_ID, agent_id, MEMORY_INDEX_OUTBOX_CURSOR)? >= through_change_seq
        );
        self.acknowledgments.borrow_mut().push(through_change_seq);
        self.sequences
            .borrow_mut()
            .retain(|&sequence| sequence > through_change_seq);
        Ok(())
    }
}

impl RebuildSources for TestSources<'_> {
    fn start(&self, agent_id: &str) -> Result<RebuildStart> {
        assert_eq!(agent_id, AGENT_ID);
        Ok(RebuildStart {
            generation: "test-generation".into(),
            runtime_high_watermark: self.rebuild_watermark,
            now: Utc::now(),
        })
    }

    fn consume_initial_dirty_marker(&self, job: &RebuildJob) -> Result<()> {
        consume_initial_dirty_marker(self.indexes_dir, job)
    }

    fn markdown_documents(&self) -> Result<crate::maintenance::MarkdownProjection> {
        Ok(Default::default())
    }
    fn read_page(&self, page: RebuildPage<'_>) -> Result<Vec<RebuildSourceRecord>> {
        let document = self.document.as_ref().expect("expected no source scans");
        if page.source_kind != document.source_kind || !page.cursor.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![RebuildSourceRecord {
            cursor: document.source_ref.clone(),
            documents: vec![document.clone()],
            document_offset: 0,
            total_documents: 1,
        }])
    }
}

impl MaintenanceSources for TestSources<'_> {
    fn agent_id(&self) -> &str {
        AGENT_ID
    }

    fn indexes_dir(&self) -> &Path {
        self.indexes_dir
    }

    fn open_outbox(&self) -> Result<Option<impl IndexOutbox>> {
        Ok(Some(self))
    }

    fn prepare_pending_source(&self, source: &PendingSource) -> Result<PreparedPendingSource> {
        if let Some(failed) = self.failed_sequence.get() {
            let sequence = source.source_id.parse::<i64>()?;
            assert!(sequence <= failed, "consumer advanced past the failed row");
            anyhow::ensure!(sequence != failed, "test preparation failed");
        }
        match &self.document {
            Some(document) if document.source_ref == source.source_ref => {
                Ok(PreparedPendingSource::Upsert(document.clone()))
            }
            _ => Ok(PreparedPendingSource::Delete),
        }
    }
}

fn advance_existing_rebuild(
    index: &mut IndexStore,
    indexes_dir: &Path,
    limit: usize,
) -> Result<bool> {
    index.refresh_bounded(
        &TestSources::new(indexes_dir),
        None,
        limit,
        &mut OutboxConsumption::default(),
    )?;
    Ok(index.rebuild_job(AGENT_ID)?.is_some())
}

#[test]
fn unchanged_markdown_restored_during_rebuild_survives_pruning() -> Result<()> {
    let dir = tempdir()?;
    let index = IndexStore::open_in(dir.path(), WriterMetrics::default())?;
    let mut doc = crate::projection::agent_memory_markdown_document(
        AGENT_ID.into(),
        "self",
        "self",
        &dir.path().join("self.md"),
        "restored".into(),
        Utc::now(),
    );
    doc.source_ref.push_str(":body");
    let docs = &crate::maintenance::MarkdownProjection {
        documents: vec![doc.clone()],
        ..Default::default()
    };
    index.repair_markdown_sources(AGENT_ID, docs)?;
    let job = maintenance_test_job(&index, AGENT_ID, MEMORY_INDEX_REBUILD_PHASE_PRUNE)?;
    index.repair_markdown_sources(AGENT_ID, docs)?;
    let seen: bool = index.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_index_rebuild_seen
         WHERE agent_id=?1 AND generation=?2 AND document_key=?3)",
        params![AGENT_ID, job.generation, document_key(&doc)],
        |row| row.get(0),
    )?;
    assert!(seen);
    Ok(())
}

#[test]
fn maintenance_legacy_finalize_cleans_in_slices_before_completion() -> Result<()> {
    let directory = tempdir()?;
    let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    let keys = maintenance_test_documents(&index, "default", 140)?;
    for number in 0..140 {
        index.enqueue_upsert(
            "default",
            "message",
            &number.to_string(),
            &format!("message:pending-{number:04}"),
        )?;
    }
    let job = maintenance_test_job(&index, "default", MEMORY_INDEX_REBUILD_PHASE_FINALIZE)?;
    for key in keys {
        index.connection.execute(
            "INSERT INTO memory_index_rebuild_seen VALUES (?1, ?2, ?3)",
            params![job.agent_id, job.generation, key],
        )?;
    }
    assert!(advance_existing_rebuild(&mut index, directory.path(), 7)?);
    let progress = index.rebuild_job("default")?.unwrap();
    assert_eq!(progress.phase, MEMORY_INDEX_REBUILD_PHASE_CLEANUP_PENDING);
    assert!(!progress.source_cursor.is_empty());
    assert_eq!(index.pending_sources_for_agent("default")?.len(), 133);
    index.enqueue_upsert("default", "message", "new", "message:aaa-new")?;
    index.connection.execute(
        "UPDATE memory_index_pending_sources SET enqueued_at = ?1
         WHERE source_ref = 'message:aaa-new'",
        [(job.started_at + chrono::Duration::seconds(1)).to_rfc3339()],
    )?;
    drop(index);
    let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    assert_eq!(
        index.rebuild_job("default")?.unwrap().source_cursor,
        progress.source_cursor
    );
    for _ in 0..128 {
        if !advance_existing_rebuild(&mut index, directory.path(), 7)? {
            break;
        }
    }
    assert!(index.rebuild_job("default")?.is_none());
    let pending = index.pending_sources_for_agent("default")?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].source_ref, "message:aaa-new");
    let seen: usize = index.connection.query_row(
        "SELECT COUNT(*) FROM memory_index_rebuild_seen",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(seen, 0);
    Ok(())
}

#[test]
fn maintenance_prune_bounds_seen_candidates_and_resumes_repair() -> Result<()> {
    let directory = tempdir()?;
    let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    let keys = maintenance_test_documents(&index, "default", 140)?;
    maintenance_test_documents(&index, "default-extra", 3)?;
    let job = maintenance_test_job(&index, "default", MEMORY_INDEX_REBUILD_PHASE_PRUNE)?;
    for key in &keys[..139] {
        index.connection.execute(
            "INSERT INTO memory_index_rebuild_seen VALUES (?1, ?2, ?3)",
            params![job.agent_id, job.generation, key],
        )?;
    }
    index.connection.execute(
        "DELETE FROM memory_documents_fts_rows WHERE document_key = ?1",
        [&keys[139]],
    )?;
    index.connection.execute(
        "INSERT INTO memory_documents_fts (title, body_clean, cjk_grams, document_key)
         VALUES ('duplicate', 'duplicate', '', ?1)",
        [&keys[139]],
    )?;
    assert_eq!(index.prune_rebuild_slice(&job, 3)?, 3);
    assert_eq!(
        index.rebuild_job("default")?.unwrap().source_cursor,
        keys[2]
    );
    drop(index);
    let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    let resumed = index.rebuild_job("default")?.unwrap();
    assert_eq!(index.prune_rebuild_slice(&resumed, 3)?, 3);
    assert_eq!(
        index.rebuild_job("default")?.unwrap().source_cursor,
        keys[5]
    );
    for _ in 0..256 {
        if !advance_existing_rebuild(&mut index, directory.path(), 3)? {
            break;
        }
    }
    assert!(index.rebuild_job("default")?.is_none());
    for table in [
        "memory_documents",
        "memory_documents_fts",
        "memory_documents_fts_rows",
    ] {
        let count: usize = index.connection.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE document_key = ?1"),
            [&keys[139]],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0, "{table} retains stale broken-map document");
    }
    let remaining: usize =
        index
            .connection
            .query_row("SELECT COUNT(*) FROM memory_documents", [], |row| {
                row.get(0)
            })?;
    assert_eq!(remaining, 142);
    Ok(())
}

#[test]
fn outbox_batches_stop_at_failed_preparation_and_retry_from_committed_cursor() -> Result<()> {
    let directory = tempdir()?;
    let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    let sources = TestSources::new(directory.path());
    *sources.sequences.borrow_mut() = vec![3, 7, 12];
    sources.failed_sequence.set(Some(7));
    let mut consumption = OutboxConsumption::default();

    let error = index
        .refresh_bounded(&sources, None, 3, &mut consumption)
        .expect_err("failed preparation must stop the refresh");
    let error = format!("{error:#}");
    assert!(error.contains("change_seq=7"));
    assert!(error.contains("test preparation failed"));
    assert_eq!(consumption.error_count, 1);
    assert!(!consumption.reached_limit);
    assert_eq!(
        index.cursor(RUNTIME_ID, AGENT_ID, MEMORY_INDEX_OUTBOX_CURSOR)?,
        3
    );
    assert_eq!(*sources.acknowledgments.borrow(), [3]);
    assert_eq!(*sources.sequences.borrow(), [7, 12]);

    sources.failed_sequence.set(None);
    index.refresh_bounded(&sources, None, 2, &mut consumption)?;
    assert_eq!(consumption.error_count, 0);
    assert!(consumption.reached_limit);
    assert_eq!(
        index.cursor(RUNTIME_ID, AGENT_ID, MEMORY_INDEX_OUTBOX_CURSOR)?,
        12
    );
    assert_eq!(*sources.acknowledgments.borrow(), [3, 12]);
    assert!(sources.sequences.borrow().is_empty());
    Ok(())
}

#[test]
fn pending_source_snapshot_does_not_apply_after_same_key_reenqueue() -> Result<()> {
    let directory = tempdir()?;
    let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    let source_ref = "message:maintenance-0000";
    let document_key = maintenance_test_documents(&index, AGENT_ID, 1)?.remove(0);
    index.enqueue_source(
        AGENT_ID,
        "message",
        "maintenance-0000",
        source_ref,
        "delete",
        None,
        "test_stale_delete",
    )?;
    let stale = index
        .pending_sources_for_agent_with_limit(AGENT_ID, 1)?
        .remove(0);
    index.enqueue_upsert(AGENT_ID, "message", "maintenance-0000", source_ref)?;
    index.consume_pending_source_snapshot(&stale, &Ok(PreparedPendingSource::Delete))?;

    let (operation, revision): (String, i64) = index.connection.query_row(
        "SELECT operation, revision FROM memory_index_pending_sources WHERE document_key = ?1",
        [&document_key],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(operation, "upsert");
    assert!(revision > stale.revision);
    let document_exists: bool = index.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_documents WHERE document_key = ?1)",
        [&document_key],
        |row| row.get(0),
    )?;
    assert!(document_exists);
    index.refresh_bounded(
        &TestSources::new(directory.path()),
        None,
        10,
        &mut OutboxConsumption::default(),
    )?;
    assert!(index.pending_sources_for_agent(AGENT_ID)?.is_empty());
    Ok(())
}

#[test]
fn rebuild_repairs_incomplete_projection_before_acknowledging_the_watermark() -> Result<()> {
    for missing_part in ["document", "row_map", "fts_row"] {
        let directory = tempdir()?;
        let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
        let mut sources = TestSources::new(directory.path());
        sources.rebuild_watermark = 7;
        sources.document = Some(MemoryDocument {
            source_ref: "message:rebuild-fixture".into(),
            source_kind: "message".into(),
            scope_kind: "agent".into(),
            workspace_id: None,
            agent_id: AGENT_ID.into(),
            source_path: None,
            title: "test source".into(),
            body: format!("missing {missing_part} rebuild sentinel"),
            sanitized_excerpt: "test source".into(),
            updated_at: Utc::now(),
            metadata: Value::Null,
        });
        *sources.sequences.borrow_mut() = vec![3, 7, 12];
        index.rebuild(&sources, None)?;

        let document_key = document_key_for(AGENT_ID, "message:rebuild-fixture");
        let delete = match missing_part {
            "document" => "DELETE FROM memory_documents WHERE document_key = ?1",
            "row_map" => "DELETE FROM memory_documents_fts_rows WHERE document_key = ?1",
            "fts_row" => "DELETE FROM memory_documents_fts
                WHERE rowid = (SELECT fts_rowid FROM memory_documents_fts_rows WHERE document_key = ?1)",
            _ => unreachable!(),
        };
        index.connection.execute(delete, [&document_key])?;
        index.rebuild(&sources, None)?;

        for table in [
            "memory_documents",
            "memory_documents_fts",
            "memory_documents_fts_rows",
        ] {
            let count: i64 = index.connection.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE document_key = ?1"),
                [&document_key],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1, "{table} must recover a missing {missing_part}");
        }
        assert_eq!(*sources.acknowledgments.borrow(), [7, 7]);
        assert_eq!(*sources.sequences.borrow(), [12]);
    }
    Ok(())
}

#[test]
fn rebuild_scan_defers_unmapped_fts_cleanup_to_rowid_repair_and_excludes_superseded_fts_rows(
) -> Result<()> {
    let directory = tempdir()?;
    let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    let initial_doc = MemoryDocument {
        source_ref: "message:unmapped-rebuild".into(),
        source_kind: "message".into(),
        scope_kind: "agent".into(),
        workspace_id: None,
        agent_id: AGENT_ID.into(),
        source_path: None,
        title: "unmapped fts rebuild target".into(),
        body: "uniqueRebuildTokenAlpha sharedRebuildToken searchable content".into(),
        sanitized_excerpt: "uniqueRebuildTokenAlpha sharedRebuildToken searchable content".into(),
        updated_at: Utc::now(),
        metadata: Value::Null,
    };
    index.upsert_document(&initial_doc)?;
    let key = document_key_for(AGENT_ID, "message:unmapped-rebuild");

    // Seed a second document whose rowid mapping is absent (legacy unmapped
    // index row) and is NOT touched by the partial scan step below, ensuring
    // search keeps backward compatibility for not-yet-mapped rows.
    let legacy_unmapped_doc = MemoryDocument {
        source_ref: "message:legacy-unmapped".into(),
        source_kind: "message".into(),
        scope_kind: "agent".into(),
        workspace_id: None,
        agent_id: AGENT_ID.into(),
        source_path: None,
        title: "legacy unmapped target".into(),
        body: "legacyUnmappedCompatToken content".into(),
        sanitized_excerpt: "legacyUnmappedCompatToken content".into(),
        updated_at: Utc::now(),
        metadata: Value::Null,
    };
    index.upsert_document(&legacy_unmapped_doc)?;
    let legacy_key = document_key_for(AGENT_ID, "message:legacy-unmapped");
    index.connection.execute(
        "DELETE FROM memory_documents_fts_rows WHERE document_key IN (?1, ?2)",
        params![&key, &legacy_key],
    )?;

    // Rebuild-scan the target key with updated body text (Alpha -> Beta) while
    // its old unmapped Alpha FTS row still sits in `memory_documents_fts`.
    let mut updated_doc = initial_doc.clone();
    updated_doc.body = "uniqueRebuildTokenBeta sharedRebuildToken updated content".into();
    updated_doc.sanitized_excerpt = updated_doc.body.clone();

    let job = maintenance_test_job(&index, AGENT_ID, MEMORY_INDEX_REBUILD_PHASE_SCAN)?;
    let (processed, used) =
        index.apply_rebuild_scan_steps(&job, &[(updated_doc.clone(), "cursor-1".into(), 0, 1)])?;
    assert_eq!((processed, used), (1, 1));
    // Also mark `legacy_key` as seen (as if a later scan step saw it unchanged
    // or verify legacy unmapped search directly before prune runs).

    // Before prune_repair runs, both the old unmapped Alpha FTS row and the
    // fresh mapped Beta FTS row exist in `memory_documents_fts`, and the repair
    // sentinel is recorded in `memory_index_rebuild_seen`.
    let fts_count_during_scan: i64 = index.connection.query_row(
        "SELECT COUNT(*) FROM memory_documents_fts WHERE document_key = ?1",
        [&key],
        |row| row.get(0),
    )?;
    assert_eq!(fts_count_during_scan, 2);
    let sentinel_present: bool = index.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_index_rebuild_seen
             WHERE agent_id = ?1 AND generation = ?2 AND document_key = ?3)",
        params![
            job.agent_id,
            job.generation,
            MEMORY_INDEX_REBUILD_FTS_REPAIR_SENTINEL
        ],
        |row| row.get(0),
    )?;
    assert!(sentinel_present);

    // Before prune_repair:
    // 1. Stale superseded term `Alpha` must return 0 hits (excluded in SQL
    //    before `LIMIT`, never re-attaching old FTS text to new metadata).
    // 2. Updated term `Beta` and shared term `sharedRebuildToken` must each
    //    match once with the updated Beta snippet.
    // 3. Unmapped legacy document (`m.fts_rowid IS NULL`) remains searchable.
    let stale_hits_before = index.search(
        "uniqueRebuildTokenAlpha",
        10,
        &[AGENT_ID.to_string()],
        &[],
        None,
        true,
    )?;
    assert!(
        stale_hits_before.is_empty(),
        "superseded FTS row must not match before prune_repair: {stale_hits_before:?}"
    );
    let fresh_hits_before = index.search(
        "uniqueRebuildTokenBeta",
        10,
        &[AGENT_ID.to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(fresh_hits_before.len(), 1);
    assert_eq!(fresh_hits_before[0].source_ref, "message:unmapped-rebuild");

    let shared_hits_before = index.search(
        "sharedRebuildToken",
        1,
        &[AGENT_ID.to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(shared_hits_before.len(), 1);
    assert!(
        shared_hits_before[0]
            .snippet
            .contains("uniqueRebuildTokenBeta"),
        "LIMIT 1 must select the active mapped Beta row, not the superseded Alpha row: {:?}",
        shared_hits_before[0].snippet
    );

    let legacy_hits_before = index.search(
        "legacyUnmappedCompatToken",
        10,
        &[AGENT_ID.to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(legacy_hits_before.len(), 1);
    assert_eq!(legacy_hits_before[0].source_ref, "message:legacy-unmapped");

    // Transition to PRUNE and drive bounded prune + rowid repair + cleanup.
    index.update_rebuild_phase(&job, MEMORY_INDEX_REBUILD_PHASE_PRUNE)?;
    for _ in 0..32 {
        if !advance_existing_rebuild(&mut index, directory.path(), 4)? {
            break;
        }
    }
    assert!(index.rebuild_job(AGENT_ID)?.is_none());
    let fts_count_after: i64 = index.connection.query_row(
        "SELECT COUNT(*) FROM memory_documents_fts WHERE document_key = ?1",
        [&key],
        |row| row.get(0),
    )?;
    assert_eq!(fts_count_after, 1);
    let seen_remaining: i64 = index.connection.query_row(
        "SELECT COUNT(*) FROM memory_index_rebuild_seen",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(seen_remaining, 0);

    // After prune_repair: old term still returns 0 hits; new term matches once.
    let stale_hits_after = index.search(
        "uniqueRebuildTokenAlpha",
        10,
        &[AGENT_ID.to_string()],
        &[],
        None,
        true,
    )?;
    assert!(stale_hits_after.is_empty());
    let fresh_hits_after = index.search(
        "uniqueRebuildTokenBeta",
        10,
        &[AGENT_ID.to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(fresh_hits_after.len(), 1);
    assert_eq!(fresh_hits_after[0].source_ref, "message:unmapped-rebuild");
    Ok(())
}
