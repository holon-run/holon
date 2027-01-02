use super::*;
use crate::maintenance::{
    consume_initial_dirty_marker, IndexOutbox, IndexOutboxChange, MaintenanceSources,
    OutboxConsumption, RebuildPage, RebuildSourceRecord, RebuildSources, RebuildStart,
};
use chrono::Duration as ChronoDuration;
use std::sync::mpsc;
use tempfile::tempdir;

const MIGRATION_AGENT: &str = "default";
const MIGRATION_RUNTIME_ID: &str = "v2-migration-runtime";

struct MigrationSources<'a> {
    indexes_dir: &'a Path,
    documents: Vec<MemoryDocument>,
}

impl IndexOutbox for &MigrationSources<'_> {
    fn cursor_runtime_id(&self) -> String {
        MIGRATION_RUNTIME_ID.into()
    }

    fn read_after(
        &self,
        _agent_id: &str,
        _cursor: i64,
        _limit: usize,
    ) -> Result<impl ExactSizeIterator<Item = IndexOutboxChange>> {
        Ok(std::iter::empty())
    }

    fn delete_acknowledged_through(&self, _agent_id: &str, _through_change_seq: i64) -> Result<()> {
        Ok(())
    }
}

impl RebuildSources for MigrationSources<'_> {
    fn start(&self, _agent_id: &str) -> Result<RebuildStart> {
        Ok(RebuildStart {
            generation: "v3-migration-gen".into(),
            runtime_high_watermark: 0,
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
        let matching: Vec<_> = self
            .documents
            .iter()
            .filter(|doc| doc.source_kind == page.source_kind)
            .filter(|doc| {
                if page.document_offset > 0 {
                    doc.source_ref.as_str() >= page.cursor
                } else {
                    doc.source_ref.as_str() > page.cursor
                }
            })
            .take(page.limit)
            .cloned()
            .collect();
        Ok(matching
            .into_iter()
            .map(|doc| RebuildSourceRecord {
                cursor: doc.source_ref.clone(),
                documents: vec![doc],
                document_offset: 0,
                total_documents: 1,
            })
            .collect())
    }
}

impl MaintenanceSources for MigrationSources<'_> {
    fn agent_id(&self) -> &str {
        MIGRATION_AGENT
    }

    fn indexes_dir(&self) -> &Path {
        self.indexes_dir
    }

    fn open_outbox(&self) -> Result<Option<impl IndexOutbox>> {
        Ok(Some(self))
    }

    fn prepare_pending_source(&self, _source: &PendingSource) -> Result<PreparedPendingSource> {
        Ok(PreparedPendingSource::Ignore)
    }
}

fn make_doc(
    source_kind: &str,
    source_ref: &str,
    title: &str,
    body: &str,
    updated_at: DateTime<Utc>,
) -> MemoryDocument {
    MemoryDocument {
        source_ref: source_ref.into(),
        source_kind: source_kind.into(),
        scope_kind: "agent".into(),
        workspace_id: None,
        agent_id: "default".into(),
        source_path: None,
        title: title.into(),
        sanitized_excerpt: excerpt(body),
        body: body.into(),
        metadata: Value::Null,
        updated_at,
    }
}

fn seed_legacy_v2_database(index_dir: &Path) -> Result<()> {
    let index_path = index_dir.join(INDEX_FILENAME);
    let conn = Connection::open(&index_path)?;
    conn.execute_batch(
        r#"
        CREATE TABLE memory_documents (
            document_key TEXT PRIMARY KEY,
            source_ref TEXT NOT NULL,
            source_kind TEXT NOT NULL,
            scope_kind TEXT NOT NULL,
            workspace_id TEXT,
            agent_id TEXT NOT NULL,
            source_path TEXT,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            sanitized_excerpt TEXT NOT NULL,
            metadata_json TEXT NOT NULL,
            content_hash TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE VIRTUAL TABLE memory_documents_fts
        USING fts5(document_key UNINDEXED, title, body, sanitized_excerpt, tokenize='unicode61');
        CREATE TABLE memory_documents_fts_rows (
            document_key TEXT PRIMARY KEY,
            fts_rowid INTEGER NOT NULL UNIQUE
        );
        CREATE TABLE memory_index_pending_sources (
            document_key TEXT PRIMARY KEY,
            source_ref TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            source_kind TEXT NOT NULL,
            source_id TEXT NOT NULL,
            operation TEXT NOT NULL,
            source_updated_at TEXT,
            reason TEXT,
            enqueued_at TEXT NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            revision INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE memory_index_source_state (
            document_key TEXT PRIMARY KEY,
            source_ref TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            source_kind TEXT NOT NULL,
            source_id TEXT NOT NULL,
            source_updated_at TEXT,
            content_hash TEXT,
            indexed_at TEXT NOT NULL,
            index_schema_version INTEGER NOT NULL,
            projection_version INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE memory_index_meta (
            agent_id TEXT PRIMARY KEY,
            schema_version INTEGER NOT NULL,
            projection_version INTEGER NOT NULL,
            rebuilt_at TEXT,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE memory_index_checkpoints (
            agent_id TEXT NOT NULL,
            source_kind TEXT NOT NULL,
            cursor TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (agent_id, source_kind)
        );
        CREATE TABLE memory_index_cursors (
            runtime_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            cursor_kind TEXT NOT NULL,
            last_change_seq INTEGER NOT NULL,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (runtime_id, agent_id, cursor_kind)
        );
        CREATE TABLE memory_index_rebuild_jobs (
            agent_id TEXT PRIMARY KEY,
            generation TEXT NOT NULL,
            phase TEXT NOT NULL,
            source_kind_index INTEGER NOT NULL,
            source_cursor TEXT NOT NULL,
            source_offset INTEGER NOT NULL,
            runtime_high_watermark INTEGER NOT NULL,
            documents_processed INTEGER NOT NULL DEFAULT 0,
            started_at TEXT NOT NULL,
            last_progress_at TEXT NOT NULL
        );
        CREATE TABLE memory_index_rebuild_seen (
            agent_id TEXT NOT NULL,
            generation TEXT NOT NULL,
            document_key TEXT NOT NULL,
            PRIMARY KEY (agent_id, generation, document_key)
        );
        "#,
    )?;
    let now = Utc::now().to_rfc3339();
    // Seed 3 active v2 rows (with polluted "\n<cjk_bigrams>" stored in body)
    // and 2 retired tool execution rows.
    let v2_rows = [
        (
            "default:message:m1",
            "message:m1",
            "message",
            "m1",
            "中文消息一",
            "本地索引升级测试一\n本地 地索 索引 引升 升级 级测 测试 试一",
        ),
        (
            "default:message:m2",
            "message:m2",
            "message",
            "m2",
            "中文消息二",
            "本地索引升级测试二\n本地 地索 索引 引升 升级 级测 测试 试二",
        ),
        (
            "default:message:m3",
            "message:m3",
            "message",
            "m3",
            "中文消息三",
            "本地索引升级测试三\n本地 地索 索引 引升 升级 级测 测试 试三",
        ),
        (
            "default:tool_execution:old-rcpt:cmd",
            "tool_execution:old-rcpt:cmd",
            TOOL_COMMAND_RECEIPT_KIND,
            "old-rcpt",
            "legacy receipt",
            "legacy receipt command body",
        ),
        (
            "default:tool_execution:old-out:output",
            "tool_execution:old-out:output",
            TOOL_EXECUTION_OUTPUT_KIND,
            "old-out",
            "legacy output",
            "legacy execution output body",
        ),
    ];
    for (doc_key, source_ref, source_kind, source_id, title, body) in v2_rows {
        conn.execute(
            "INSERT INTO memory_documents (
                document_key, source_ref, source_kind, scope_kind, workspace_id, agent_id,
                source_path, title, body, sanitized_excerpt, metadata_json, content_hash, updated_at
             ) VALUES (?1, ?2, ?3, 'agent', NULL, 'default', NULL, ?4, ?5, ?4, 'null', 'v2-hash', ?6)",
            params![doc_key, source_ref, source_kind, title, body, now],
        )?;
        conn.execute(
            "INSERT INTO memory_documents_fts (document_key, title, body, sanitized_excerpt)
             VALUES (?1, ?2, ?3, ?4)",
            params![doc_key, title, body, title],
        )?;
        conn.execute(
            "INSERT INTO memory_documents_fts_rows (document_key, fts_rowid) VALUES (?1, ?2)",
            params![doc_key, conn.last_insert_rowid()],
        )?;
        conn.execute(
            "INSERT INTO memory_index_source_state (
                document_key, source_ref, agent_id, source_kind, source_id, source_updated_at,
                content_hash, indexed_at, index_schema_version, projection_version
             ) VALUES (?1, ?2, 'default', ?3, ?4, ?5, 'v2-hash', ?5, 2, 1)",
            params![doc_key, source_ref, source_kind, source_id, now],
        )?;
    }
    conn.execute(
        "INSERT INTO memory_index_meta (agent_id, schema_version, projection_version, rebuilt_at, updated_at)
         VALUES ('default', 2, 1, ?1, ?1)",
        [&now],
    )?;
    for source_kind in active_backfill_source_kinds() {
        conn.execute(
            "INSERT INTO memory_index_checkpoints (agent_id, source_kind, cursor, updated_at)
             VALUES ('default', ?1, ?2, ?3)",
            params![source_kind, MEMORY_INDEX_BACKFILL_CURSOR, now],
        )?;
    }
    Ok(())
}

#[test]
fn schema_v2_migration_triggers_resumable_rebuild_nonblocking_search_and_cleans_legacy_rows(
) -> Result<()> {
    let dir = tempdir()?;
    seed_legacy_v2_database(dir.path())?;

    // Opening the legacy v2 database upgrades the FTS5 table to Schema v3 and
    // enqueues a durable rebuild intent for existing agents.
    let mut index = IndexStore::open_in(dir.path(), WriterMetrics::default())?;
    assert!(index.table_has_column("memory_documents_fts", "body_clean")?);
    assert!(index.table_has_column("memory_documents_fts", "cjk_grams")?);
    assert!(!index.table_has_column("memory_documents_fts", "sanitized_excerpt")?);

    let intents = index.rebuild_intents_for_agent(MIGRATION_AGENT)?;
    assert_eq!(intents.len(), 1);
    assert!(!index.has_backfill_checkpoints_for_agent(MIGRATION_AGENT)?);
    assert!(index.has_stale_source_states_for_agent(MIGRATION_AGENT)?);

    let now = Utc::now();
    let sources = MigrationSources {
        indexes_dir: dir.path(),
        documents: vec![
            make_doc(
                "message",
                "message:m1",
                "中文消息一",
                "本地索引升级测试一",
                now,
            ),
            make_doc(
                "message",
                "message:m2",
                "中文消息二",
                "本地索引升级测试二",
                now,
            ),
            make_doc(
                "message",
                "message:m3",
                "中文消息三",
                "本地索引升级测试三",
                now,
            ),
        ],
    };

    // Advance one bounded slice so RebuildJob is mid-flight.
    let mut consumption = OutboxConsumption::default();
    index.refresh_bounded(&sources, None, 1, &mut consumption)?;
    let mid_job = index
        .rebuild_job(MIGRATION_AGENT)?
        .expect("rebuild job should be active after first bounded slice");
    assert_eq!(mid_job.phase, MEMORY_INDEX_REBUILD_PHASE_SCAN);
    assert_eq!(mid_job.documents_processed, 1);

    let mid_status = index
        .read_maintenance_status(MIGRATION_AGENT, &|| false)?
        .into_search_status(true, None, false, 0);
    assert_eq!(mid_status.freshness, "stale");
    assert_eq!(
        mid_status.rebuild_phase.as_deref(),
        Some(MEMORY_INDEX_REBUILD_PHASE_SCAN)
    );
    assert_eq!(mid_status.rebuild_documents_processed, Some(1));
    assert!(mid_status
        .stale_reasons
        .iter()
        .any(|reason| reason == "rebuild_in_progress"));

    // Read-only MemorySearch must neither error nor block while a writer turn
    // is held mid-rebuild.
    let writer_turn = index.write_turn_until(
        MemoryIndexWriteClass::Maintenance,
        "test.rebuild_in_progress",
        Instant::now() + MEMORY_INDEX_TRANSACTION_DEADLINE,
    )?;
    let reader_dir = dir.path().to_path_buf();
    let (tx, rx) = mpsc::channel();
    let reader_thread = thread::spawn(move || {
        let result =
            IndexStore::open_reader_in(&reader_dir, WriterMetrics::default()).and_then(|reader| {
                reader.search(
                    "本地索引升级",
                    10,
                    &[MIGRATION_AGENT.to_string()],
                    &[],
                    None,
                    true,
                )
            });
        tx.send(result).expect("send search result");
    });
    let mid_results = rx.recv_timeout(Duration::from_secs(1))??;
    reader_thread.join().expect("reader thread panicked");
    drop(writer_turn);
    assert_eq!(mid_results.len(), 1);
    assert_eq!(mid_results[0].source_ref, "message:m1");

    // Simulate process restart and verify resumable continuation from the
    // persisted RebuildJob cursor without re-triggering v2->v3 reset.
    drop(index);
    let mut index = IndexStore::open_in(dir.path(), WriterMetrics::default())?;
    let resumed_job = index
        .rebuild_job(MIGRATION_AGENT)?
        .expect("rebuild job must persist across reopen");
    assert_eq!(resumed_job.generation, mid_job.generation);
    assert_eq!(resumed_job.source_cursor, mid_job.source_cursor);

    for _ in 0..64 {
        index.refresh_bounded(&sources, None, 1, &mut consumption)?;
        if index.rebuild_job(MIGRATION_AGENT)?.is_none() {
            break;
        }
    }
    assert!(index.rebuild_job(MIGRATION_AGENT)?.is_none());

    // Verify Schema v3 metadata, physical cleanup of retired tool rows, and
    // clean UTF-8 original text in memory_documents.body.
    let schema_version: i64 = index.connection.query_row(
        "SELECT schema_version FROM memory_index_meta WHERE agent_id = ?1",
        [MIGRATION_AGENT],
        |row| row.get(0),
    )?;
    assert_eq!(schema_version, MEMORY_INDEX_DOCUMENT_SCHEMA_VERSION);
    assert!(index.has_current_source_state_for_agent(MIGRATION_AGENT)?);

    for retired_kind in [TOOL_COMMAND_RECEIPT_KIND, TOOL_EXECUTION_OUTPUT_KIND] {
        let count: i64 = index.connection.query_row(
            "SELECT COUNT(*) FROM memory_documents WHERE source_kind = ?1",
            [retired_kind],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0, "retired {retired_kind} row must be pruned");
        let state_count: i64 = index.connection.query_row(
            "SELECT COUNT(*) FROM memory_index_source_state WHERE source_kind = ?1",
            [retired_kind],
            |row| row.get(0),
        )?;
        assert_eq!(
            state_count, 0,
            "retired {retired_kind} source state must be pruned"
        );
    }

    for (source_ref, expected_body) in [
        ("message:m1", "本地索引升级测试一"),
        ("message:m2", "本地索引升级测试二"),
        ("message:m3", "本地索引升级测试三"),
    ] {
        let stored_body: String = index.connection.query_row(
            "SELECT body FROM memory_documents WHERE source_ref = ?1",
            [source_ref],
            |row| row.get(0),
        )?;
        assert_eq!(
            stored_body, expected_body,
            "memory_documents.body must store only clean original UTF-8 text"
        );
    }

    let final_results = index.search(
        "本地索引升级",
        10,
        &[MIGRATION_AGENT.to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(final_results.len(), 3);
    assert!(final_results
        .iter()
        .all(|item| !item.snippet.contains("本地 地索")));
    Ok(())
}

#[test]
fn long_document_late_match_returns_clean_snippet_around_hit() -> Result<()> {
    let dir = tempdir()?;
    let index = IndexStore::open_in(dir.path(), WriterMetrics::default())?;
    let now = Utc::now();

    // 1. Long English document with hit after word 550.
    let english_prefix = (0..560)
        .map(|i| format!("fillerword{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let english_body = format!(
        "{english_prefix} critical_tail_anchor explains the schema v3 migration recovery path cleanly"
    );
    index.upsert_document(&make_doc(
        "message",
        "message:long-en",
        "Long English Note",
        &english_body,
        now,
    ))?;

    let en_results = index.search(
        "critical_tail_anchor",
        5,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(en_results.len(), 1);
    assert!(
        en_results[0].snippet.contains("[critical_tail_anchor]"),
        "expected highlighted late hit snippet, got: {}",
        en_results[0].snippet
    );
    assert!(
        en_results[0].snippet.contains("schema v3 migration"),
        "expected context around late hit, got: {}",
        en_results[0].snippet
    );
    assert!(
        !en_results[0].snippet.contains("fillerword0"),
        "snippet must come from late match window, not the first 48 words: {}",
        en_results[0].snippet
    );

    // 2. Long Chinese document with literal `[checkbox]` brackets early on and
    //    target phrase after char 550.
    let cjk_prefix = format!(
        "- [completed] {}",
        "这是一段用于占位的中文背景说明内容。".repeat(36)
    );
    let cjk_body = format!(
        "{cjk_prefix}在文档后半段我们详细记录了上下文优化方案的核心权衡与回滚策略。{}",
        "后续补充记录内容。".repeat(20)
    );
    index.upsert_document(&make_doc(
        "message",
        "message:long-cjk",
        "长中文记录",
        &cjk_body,
        now,
    ))?;

    let cjk_results = index.search(
        "上下文优化方案",
        5,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(cjk_results.len(), 1);
    assert!(
        cjk_results[0].snippet.contains("上下文优化方案"),
        "expected clean Unicode window around CJK hit, got: {}",
        cjk_results[0].snippet
    );
    assert!(
        cjk_results[0].snippet.chars().count() <= SEARCH_SNIPPET_FALLBACK_MAX_CHARS,
        "fallback snippet exceeded 240 chars: {} chars",
        cjk_results[0].snippet.chars().count()
    );
    assert!(
        !cjk_results[0].snippet.contains("上下 下文"),
        "snippet must never leak CJK bigrams: {}",
        cjk_results[0].snippet
    );

    // 3. Title-only hit falls back to clean opening body excerpt.
    index.upsert_document(&make_doc(
        "message",
        "message:title-only",
        "独特标题命中词",
        "正文开头干净摘要，完全不包含标题中的查询字眼。",
        now,
    ))?;
    let title_results = index.search(
        "独特标题命中词",
        5,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(title_results.len(), 1);
    assert!(title_results[0].snippet.contains("正文开头干净摘要"));
    assert!(!title_results[0].snippet.contains("正文 文开"));

    // 4. sanitized_excerpt is no longer indexed into FTS5 (no double weighting).
    let mut excerpt_only_doc = make_doc(
        "message",
        "message:excerpt-only",
        "plain title",
        "plain body without sentinel",
        now,
    );
    excerpt_only_doc.sanitized_excerpt = "only_in_sanitized_excerpt_sentinel".into();
    index.upsert_document(&excerpt_only_doc)?;
    let excerpt_results = index.search(
        "only_in_sanitized_excerpt_sentinel",
        5,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert!(
        excerpt_results.is_empty(),
        "sanitized_excerpt must not be indexed into FTS5"
    );
    Ok(())
}

#[test]
fn query_normalization_and_two_phase_cjk_search_prefer_phase_a_and_hits() -> Result<()> {
    // Verify query term extraction rules:
    // - Drops unsplit CJK runs of length >= 3
    // - Keeps overlapping CJK bigrams and single-char CJK segments
    // - Deduplicates in first-occurrence order and caps at 16 terms
    assert_eq!(
        extract_query_terms("上下文优化方案"),
        vec!["上下", "下文", "文优", "优化", "化方", "方案"]
    );
    assert_eq!(
        extract_query_terms("上下文 优化方案"),
        vec!["上下", "下文", "优化", "化方", "方案"]
    );
    assert_eq!(
        extract_query_terms("第1版 升级FTS5索引 fts5"),
        vec!["第", "1", "版", "升级", "FTS5", "索引"]
    );
    let many_terms = (0..30)
        .map(|i| format!("term{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        extract_query_terms(&many_terms).len(),
        SEARCH_QUERY_MAX_TERMS
    );
    assert!(extract_query_terms("   !!! ---   ").is_empty());

    let dir = tempdir()?;
    let index = IndexStore::open_in(dir.path(), WriterMetrics::default())?;
    let now = Utc::now();

    // Embedded continuous Chinese phrase: Phase A AND hits only because the
    // unsplit >=3 char raw string is dropped from the query terms.
    index.upsert_document(&make_doc(
        "message",
        "message:cjk-exact-span",
        "实现记录",
        "这里完整讨论了上下文优化方案的落地细节与验证步骤。",
        now,
    ))?;
    // Separated by "的": matches all bigrams of "上下文 优化方案" in Phase A AND,
    // and 5/6 bigrams of "上下文优化方案" in Phase B OR.
    index.upsert_document(&make_doc(
        "message",
        "message:cjk-with-de",
        "设计备忘",
        "本次评审确定了上下文的优化方案以及相关指标。",
        now,
    ))?;
    // Partial match on only one bigram ("方案"): Phase B OR only.
    index.upsert_document(&make_doc(
        "message",
        "message:cjk-partial",
        "其他方案",
        "这里只提到了一个部署方案。",
        now,
    ))?;

    // Continuous phrase query: exact-span doc hits Phase A AND (weight 1.0),
    // ranking strictly ahead of Phase B OR partial hits (weight 0.75).
    let phrase_results = index.search(
        "上下文优化方案",
        10,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(phrase_results.len(), 3);
    assert_eq!(phrase_results[0].source_ref, "message:cjk-exact-span");
    assert_eq!(phrase_results[1].source_ref, "message:cjk-with-de");
    assert_eq!(phrase_results[2].source_ref, "message:cjk-partial");
    assert!(phrase_results[0].score > phrase_results[1].score);
    assert!(phrase_results[1].score > phrase_results[2].score);

    // Space-separated Chinese phrase query: "上下文的优化方案" hits Phase A AND
    // alongside "上下文优化方案" and both rank strictly above single-bigram OR hit.
    let split_results = index.search(
        "上下文 优化方案",
        10,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(split_results.len(), 3);
    assert_eq!(split_results[2].source_ref, "message:cjk-partial");
    assert!(split_results[0].score > split_results[2].score);
    assert!(split_results[1].score > split_results[2].score);

    // When Phase A already fills `limit`, Phase B OR-only docs are not returned.
    let limited = index.search(
        "上下文 优化方案",
        2,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(limited.len(), 2);
    assert!(limited
        .iter()
        .all(|item| item.source_ref != "message:cjk-partial"));

    // Mixed glued CJK + ASCII identifier query ("升级FTS5索引" and "FTS5 索引").
    index.upsert_document(&make_doc(
        "message",
        "message:mixed-fts5",
        "索引变更",
        "今天完成升级FTS5索引并开启平滑迁移。",
        now,
    ))?;
    let glued_results =
        index.search("升级FTS5索引", 5, &["default".to_string()], &[], None, true)?;
    assert_eq!(glued_results.len(), 1);
    assert_eq!(glued_results[0].source_ref, "message:mixed-fts5");

    let mixed_results = index.search("FTS5 索引", 5, &["default".to_string()], &[], None, true)?;
    assert_eq!(mixed_results.len(), 1);
    assert_eq!(mixed_results[0].source_ref, "message:mixed-fts5");
    Ok(())
}

#[test]
fn concurrent_live_writes_during_v3_rebuild_survive_prune_and_stay_searchable() -> Result<()> {
    let dir = tempdir()?;
    seed_legacy_v2_database(dir.path())?;
    let mut index = IndexStore::open_in(dir.path(), WriterMetrics::default())?;
    let now = Utc::now();
    let sources = MigrationSources {
        indexes_dir: dir.path(),
        documents: vec![
            make_doc(
                "message",
                "message:m1",
                "中文消息一",
                "本地索引升级测试一",
                now,
            ),
            make_doc(
                "message",
                "message:m2",
                "中文消息二",
                "本地索引升级测试二",
                now,
            ),
            make_doc(
                "message",
                "message:m3",
                "中文消息三",
                "本地索引升级测试三",
                now,
            ),
        ],
    };

    // Start rebuild and advance one slice so the job is active in `scan`.
    let mut consumption = OutboxConsumption::default();
    index.refresh_bounded(&sources, None, 1, &mut consumption)?;
    assert!(index.rebuild_job(MIGRATION_AGENT)?.is_some());

    // Simulate direct concurrent writes that bypass `refresh_bounded`:
    // 1. `repair_markdown_sources` (`upsert_document`) writing `agent_memory:self`
    //    after scan already passed the `agent_memory_markdown` source kind.
    let live_markdown = make_doc(
        "agent_memory_markdown",
        "agent_memory:self",
        "Agent self memory",
        "concurrent_live_markdown_sentinel written during active rebuild",
        now,
    );
    index.upsert_document(&live_markdown)?;

    // 2. `apply_outbox_change` (as invoked by `ensure_memory_index_current` /
    //    `refresh_sources`) writing a new message while rebuild is active.
    let live_outbox_doc = make_doc(
        "message",
        "message:live-outbox-99",
        "Live outbox message",
        "concurrent_live_outbox_sentinel arrived during active rebuild",
        now,
    );
    let live_pending = PendingSource {
        document_key: document_key(&live_outbox_doc),
        source_ref: live_outbox_doc.source_ref.clone(),
        source_kind: live_outbox_doc.source_kind.clone(),
        source_id: "live-outbox-99".into(),
        operation: "upsert".into(),
    };
    index.apply_outbox_change(
        MIGRATION_RUNTIME_ID,
        MIGRATION_AGENT,
        &live_pending,
        &PreparedPendingSource::Upsert(live_outbox_doc),
        42,
    )?;

    // Drive rebuild through prune and finalize.
    for _ in 0..64 {
        index.refresh_bounded(&sources, None, 1, &mut consumption)?;
        if index.rebuild_job(MIGRATION_AGENT)?.is_none() {
            break;
        }
    }
    assert!(index.rebuild_job(MIGRATION_AGENT)?.is_none());

    // Both concurrent live writes must survive prune and remain searchable,
    // while retired legacy tool rows are still physically pruned.
    let md_hits = index.search(
        "concurrent_live_markdown_sentinel",
        5,
        &[MIGRATION_AGENT.to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(md_hits.len(), 1);
    assert_eq!(md_hits[0].source_ref, "agent_memory:self");

    let outbox_hits = index.search(
        "concurrent_live_outbox_sentinel",
        5,
        &[MIGRATION_AGENT.to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(outbox_hits.len(), 1);
    assert_eq!(outbox_hits[0].source_ref, "message:live-outbox-99");
    assert_eq!(
        index.cursor(
            MIGRATION_RUNTIME_ID,
            MIGRATION_AGENT,
            MEMORY_INDEX_OUTBOX_CURSOR
        )?,
        42
    );

    let retired_count: i64 = index.connection.query_row(
        "SELECT COUNT(*) FROM memory_documents WHERE source_kind IN (?1, ?2)",
        params![TOOL_COMMAND_RECEIPT_KIND, TOOL_EXECUTION_OUTPUT_KIND],
        |row| row.get(0),
    )?;
    assert_eq!(retired_count, 0);
    Ok(())
}

#[test]
fn future_schema_version_is_rejected_and_literal_sentinel_chars_do_not_corrupt_snippets(
) -> Result<()> {
    let dir = tempdir()?;
    let index = IndexStore::open_in(dir.path(), WriterMetrics::default())?;
    let now = Utc::now();

    // Literal private-use sentinel characters in body must not trick snippet
    // detection when the match occurs only in `cjk_grams`.
    let body_with_sentinel = format!(
        "{}\u{E000}literal\u{E001} {}",
        "前导占位中文文本。".repeat(30),
        "这里包含真正的目标关键词组合用于测试窗口截取。"
    );
    index.upsert_document(&make_doc(
        "message",
        "message:literal-sentinel",
        "哨兵字符测试",
        &body_with_sentinel,
        now,
    ))?;
    let hits = index.search(
        "目标关键词组合",
        5,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(hits.len(), 1);
    assert!(
        hits[0].snippet.contains("目标关键词组合"),
        "expected fallback window around real CJK match, got: {}",
        hits[0].snippet
    );
    assert!(!hits[0].snippet.contains("[literal]"));

    // Simulate a database written by a newer schema version (> 3) and verify
    // reopening fails closed instead of downgrading.
    index.connection.execute(
        "INSERT OR REPLACE INTO memory_index_meta (
            agent_id, schema_version, projection_version, rebuilt_at, updated_at
         ) VALUES ('default', 99, 1, ?1, ?1)",
        [now.to_rfc3339()],
    )?;
    drop(index);

    let err = match IndexStore::open_in(dir.path(), WriterMetrics::default()) {
        Ok(_) => anyhow::bail!("future schema version must be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("newer than supported version"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn weighted_reranking_prioritizes_source_weight_and_recency_decay() -> Result<()> {
    // Verify locked weighting constants and recency decay formula.
    assert_eq!(source_weight_for_kind("agent_memory_markdown"), 1.35);
    assert_eq!(source_weight_for_kind("work_item"), 1.15);
    assert_eq!(source_weight_for_kind("brief"), 1.15);
    assert_eq!(source_weight_for_kind("context_episode"), 1.15);
    assert_eq!(source_weight_for_kind("message"), 1.00);
    assert_eq!(source_weight_for_kind("task"), 1.00);

    let now = Utc::now();
    assert!((recency_decay_for_timestamp(None, now) - 1.0).abs() < 1e-12);
    assert!(
        (recency_decay_for_timestamp(DateTime::<Utc>::from_timestamp(0, 0), now) - 1.0).abs()
            < 1e-12
    );
    assert!((recency_decay_for_timestamp(Some(now), now) - 1.0).abs() < 1e-9);
    let thirty_days_ago = now - ChronoDuration::days(30);
    let expected_30d = 1.0 / (1.0 + 0.05 * (1.0_f64 + 30.0).ln());
    assert!((recency_decay_for_timestamp(Some(thirty_days_ago), now) - expected_30d).abs() < 1e-6);

    let dir = tempdir()?;
    let index = IndexStore::open_in(dir.path(), WriterMetrics::default())?;
    let body = "identical ranking_signal_token calibration text for scoring comparison";

    // Identical content & identical term frequency; only source_kind and
    // updated_at vary.
    index.upsert_document(&make_doc(
        "agent_memory_markdown",
        "agent_memory:self",
        "Ranking calibration",
        body,
        now,
    ))?;
    index.upsert_document(&make_doc(
        "work_item",
        "work_item:wi-1",
        "Ranking calibration",
        body,
        now,
    ))?;
    index.upsert_document(&make_doc(
        "message",
        "message:fresh",
        "Ranking calibration",
        body,
        now,
    ))?;
    index.upsert_document(&make_doc(
        "message",
        "message:stale",
        "Ranking calibration",
        body,
        now - ChronoDuration::days(180),
    ))?;
    // Add an unrelated filler doc so IDF of `ranking_signal_token` is strongly
    // positive rather than clamped to epsilon.
    for idx in 0..5 {
        index.upsert_document(&make_doc(
            "message",
            &format!("message:noise-{idx}"),
            "Unrelated document",
            "completely unrelated filler content for corpus idf stability",
            now,
        ))?;
    }

    let results = index.search(
        "ranking_signal_token",
        10,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    let refs: Vec<&str> = results.iter().map(|r| r.source_ref.as_str()).collect();
    assert_eq!(
        refs,
        vec![
            "agent_memory:self",
            "work_item:wi-1",
            "message:fresh",
            "message:stale",
        ]
    );
    assert!(results[0].score > results[1].score);
    assert!(results[1].score > results[2].score);
    assert!(results[2].score > results[3].score);
    assert!(results[3].score > 0.0);

    // Repeated searches separated by wall-clock time must return bit-for-bit
    // identical scores for an unchanged index snapshot.
    thread::sleep(Duration::from_millis(20));
    let repeated = index.search(
        "ranking_signal_token",
        10,
        &["default".to_string()],
        &[],
        None,
        true,
    )?;
    assert_eq!(repeated.len(), results.len());
    for (first, second) in results.iter().zip(repeated.iter()) {
        assert_eq!(first.source_ref, second.source_ref);
        assert_eq!(first.score.to_bits(), second.score.to_bits());
    }
    Ok(())
}
