use super::*;
use crate::{agent_template::ensure_agent_home_layout, types::AgentState};
use tempfile::{tempdir, TempDir};

fn fixture() -> (TempDir, AppStorage, PathBuf) {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    let path = dir.path().join("memory");
    (dir, storage, path)
}

#[test]
fn long_curated_memory_returns_tail_not_whole_file() -> Result<()> {
    let (_dir, storage, path) = fixture();
    let sections = (0..50)
        .map(|i| format!("## Group {i}\n{}\n", "item ".repeat(390)))
        .collect::<String>();
    for before in [
        sections,
        "例".repeat(97_501),
        format!("## 单一标题\n{}", "text ".repeat(19_501)),
    ] {
        let text = format!("{before}\nuniquetailneedle\n");
        assert!(text.chars().count() >= 97_500);
        fs::write(path.join("self.md"), &text)?;
        rebuild_memory_index(&storage, None)?;
        let hits = search_memory(&storage, "uniquetailneedle", 10, None, false)?;
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        assert!(hit.source_ref.starts_with("agent_memory:self:"));
        let got = get_memory(&storage, &hit.source_ref, None, None)?.unwrap();
        assert!(got.content.ends_with("uniquetailneedle\n"));
        assert!(got.content.chars().count() <= 4000);
        assert_eq!(got.metadata, hit.metadata);
        assert_eq!(got.metadata["end_line"], text.lines().count());
        assert!(got.metadata["start_line"].as_u64().unwrap() > 0);
        if !text.starts_with("## Group") {
            assert_eq!(got.metadata["part_index"], got.metadata["part_count"]);
            assert!(got.metadata["part_count"].as_u64().unwrap() > 24);
            let first = format!("{}:part_1", hit.source_ref.split(":part_").next().unwrap());
            let got = get_memory(&storage, &first, None, None)?.unwrap();
            assert_eq!(
                got.metadata["next_part_ref"],
                first.replace("part_1", "part_2")
            );
        }
        let whole = get_memory(&storage, "agent_memory:self", Some(12), None)?.unwrap();
        assert!(whole.truncated);
        assert_eq!(whole.content, text.chars().take(12).collect::<String>());
    }
    Ok(())
}

#[test]
fn live_refs_track_normalized_headings_and_reject_ambiguity() -> Result<()> {
    let (_dir, storage, dir) = fixture();
    let file = dir.join("release-channels.md");
    let pre = "# Title\npre\n````rust\n```\n    ````\n## ignored\n````\n~~~\n## ignored\n~~~\n```npm install```\n";
    fs::write(&file, format!("{pre}## 中文  标题\noriginal\n"))?;
    let docs = agent_memory_documents(&storage)?.documents;
    assert_eq!(docs.len(), 2);
    assert!(docs[0].source_ref.ends_with(":preamble"));
    assert_eq!(docs[0].metadata["start_line"], 2);
    let original = &docs[1].source_ref;
    let get = |key: &str| get_memory(&storage, key, None, None);
    assert!(get("agent_memory:Self")?.is_none());
    fs::write(&file, "## Other\nother\n## 中文\t标题\nedited")?;
    assert!(get(original)?.unwrap().content.ends_with("edited"));
    fs::write(&file, "## 中文 标题\ninserted\n## 中文  标题\noriginal\n")?;
    assert!(get(original)?.is_none());
    let duplicate = agent_memory_documents(&storage)?
        .documents
        .pop()
        .unwrap()
        .source_ref;
    assert!(get(&duplicate)?.unwrap().content.ends_with("original\n"));
    fs::write(&file, "## 中文 标题\noriginal\n## 中文 标题\noriginal\n")?;
    assert!(get(&duplicate)?.is_none());
    fs::write(&file, "## Renamed\noriginal\n")?;
    assert!(get(original)?.is_none());
    fs::remove_file(file)?;
    assert!(get(original)?.is_none());
    Ok(())
}

#[test]
fn discovery_skips_seeds_and_unsafe_files_and_reserves_legacy_slots() -> Result<()> {
    let (_dir, storage, dir) = fixture();
    fs::create_dir(dir.join("nested.md"))?;
    fs::write(dir.join("empty.md"), " \n")?;
    fs::write(dir.join("2026-01-log.md"), "date")?;
    fs::write(dir.join("Bad.md"), "bad")?;
    assert!(agent_memory_documents(&storage)?.documents.is_empty());
    for i in 0..33 {
        fs::write(dir.join(format!("a{i:02}.md")), "extra")?;
    }
    fs::write(dir.join("self.md"), "legacysentinel")?;
    fs::write(dir.join("operator.md"), "preferences")?;
    let docs = agent_memory_documents(&storage)?.documents;
    assert_eq!(docs.len(), 32);
    assert_eq!(docs.last().unwrap().metadata["topic"], "a29");
    assert_eq!(docs[1].metadata["topic"], "operator");
    rebuild_memory_index(&storage, None)?;
    let response = search_memory_query(&storage, "legacysentinel", 5, None, false)?;
    assert!(response.index_status.stale_reasons.is_empty());
    let result = &response.results[0];
    assert_eq!(result.metadata["quota_reason"], "topic_files");
    assert_eq!(
        get_memory(&storage, &result.source_ref, None, None)?
            .unwrap()
            .metadata["quota_truncated"],
        true
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn live_reads_and_scans_never_follow_symlinks() -> Result<()> {
    use std::os::unix::fs::symlink;
    let (home, storage, dir) = fixture();
    symlink(dir.join("self.md"), dir.join("link.md"))?;
    fs::write(dir.join("self.md"), "regular")?;
    assert_eq!(agent_memory_documents(&storage)?.documents.len(), 1);
    assert!(get_memory(&storage, "agent_memory:link", None, None)?.is_none());
    let moved = home.path().join("external");
    fs::rename(&dir, &moved)?;
    symlink(moved, dir)?;
    assert!(agent_memory_documents(&storage)?.documents.is_empty());
    assert!(get_memory(&storage, "agent_memory:self:body", None, None)?.is_none());
    Ok(())
}

#[test]
fn repair_and_resumable_rebuild_agree_across_layouts_and_io_errors() -> Result<()> {
    let (_dir, storage, path) = fixture();
    let file = path.join("general.md");
    let snapshot = || -> Result<Vec<(String, String)>> {
        let index = MemoryIndex::open(&storage)?;
        let mut stmt = index.store.test_connection().prepare(
            "SELECT source_ref, content_hash FROM memory_documents WHERE source_kind='agent_memory_markdown' ORDER BY source_ref"
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    fs::write(&file, "old text")?;
    rebuild_memory_index(&storage, None)?;
    let index = MemoryIndex::open(&storage)?;
    let mut legacy = agent_memory_documents(&storage)?.documents.pop().unwrap();
    legacy.source_ref = "agent_memory:general".into();
    index
        .store
        .delete_document("default", "agent_memory:general:body")?;
    index.store.upsert_document(&legacy)?;
    index.store.test_connection().execute(
        "UPDATE memory_index_source_state SET projection_version=1",
        [],
    )?;
    drop(index);
    assert_eq!(
        memory_index_agent_ids_needing_backfill(&storage, &["default".into()])?,
        ["default"]
    );
    let status = search_memory_query(&storage, "old", 5, None, false)?.index_status;
    assert!(status.stale_reasons.iter().any(|s| s == "stale_projection"));
    for text in [
        "updated".into(),
        "## H\nsection".into(),
        format!("## H\n{}", "文".repeat(9100)),
        "changed".into(),
    ] {
        fs::write(&file, text)?;
        refresh_memory_index_bounded(&storage, None, 1)?;
        let incremental = snapshot()?;
        assert!(!incremental.is_empty());
        assert!(incremental
            .iter()
            .all(|(key, _)| key.starts_with("agent_memory:general:")));
        request_memory_index_rebuild(&storage, None, "test")?;
        for _ in 0..50 {
            if refresh_memory_index_bounded(&storage, None, 1)?.freshness == "fresh" {
                break;
            }
        }
        assert_eq!(
            search_memory_query(&storage, "changed", 5, None, false)?
                .index_status
                .freshness,
            "fresh"
        );
        assert_eq!(snapshot()?, incremental);
    }
    let before = snapshot()?;
    fs::write(&file, [0xff])?;
    repair_memory_index_for_paths(&storage, &["memory/general.md".into()])?;
    assert!(memory_index_is_dirty(&storage));
    assert_eq!(snapshot()?, before);
    fs::write(path.join("next.md"), "stillsearchable")?;
    rebuild_memory_index(&storage, None)?;
    let rows = snapshot()?;
    assert!(before.iter().all(|row| rows.contains(row)));
    assert!(rows.iter().any(|(key, _)| key == "agent_memory:next:body"));
    assert!(memory_index_is_dirty(&storage));
    assert_eq!(
        search_memory_query(&storage, "stillsearchable", 5, None, false)?
            .results
            .len(),
        1
    );
    fs::write(&file, "recovered")?;
    rebuild_memory_index(&storage, None)?;
    assert!(!memory_index_is_dirty(&storage));
    assert!(!snapshot()?.contains(&before[0]));
    fs::remove_dir_all(&path)?;
    repair_memory_index_for_paths(&storage, &["memory".into()])?;
    assert!(snapshot()?.is_empty());
    Ok(())
}

#[test]
fn oversized_file_skips_scan_but_not_live_reads() -> Result<()> {
    let (_dir, storage, path) = fixture();
    fs::write(path.join("big.md"), "a".repeat(4 * 1024 * 1024 + 1))?;
    fs::write(path.join("small.md"), "stillindexed")?;
    let snapshot = agent_memory_documents(&storage)?;
    assert!(snapshot.failed_topics.is_empty());
    assert_eq!(snapshot.documents.len(), 1);
    assert_eq!(snapshot.documents[0].metadata["quota_reason"], "file_bytes");
    assert!(!memory_index_is_dirty(&storage));
    let live = get_memory(&storage, "agent_memory:big", Some(16), None)?.unwrap();
    assert!(live.content.starts_with("aaaaaaaa"));
    assert_eq!(live.metadata["quota_reason"], "file_bytes");
    Ok(())
}

#[test]
fn quotas_cap_parts_characters_and_directory_inspection() -> Result<()> {
    let (_dir, storage, dir) = fixture();
    let file = dir.join("self.md");
    fs::write(&file, "a".repeat(256_001))?;
    let docs = agent_memory_documents(&storage)?.documents;
    // The FTS title is charged alongside each 4,000-character body.
    assert_eq!(docs.len(), 63);
    assert_eq!(docs[0].metadata["quota_reason"], "total_indexed_chars");
    fs::write(
        &file,
        (0..129).map(|i| format!("## {i}\nx\n")).collect::<String>(),
    )?;
    let docs = agent_memory_documents(&storage)?.documents;
    assert_eq!(docs.len(), 128);
    assert_eq!(docs[0].metadata["quota_reason"], "total_chunks");
    fs::write(&file, "legacy")?;
    for i in 0..257 {
        fs::write(dir.join(format!("{i}.txt")), "ignored")?;
    }
    let docs = agent_memory_documents(&storage)?.documents;
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].metadata["quota_reason"], "directory_entries");
    Ok(())
}

#[test]
fn oversized_heading_is_bounded_without_shortening_live_identity() -> Result<()> {
    let (_dir, storage, dir) = fixture();
    let file = dir.join("self.md");
    let heading = "界".repeat(1_000_000);
    fs::write(&file, format!("## {heading}A\n"))?;
    let docs = agent_memory_documents(&storage)?.documents;
    assert!(docs.len() > 1);
    let mut indexed_chars = 0;
    for doc in &docs {
        indexed_chars += doc.title.chars().count() + doc.body.chars().count();
        assert_eq!(doc.metadata["heading"], "界".repeat(128));
        assert_eq!(doc.metadata["heading_truncated"], true);
        assert_eq!(doc.metadata["quota_truncated"], true);
        assert_eq!(doc.metadata["quota_reason"], "total_indexed_chars");
    }
    assert!(indexed_chars <= 256_000);
    let part = &docs[1];
    let live = get_memory(&storage, &part.source_ref, None, None)?.unwrap();
    assert_eq!(live.content, part.body);
    assert_eq!(live.metadata, part.metadata);
    // A change beyond the display prefix still invalidates the old ref.
    fs::write(file, format!("## {heading}B\n"))?;
    assert!(get_memory(&storage, &part.source_ref, None, None)?.is_none());
    Ok(())
}
