use super::*;
use crate::migrations::{apply_migration, ensure_migration_table, MIGRATIONS};
use chrono::{TimeZone, Utc};
use holon_domain::execution_types::WorkspaceProjectionKind;
use holon_domain::{WorktreeArtifactMetadata, WorktreeProvenance};
use rusqlite::{params, Connection, StatementStatus, TransactionBehavior};
use std::collections::BTreeSet;
use std::path::PathBuf;

fn setup_workspace_state_schema(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE workspace_entries (
            workspace_id TEXT PRIMARY KEY,
            workspace_anchor TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
        );",
    )?;
    ensure_migration_table(conn)?;
    for version in [24, 155, 157] {
        let step = MIGRATIONS
            .iter()
            .find(|m| m.version == version)
            .expect("migration present");
        apply_migration(conn, step, |_, _| Ok(()))?;
    }
    Ok(())
}

fn make_workspace(id: &str) -> WorkspaceEntry {
    let ts = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
    let mut entry = WorkspaceEntry::new(
        id,
        PathBuf::from(format!("/tmp/repos/{id}")),
        Some(id.into()),
    );
    entry.created_at = ts;
    entry.updated_at = ts;
    entry
}

fn insert_workspace(conn: &Connection, entry: &WorkspaceEntry) -> Result<()> {
    let ts = entry.created_at.to_rfc3339();
    let payload = serde_json::to_string(entry)?;
    conn.execute(
        "INSERT INTO workspace_entries VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            entry.workspace_id,
            entry.workspace_anchor.display().to_string(),
            ts,
            ts,
            payload
        ],
    )?;
    Ok(())
}

fn make_root(
    id: &str,
    workspace_id: &str,
    registrar: Option<(&str, u64)>,
    removed: bool,
) -> ExecutionRootEntry {
    let created = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
    let removed_at = removed.then(|| Utc.with_ymd_and_hms(2026, 6, 2, 0, 0, 0).unwrap());
    ExecutionRootEntry {
        execution_root_id: id.into(),
        workspace_id: workspace_id.into(),
        filesystem_path: PathBuf::from(format!("/tmp/worktrees/{id}")),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: Some(WorktreeArtifactMetadata {
            provenance: WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: registrar.map(|(a, _)| a.to_string()),
            registered_by_incarnation: registrar.map(|(_, inc)| inc),
            authorized_agent_ids: Vec::new(),
            branch: Some("feat".into()),
            branch_ref: Some("refs/heads/feat".into()),
            head_commit: Some("deadbeef".into()),
            detached: false,
            requested_base_ref: Some("main".into()),
            resolved_base_commit: Some("deadbeef".into()),
            git_common_dir: None,
            git_dir: None,
            generation: None,
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
        created_at: created,
        removed_at,
    }
}

fn insert_root(conn: &Connection, entry: &ExecutionRootEntry) -> Result<()> {
    let created = entry.created_at.to_rfc3339();
    let removed = entry.removed_at.map(|t| t.to_rfc3339());
    let payload = serde_json::to_string(entry)?;
    conn.execute(
        "INSERT INTO execution_root_entries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            entry.execution_root_id,
            entry.workspace_id,
            entry.filesystem_path.display().to_string(),
            "git_worktree_root",
            created,
            removed,
            payload
        ],
    )?;
    Ok(())
}

fn explain_plan(conn: &Connection, sql: &str, params: &[&str]) -> Result<String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let lines: Vec<String> = stmt
        .query_map(rusqlite::params_from_iter(params.iter().copied()), |row| {
            row.get::<_, String>(3)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(lines.join(" | "))
}

#[test]
fn visible_execution_roots_uses_v157_indexes_skips_same_registrar_tombstones_and_enforces_strict_visibility(
) -> Result<()> {
    let mut conn = Connection::open_in_memory()?;
    setup_workspace_state_schema(&mut conn)?;

    for ws_id in [
        "ws_attached",
        "ws_detached_owned",
        "ws_detached_old_inc",
        "ws_unowned",
    ] {
        insert_workspace(&conn, &make_workspace(ws_id))?;
    }

    // 5,000 historical removed tombstones registered by the SAME registrar `agent_a` (incarnation 7),
    // plus 500 unrelated active roots on `ws_unowned`.
    let tx = conn.transaction()?;
    for i in 0..5_000 {
        let root = make_root(
            &format!("tomb_same_reg_{i:04}"),
            "ws_detached_owned",
            Some(("agent_a", 7)),
            true,
        );
        insert_root(&tx, &root)?;
    }
    for i in 0..500 {
        let root = make_root(
            &format!("other_active_{i:04}"),
            "ws_unowned",
            Some(("other_agent", 1)),
            false,
        );
        insert_root(&tx, &root)?;
    }
    // Live visible roots for `(agent_a, 7)`:
    insert_root(
        &tx,
        &make_root(
            "live_attached_foreign_reg",
            "ws_attached",
            Some(("other_agent", 1)),
            false,
        ),
    )?;
    insert_root(
        &tx,
        &make_root(
            "live_detached_same_reg",
            "ws_detached_owned",
            Some(("agent_a", 7)),
            false,
        ),
    )?;
    // Old incarnation (`6` != `7`) of `agent_a` on detached workspace -> MUST NOT be visible!
    insert_root(
        &tx,
        &make_root(
            "live_detached_old_incarnation",
            "ws_detached_old_inc",
            Some(("agent_a", 6)),
            false,
        ),
    )?;
    // Visible active tombstone on attached workspace -> exempted ONLY when `active_projection` matches!
    insert_root(
        &tx,
        &make_root(
            "active_visible_tombstone",
            "ws_attached",
            Some(("other_agent", 1)),
            true,
        ),
    )?;
    // Unowned tombstone on detached workspace -> NEVER visible even if `active_projection` points to it!
    insert_root(
        &tx,
        &make_root(
            "unowned_active_tombstone",
            "ws_unowned",
            Some(("other_agent", 1)),
            true,
        ),
    )?;
    tx.commit()?;

    // 1. Verify EXPLAIN QUERY PLAN and FullscanStep == 0 across all 5 Slice 3 queries.
    let malformed_sql = "SELECT execution_root_id, payload_json
             FROM execution_root_entries
             WHERE CASE
                     WHEN json_valid(payload_json) THEN
                       json_type(payload_json) != 'object'
                       OR (
                         json_extract(payload_json, '$.worktree') IS NOT NULL
                         AND json_type(payload_json, '$.worktree') != 'object'
                       )
                       OR (
                         json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                         AND json_type(payload_json, '$.worktree.registered_by_agent_id') != 'text'
                       )
                     ELSE 1
                   END
             LIMIT 1";
    let attached_active_sql =
        "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
             FROM execution_root_entries
             WHERE workspace_id IN (SELECT value FROM json_each(?1))
               AND removed_at IS NULL";
    let attached_all_sql =
        "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
             FROM execution_root_entries
             WHERE workspace_id IN (SELECT value FROM json_each(?1))";
    let reg_active_sql =
        "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
             FROM execution_root_entries
             WHERE CASE
                     WHEN json_valid(payload_json) THEN
                       json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                     ELSE 0
                   END
               AND (CASE
                     WHEN json_valid(payload_json) THEN
                       json_extract(payload_json, '$.worktree.registered_by_agent_id')
                     ELSE NULL
                   END) = ?1
               AND removed_at IS NULL";
    let reg_all_sql = "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
             FROM execution_root_entries
             WHERE CASE
                     WHEN json_valid(payload_json) THEN
                       json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                     ELSE 0
                   END
               AND (CASE
                     WHEN json_valid(payload_json) THEN
                       json_extract(payload_json, '$.worktree.registered_by_agent_id')
                     ELSE NULL
                   END) = ?1";

    for (label, sql, bind_params, expected_index) in [
        (
            "malformed",
            malformed_sql,
            &[][..],
            "idx_execution_root_entries_malformed",
        ),
        (
            "attached_active",
            attached_active_sql,
            &["[\"ws_attached\"]"][..],
            "idx_execution_root_entries_workspace_active",
        ),
        (
            "attached_all",
            attached_all_sql,
            &["[\"ws_attached\"]"][..],
            "idx_execution_root_entries_workspace",
        ),
        (
            "reg_active",
            reg_active_sql,
            &["agent_a"][..],
            "idx_execution_root_entries_registrar",
        ),
        (
            "reg_all",
            reg_all_sql,
            &["agent_a"][..],
            "idx_execution_root_entries_registrar",
        ),
    ] {
        let plan = explain_plan(&conn, sql, bind_params)?;
        let has_bare_table_scan = plan
            .split(" | ")
            .any(|step| step.trim() == "SCAN execution_root_entries");
        assert!(
            plan.contains(expected_index) && !has_bare_table_scan,
            "{label} plan must use {expected_index} without bare table scan: {plan}"
        );
    }

    // Verify `reg_active_sql` touches 0 fullscan steps and only returns the 1 non-removed row
    // out of 5,001 rows registered by `agent_a`!
    {
        let mut stmt = conn.prepare(reg_active_sql)?;
        let mut ids: Vec<String> = stmt
            .query_map(["agent_a"], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.sort();
        assert_eq!(
            ids,
            vec!["live_detached_old_incarnation", "live_detached_same_reg"]
        );
        assert_eq!(stmt.get_status(StatementStatus::FullscanStep), 0);
        // VM steps for an indexed `(expr=? AND removed_at IS NULL)` lookup over 1 matching row
        // must remain tiny (well below scanning 5,000 tombstones).
        let vm_steps = stmt.get_status(StatementStatus::VmStep);
        assert!(
            vm_steps < 500,
            "registrar active index with removed_at suffix should skip 5,000 tombstones, got vm_steps={vm_steps}"
        );
    }

    // 2. Default (`include_removed = false`) with visible active tombstone:
    let attached = vec!["ws_attached".to_string()];
    let default_roots = visible_execution_roots_for_workspace_state_on(
        &conn,
        "agent_a",
        7,
        &attached,
        Some(("ws_attached", "active_visible_tombstone")),
        false,
    )?;
    let default_ids: Vec<&str> = default_roots
        .iter()
        .map(|r| r.execution_root_id.as_str())
        .collect();
    assert_eq!(
        default_ids,
        vec![
            "active_visible_tombstone",
            "live_attached_foreign_reg",
            "live_detached_same_reg",
        ]
    );

    // 3. Detached unowned `state.active` NEVER escalates visibility or pulls in `ws_unowned`:
    let unowned_active_roots = visible_execution_roots_for_workspace_state_on(
        &conn,
        "agent_a",
        7,
        &attached,
        Some(("ws_unowned", "unowned_active_tombstone")),
        false,
    )?;
    let unowned_active_ids: Vec<&str> = unowned_active_roots
        .iter()
        .map(|r| r.execution_root_id.as_str())
        .collect();
    assert_eq!(
        unowned_active_ids,
        vec!["live_attached_foreign_reg", "live_detached_same_reg"]
    );
    let mut ws_ids = BTreeSet::new();
    for id in &attached {
        ws_ids.insert(id.as_str());
    }
    for r in &unowned_active_roots {
        ws_ids.insert(r.workspace_id.as_str());
    }
    let loaded_ws = workspace_entries_for_ids(&conn, &ws_ids)?;
    assert_eq!(
        loaded_ws.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["ws_attached", "ws_detached_owned"],
        "detached unowned active workspace_id and old-incarnation workspace_id must not be loaded"
    );

    // 4. `include_removed = true` returns all 5,000 + 3 visible rows while still excluding
    //    `live_detached_old_incarnation` and all `ws_unowned` rows.
    let all_visible =
        visible_execution_roots_for_workspace_state_on(&conn, "agent_a", 7, &attached, None, true)?;
    assert_eq!(all_visible.len(), 5_003);
    assert!(!all_visible.iter().any(|r| {
        r.execution_root_id == "live_detached_old_incarnation" || r.workspace_id == "ws_unowned"
    }));

    // 5. Corrupt JSON, non-object JSON, non-string registrar, and column/payload drift fail closed.
    for bad_payload in [
        "{invalid-json",
        "[]",
        "{\"worktree\": 42}",
        "{\"worktree\": {\"registered_by_agent_id\": 999}}",
    ] {
        conn.execute_batch("SAVEPOINT bad_row")?;
        conn.execute(
            "INSERT INTO execution_root_entries VALUES
                ('corrupt_unrelated', 'ws_unowned', '/tmp/corrupt', 'git_worktree_root',
                 '2026-06-01T00:00:00Z', NULL, ?1)",
            [bad_payload],
        )?;
        assert!(
            visible_execution_roots_for_workspace_state_on(
                &conn, "agent_a", 7, &attached, None, false
            )
            .is_err(),
            "malformed payload `{bad_payload}` must fail closed"
        );
        conn.execute_batch("ROLLBACK TO bad_row; RELEASE bad_row")?;
    }

    // Candidate row with mismatched `workspace_id` column vs payload fails closed.
    conn.execute_batch("SAVEPOINT drift_row")?;
    let drifted = make_root("drift_root", "ws_unowned", Some(("other_agent", 1)), false);
    conn.execute(
        "INSERT INTO execution_root_entries VALUES
            ('drift_root', 'ws_attached', '/tmp/drift', 'git_worktree_root',
             '2026-06-01T00:00:00Z', NULL, ?1)",
        [serde_json::to_string(&drifted)?],
    )?;
    assert!(
        visible_execution_roots_for_workspace_state_on(&conn, "agent_a", 7, &attached, None, false)
            .is_err(),
        "column/payload workspace_id mismatch on candidate row must fail closed"
    );
    conn.execute_batch("ROLLBACK TO drift_row; RELEASE drift_row")?;

    Ok(())
}

#[test]
fn short_deferred_read_snapshot_is_consistent_under_concurrent_wal_writer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("wal_snapshot.sqlite");
    let mut writer = Connection::open(&db_path)?;
    writer.execute_batch("PRAGMA journal_mode = WAL;")?;
    setup_workspace_state_schema(&mut writer)?;
    insert_workspace(&writer, &make_workspace("ws_1"))?;
    insert_root(
        &writer,
        &make_root("root_before", "ws_1", Some(("agent_a", 1)), false),
    )?;

    let mut reader = Connection::open(&db_path)?;
    let read_tx = reader.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let attached = vec!["ws_1".to_string(), "ws_2".to_string()];
    let initial_roots = visible_execution_roots_for_workspace_state_on(
        &read_tx, "agent_a", 1, &attached, None, false,
    )?;
    assert_eq!(initial_roots.len(), 1);

    // Concurrent writer commits `ws_2` and `root_after` while `read_tx` holds its snapshot.
    insert_workspace(&writer, &make_workspace("ws_2"))?;
    insert_root(
        &writer,
        &make_root("root_after", "ws_2", Some(("agent_a", 1)), false),
    )?;

    // `read_tx` still sees the consistent pre-commit snapshot for `workspace_entries_for_ids`.
    let mut ids = BTreeSet::new();
    ids.insert("ws_1");
    ids.insert("ws_2");
    let snapshot_ws = workspace_entries_for_ids(&read_tx, &ids)?;
    assert_eq!(
        snapshot_ws.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["ws_1"]
    );
    drop(read_tx);

    // Next short read snapshot observes both `ws_2` and `root_after`.
    let read_tx_2 = reader.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let after_roots = visible_execution_roots_for_workspace_state_on(
        &read_tx_2, "agent_a", 1, &attached, None, false,
    )?;
    assert_eq!(after_roots.len(), 2);
    let after_ws = workspace_entries_for_ids(&read_tx_2, &ids)?;
    assert_eq!(
        after_ws.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["ws_1", "ws_2"]
    );
    Ok(())
}
