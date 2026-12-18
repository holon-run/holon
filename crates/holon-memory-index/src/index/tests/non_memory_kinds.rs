use super::test_support::{maintenance_test_documents, maintenance_test_job};
use super::*;
use tempfile::tempdir;

const SENTINEL: &str = "nonmemorykindsentinel";

fn document(kind: &str, source_ref: &str) -> MemoryDocument {
    MemoryDocument {
        source_ref: source_ref.into(),
        source_kind: kind.into(),
        scope_kind: "agent".into(),
        workspace_id: None,
        agent_id: "default".into(),
        source_path: None,
        title: SENTINEL.into(),
        body: SENTINEL.into(),
        sanitized_excerpt: SENTINEL.into(),
        metadata: Value::Null,
        updated_at: Utc::now(),
    }
}

/// Rows an older runtime wrote for registry entries and tool executions.
fn legacy_rows() -> [(&'static str, &'static str); 3] {
    [
        (
            REGISTRY_WORKSPACE_PROFILE_KIND,
            "workspace_profile:ws-legacy",
        ),
        (
            TOOL_COMMAND_RECEIPT_KIND,
            "tool_execution:legacy-receipt:batch_item:2:cmd",
        ),
        (
            TOOL_EXECUTION_OUTPUT_KIND,
            "tool_execution:legacy-output:output",
        ),
    ]
}

#[test]
fn non_memory_rows_are_never_searched_or_read() -> Result<()> {
    let directory = tempdir()?;
    let index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    index.upsert_document(&document("message", "message:kept"))?;
    for (kind, source_ref) in legacy_rows() {
        index.upsert_document(&document(kind, source_ref))?;
    }
    let agents = ["default".to_string()];

    // Legacy rows lose to neither ranking nor a caller's explicit kind filter.
    let results = index.search(SENTINEL, 10, &agents, &[], None, true)?;
    assert_eq!(
        results
            .iter()
            .map(|result| result.source_ref.as_str())
            .collect::<Vec<_>>(),
        ["message:kept"]
    );
    for (kind, source_ref) in legacy_rows() {
        let requested = [kind.to_string()];
        assert!(
            index
                .search(SENTINEL, 10, &agents, &requested, None, true)?
                .is_empty(),
            "{source_ref} must not be searchable"
        );
        assert!(
            index.get(source_ref, 100, "default", None)?.is_none(),
            "{source_ref} must not be readable through the index"
        );
    }
    Ok(())
}

#[test]
fn non_memory_source_states_are_never_refreshed_or_required() -> Result<()> {
    let directory = tempdir()?;
    let index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    for (kind, source_ref) in legacy_rows() {
        index.upsert_document(&document(kind, source_ref))?;
    }
    // Legacy rows keep whatever projection version the older runtime wrote.
    index.connection.execute(
        "UPDATE memory_index_source_state SET projection_version = -1",
        [],
    )?;
    assert!(!index.has_stale_source_states_for_agent("default")?);
    assert!(index
        .stale_source_states_for_agent_with_limit("default", 10)?
        .is_empty());

    // A memory row in the same state is still refreshed.
    let message = document("message", "message:stale");
    index.upsert_document(&message)?;
    index.connection.execute(
        "UPDATE memory_index_source_state SET projection_version = -1 WHERE document_key = ?1",
        [&document_key(&message).as_str()],
    )?;
    assert!(index.has_stale_source_states_for_agent("default")?);
    let stale = index.stale_source_states_for_agent_with_limit("default", 10)?;
    assert_eq!(
        stale
            .iter()
            .map(|source| source.document_key.as_str())
            .collect::<Vec<_>>(),
        [document_key(&message).as_str()]
    );

    // A full backfill is complete without a checkpoint for the retired slot,
    // while the slot keeps its ordinal for an in-flight rebuild job.
    for source_kind in active_backfill_source_kinds() {
        index.connection.execute(
            "INSERT INTO memory_index_checkpoints (agent_id, source_kind, cursor, updated_at)
             VALUES ('default', ?1, ?2, ?3)",
            params![
                source_kind,
                MEMORY_INDEX_BACKFILL_CURSOR,
                Utc::now().to_rfc3339()
            ],
        )?;
    }
    assert!(index.has_backfill_checkpoints_for_agent("default")?);
    assert_eq!(
        all_backfill_source_kinds().last().copied(),
        Some(TOOL_COMMAND_RECEIPT_KIND)
    );
    Ok(())
}

#[test]
fn only_registry_and_tool_execution_kinds_are_non_memory() -> Result<()> {
    assert!(is_non_memory_source_kind(REGISTRY_WORKSPACE_PROFILE_KIND));
    for kind in TOOL_EXECUTION_SOURCE_KINDS {
        assert!(is_non_memory_source_kind(kind), "{kind}");
    }
    for kind in [
        "agent_memory_markdown",
        "message",
        "brief",
        "context_episode",
        "work_item",
        "task",
    ] {
        assert!(!is_non_memory_source_kind(kind), "{kind}");
    }
    Ok(())
}

#[test]
fn rebuild_prune_removes_non_memory_rows_and_their_source_state() -> Result<()> {
    let directory = tempdir()?;
    let mut index = IndexStore::open_in(directory.path(), WriterMetrics::default())?;
    let kept = maintenance_test_documents(&index, "default", 2)?;
    let mut pruned = Vec::new();
    for (kind, source_ref) in legacy_rows() {
        let document = document(kind, source_ref);
        index.upsert_document(&document)?;
        pruned.push(document_key(&document));
    }
    let job = maintenance_test_job(&index, "default", MEMORY_INDEX_REBUILD_PHASE_PRUNE)?;
    for key in &kept {
        index.connection.execute(
            "INSERT INTO memory_index_rebuild_seen VALUES (?1, ?2, ?3)",
            params![job.agent_id, job.generation, key],
        )?;
    }
    for _ in 0..16 {
        // Each slice resumes from the persisted cursor, as the maintenance loop does.
        let job = index.rebuild_job("default")?.unwrap();
        let progressed = index.prune_rebuild_slice(&job, 2)?;
        if index.rebuild_job("default")?.unwrap().phase == MEMORY_INDEX_REBUILD_PHASE_FINALIZE {
            break;
        }
        assert!(progressed > 0);
    }
    assert_eq!(
        index.rebuild_job("default")?.unwrap().phase,
        MEMORY_INDEX_REBUILD_PHASE_FINALIZE
    );
    for table in [
        "memory_documents",
        "memory_documents_fts",
        "memory_documents_fts_rows",
        "memory_index_source_state",
    ] {
        for key in &pruned {
            let count: usize = index.connection.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE document_key = ?1"),
                [key],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0, "{table} retains pruned row {key}");
        }
        for key in &kept {
            let count: usize = index.connection.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE document_key = ?1"),
                [key],
                |row| row.get(0),
            )?;
            assert!(count > 0, "{table} lost scanned row {key}");
        }
    }
    assert!(index
        .search(SENTINEL, 10, &["default".to_string()], &[], None, true)?
        .is_empty());
    Ok(())
}
