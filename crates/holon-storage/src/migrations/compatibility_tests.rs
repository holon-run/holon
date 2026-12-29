use super::*;
use crate::migrations::{apply_migration, ensure_migration_table, migrate};

fn changes(db: &Connection) -> i64 {
    db.query_row("SELECT total_changes()", [], |r| r.get(0))
        .unwrap()
}

fn seed(db: &Connection, last: i64) -> Result<()> {
    ensure_migration_table(db)?;
    for m in MIGRATIONS.iter().filter(|m| m.version <= last) {
        db.execute(
            "INSERT INTO schema_migrations VALUES (?1,?2,'original')",
            (m.version, m.name),
        )?;
    }
    Ok(())
}

#[test]
fn interruption_rolls_back_ddl_and_retry_records_declaration() -> Result<()> {
    for version in [153, 155] {
        let mut db = Connection::open_in_memory()?;
        seed(&db, version - 1)?;
        db.execute_batch(
            "CREATE TRIGGER interrupt BEFORE INSERT ON schema_migrations
                          BEGIN SELECT RAISE(ABORT,'interrupt'); END",
        )?;
        let step = MIGRATIONS.iter().find(|m| m.version == version).unwrap();
        assert!(apply_migration(&mut db, step, |_, _| Ok(())).is_err());
        assert!(!has_declaration(&db)?);
        assert!(!table_exists_tx_on_connection(
            &db,
            QUEUE_INJECTION_REQUESTS_NAME
        )?);
        db.execute_batch("DROP TRIGGER interrupt")?;
        apply_migration(&mut db, step, |_, _| Ok(()))?;
        assert!(check_history(&db, version, version)?);
        if version == 155 {
            assert!(has_declaration(&db)?);
            assert!(!inspect_upgrade(&db)?.verified_backup);
        } else {
            validate_queue_table(&db, true)?;
            assert!(inspect_upgrade(&db)?.verified_backup);
        }
    }
    Ok(())
}

#[test]
fn extra_history_requires_every_flag_and_complete_prefix_before_ddl() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    seed(&db, 154)?;
    migrate(&mut db, |_, _| Ok(()))?;
    let v1 = max_known_migration_version() + 1;
    let v2 = v1 + 1;
    db.execute_batch(&format!(
        "DROP TABLE schema_migration_baselines;
        INSERT INTO schema_migrations VALUES({v1},'one','at',1),({v2},'two','at',1)"
    ))?;
    let before = changes(&db);
    migrate(&mut db, |_, _| unreachable!())?;
    assert_eq!(changes(&db), before);
    let edits = [
        format!("UPDATE schema_migrations SET backward_compatible=0 WHERE version={v1}"),
        format!("UPDATE schema_migrations SET backward_compatible=2 WHERE version={v2}"),
        format!("UPDATE schema_migrations SET backward_compatible='bad' WHERE version={v1}"),
        "UPDATE schema_migrations SET backward_compatible=1 WHERE version=153".to_string(),
        "UPDATE schema_migrations SET name='wrong' WHERE version=1".to_string(),
        "DELETE FROM schema_migrations WHERE version=92".to_string(),
        format!("DELETE FROM schema_migrations WHERE version={v1}"),
        "ALTER TABLE schema_migrations DROP COLUMN backward_compatible".to_string(),
    ];
    for edit in &edits {
        db.execute_batch("SAVEPOINT edit")?;
        db.execute_batch(edit)?;
        let before = changes(&db);
        assert!(migrate(&mut db, |_, _| unreachable!()).is_err(), "{edit}");
        assert_eq!(changes(&db), before);
        assert!(!table_exists_tx_on_connection(
            &db,
            "schema_migration_baselines"
        )?);
        db.execute_batch("ROLLBACK TO edit; RELEASE edit")?;
    }
    Ok(())
}

#[test]
fn v155_to_v156_agent_states_index_skips_backup_and_supports_bidirectional_writes() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE agent_states (
            agent_id TEXT PRIMARY KEY,
            active_workspace_id TEXT,
            current_run_id TEXT,
            payload_json TEXT NOT NULL
        );
        INSERT INTO agent_states VALUES
            ('retired_subagent', NULL, NULL, '{\"id\":\"retired_subagent\",\"status\":\"stopped\"}'),
            ('active_main', 'ws_a', NULL, '{\"id\":\"active_main\",\"active_workspace_entry\":{\"workspace_id\":\"ws_a\"}}');",
    )?;
    seed(&db, 154)?;
    let step_155 = MIGRATIONS
        .iter()
        .find(|m| m.version == MIGRATION_COMPATIBILITY_VERSION)
        .unwrap();
    apply_migration(&mut db, step_155, |_, _| Ok(()))?;

    let plan = inspect_upgrade(&db)?;
    assert_eq!(plan.current, 155);
    assert!(
        !plan.verified_backup,
        "v155 -> v156 additive partial index upgrade must skip verified full-DB backup"
    );
    assert_eq!(plan.reason, "reviewed compatible range");

    let step_156 = MIGRATIONS
        .iter()
        .find(|m| m.version == WORKSPACE_USAGE_AGENT_STATES_INDEXES_VERSION)
        .unwrap();
    apply_migration(&mut db, step_156, |_, _| Ok(()))?;
    let flag: i64 = db.query_row(
        "SELECT backward_compatible FROM schema_migrations WHERE version = ?1",
        [WORKSPACE_USAGE_AGENT_STATES_INDEXES_VERSION],
        |row| row.get(0),
    )?;
    assert_eq!(flag, 1);

    // A v155 binary inspecting a v156 database accepts the extra compatible history
    // and keeps `idx_agent_states_workspace_usage_candidates` coherent across writes.
    assert!(check_history(
        &db,
        WORKSPACE_USAGE_AGENT_STATES_INDEXES_VERSION,
        MIGRATION_COMPATIBILITY_VERSION,
    )?);
    db.execute_batch(
        "INSERT INTO agent_states VALUES
            ('v155_writer_idle', NULL, NULL, '{\"id\":\"v155_writer_idle\"}'),
            ('v155_writer_col_ws', 'ws_a', NULL, '{\"id\":123,\"attached_workspaces\":[\"ws_a\"]}'),
            ('v155_writer_run', NULL, 'run_1', '{\"id\":\"v155_writer_run\",\"current_run_id\":\"run_1\"}'),
            ('v155_writer_corrupt', NULL, NULL, '{corrupt');",
    )?;

    let indexed_ids: Vec<String> = db
        .prepare(
            "SELECT agent_id
             FROM agent_states INDEXED BY idx_agent_states_workspace_usage_candidates
             WHERE active_workspace_id IS NOT NULL
                OR current_run_id IS NOT NULL
                OR CASE
                     WHEN json_valid(payload_json) THEN
                       json_type(payload_json) != 'object'
                       OR json_extract(payload_json, '$.active_workspace_entry') IS NOT NULL
                       OR json_extract(payload_json, '$.worktree_session') IS NOT NULL
                       OR json_extract(payload_json, '$.current_run_id') IS NOT NULL
                     ELSE 1
                   END
             ORDER BY agent_id ASC",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        indexed_ids,
        vec![
            "active_main",
            "v155_writer_col_ws",
            "v155_writer_corrupt",
            "v155_writer_run",
        ]
    );
    Ok(())
}

#[test]
fn v155_and_v156_to_v157_execution_root_indexes_skip_backup_and_support_bidirectional_writes(
) -> Result<()> {
    for base_version in [
        MIGRATION_COMPATIBILITY_VERSION,
        WORKSPACE_USAGE_AGENT_STATES_INDEXES_VERSION,
    ] {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE execution_root_entries (
                execution_root_id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL,
                filesystem_path TEXT NOT NULL,
                root_kind TEXT NOT NULL,
                created_at TEXT NOT NULL,
                removed_at TEXT,
                payload_json TEXT NOT NULL
            );
            INSERT INTO execution_root_entries VALUES
                ('er_active', 'ws_a', '/tmp/a', 'git_worktree_root', '2026-01-01T00:00:00Z', NULL,
                 '{\"execution_root_id\":\"er_active\",\"workspace_id\":\"ws_a\",\"worktree\":{\"registered_by_agent_id\":\"agent_a\"}}'),
                ('er_tombstone', 'ws_a', '/tmp/b', 'git_worktree_root', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z',
                 '{\"execution_root_id\":\"er_tombstone\",\"workspace_id\":\"ws_a\",\"removed_at\":\"2026-01-02T00:00:00Z\",\"worktree\":{\"registered_by_agent_id\":\"agent_a\"}}');",
        )?;
        seed(&db, 154)?;
        for version in 155..=base_version {
            let step = MIGRATIONS.iter().find(|m| m.version == version).unwrap();
            apply_migration(&mut db, step, |_, _| Ok(()))?;
        }

        let plan = inspect_upgrade(&db)?;
        assert_eq!(plan.current, base_version);
        assert!(
            !plan.verified_backup,
            "v{base_version} -> v157 additive index upgrade must skip verified backup"
        );
        assert_eq!(plan.reason, "reviewed compatible range");

        for version in (base_version + 1)..=WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_VERSION {
            let step = MIGRATIONS.iter().find(|m| m.version == version).unwrap();
            apply_migration(&mut db, step, |_, _| Ok(()))?;
        }
        let flag: i64 = db.query_row(
            "SELECT backward_compatible FROM schema_migrations WHERE version = ?1",
            [WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_VERSION],
            |row| row.get(0),
        )?;
        assert_eq!(flag, 1);

        // Older v155/v156 binaries inspecting a v157 database accept the extra
        // compatible history without downgrading schema_migrations, and writes
        // from older binaries keep all v157 indexes coherent.
        assert!(check_history(
            &db,
            WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_VERSION,
            base_version,
        )?);
        db.execute_batch(
            "INSERT INTO execution_root_entries VALUES
                ('er_old_writer_live', 'ws_b', '/tmp/c', 'git_worktree_root', '2026-01-03T00:00:00Z', NULL,
                 '{\"execution_root_id\":\"er_old_writer_live\",\"workspace_id\":\"ws_b\",\"worktree\":{\"registered_by_agent_id\":\"agent_a\"}}'),
                ('er_old_writer_corrupt', 'ws_b', '/tmp/d', 'git_worktree_root', '2026-01-03T00:00:00Z', NULL,
                 '{bad-json');",
        )?;
        let ledger_max: i64 =
            db.query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })?;
        assert_eq!(ledger_max, WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_VERSION);

        let reg_live: Vec<String> = db
            .prepare(
                "SELECT execution_root_id
                 FROM execution_root_entries INDEXED BY idx_execution_root_entries_registrar
                 WHERE CASE
                         WHEN json_valid(payload_json) THEN
                           json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                         ELSE 0
                       END
                   AND (CASE
                         WHEN json_valid(payload_json) THEN
                           json_extract(payload_json, '$.worktree.registered_by_agent_id')
                         ELSE NULL
                       END) = 'agent_a'
                   AND removed_at IS NULL
                 ORDER BY execution_root_id ASC",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(reg_live, vec!["er_active", "er_old_writer_live"]);
    }
    Ok(())
}

fn assert_recent_evidence_plans(db: &Connection) -> Result<()> {
    for table in ["tool_executions", "delivery_summaries"] {
        let plan = db
            .prepare(&format!(
                "EXPLAIN QUERY PLAN SELECT payload_json FROM {table}
                 WHERE agent_id = ?1 ORDER BY created_at DESC, evidence_id DESC LIMIT ?2"
            ))?
            .query_map(("agent", 64), |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .join("\n");
        assert!(
            plan.contains(&format!("idx_{table}_agent_latest")),
            "{plan}"
        );
        assert!(!plan.contains("USE TEMP B-TREE"), "{plan}");
    }
    Ok(())
}

#[test]
fn fresh_database_uses_recent_evidence_indexes() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    migrate(&mut db, |_, _| Ok(()))?;
    assert_recent_evidence_plans(&db)
}

#[test]
fn v157_to_v158_recent_evidence_indexes_skip_backup_and_support_bidirectional_writes() -> Result<()>
{
    let mut db = Connection::open_in_memory()?;
    ensure_migration_table(&db)?;
    for step in MIGRATIONS
        .iter()
        .filter(|m| m.version < RECENT_EVIDENCE_INDEXES_VERSION)
    {
        apply_migration(&mut db, step, |_, _| Ok(()))?;
    }
    let plan = inspect_upgrade(&db)?;
    assert_eq!(plan.current, 157);
    assert!(!plan.verified_backup);

    let insert = |db: &Connection, id: &str| -> Result<()> {
        for table in ["tool_executions", "delivery_summaries"] {
            db.execute(
                &format!(
                    "INSERT INTO {table} (agent_id, evidence_id, created_at, kind, payload_json)
                          VALUES ('agent', ?1, '2026-01-01', 'test', ?1)"
                ),
                [id],
            )?;
        }
        Ok(())
    };
    insert(&db, "a")?;
    let step = MIGRATIONS
        .iter()
        .find(|m| m.version == RECENT_EVIDENCE_INDEXES_VERSION)
        .unwrap();
    apply_migration(&mut db, step, |_, _| Ok(()))?;
    let flag: i64 = db.query_row(
        "SELECT backward_compatible FROM schema_migrations WHERE version = ?1",
        [step.version],
        |row| row.get(0),
    )?;
    assert_eq!(flag, 1);
    assert_recent_evidence_plans(&db)?;
    insert(&db, "b")?;
    // A v157 binary must accept the extra history and maintain both indexes.
    assert!(check_history(&db, step.version, plan.current)?);
    insert(&db, "c")?;
    for table in ["tool_executions", "delivery_summaries"] {
        let rows = db
            .prepare(&format!(
                "SELECT payload_json FROM {table} INDEXED BY idx_{table}_agent_latest
             WHERE agent_id = 'agent' ORDER BY created_at DESC, evidence_id DESC LIMIT 64"
            ))?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(rows, ["c", "b", "a"]);
    }
    Ok(())
}

#[test]
fn v158_to_v159_operator_index_is_additive_and_skips_backup() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    ensure_migration_table(&db)?;
    for step in MIGRATIONS
        .iter()
        .filter(|m| m.version < INPUT_TRUSTED_OPERATOR_INDEX_VERSION)
    {
        apply_migration(&mut db, step, |_, _| Ok(()))?;
    }
    let plan = inspect_upgrade(&db)?;
    assert_eq!(plan.current, 158);
    assert!(!plan.verified_backup);
    let insert =
        |db: &Connection, id: &str, seq: i64| {
            db.execute(
            "INSERT INTO messages(agent_id,evidence_id,message_seq,created_at,kind,payload_json,
                                  identity_incarnation,input_evidence_revision)
             VALUES ('agent',?1,?2,'2026-01-01','test','{}',1,1)", rusqlite::params![id,seq])
        };
    insert(&db, "before", 1)?;
    let step = MIGRATIONS
        .iter()
        .find(|m| m.version == INPUT_TRUSTED_OPERATOR_INDEX_VERSION)
        .unwrap();
    apply_migration(&mut db, step, |_, _| Ok(()))?;
    assert!(check_history(&db, step.version, plan.current)?);
    insert(&db, "after", 2)?;
    assert_eq!(db.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='index' AND name='idx_messages_input_trusted_operator_scope'",
        [], |row| row.get::<_, i64>(0))?, 1);
    Ok(())
}

#[test]
fn v159_to_v160_tool_cache_header_index_covers_production_sql_reduces_overflow_reads_rolls_back_and_supports_bidirectional_writes(
) -> Result<()> {
    fn db_status_counter(conn: &Connection, op: i32, reset: bool) -> i32 {
        let mut current = 0i32;
        let mut highwater = 0i32;
        let rc = unsafe {
            rusqlite::ffi::sqlite3_db_status(
                conn.handle(),
                op,
                &mut current,
                &mut highwater,
                i32::from(reset),
            )
        };
        assert_eq!(rc, rusqlite::ffi::SQLITE_OK);
        current
    }

    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("stage2b_v160.sqlite");
    let mut db = Connection::open(&db_path)?;
    db.execute_batch("PRAGMA page_size = 4096; PRAGMA journal_mode = WAL;")?;
    ensure_migration_table(&db)?;
    for step in MIGRATIONS
        .iter()
        .filter(|m| m.version < TOOL_EXECUTIONS_CACHE_HEADER_INDEX_VERSION)
    {
        apply_migration(&mut db, step, |_, _| Ok(()))?;
    }
    let plan = inspect_upgrade(&db)?;
    assert_eq!(plan.current, 159);
    assert!(!plan.verified_backup);

    // Populate 16 overflow-spilling tool_executions rows (256 KiB payload_json
    // each = ~64 overflow pages per row, with identity_incarnation and
    // input_evidence_revision stored physically after payload_json), plus
    // 1 foreign-incarnation row and 1 legacy NULL-incarnation row.
    let large_payload = format!(r#"{{"id":"t","out":"{}"}}"#, "x".repeat(256 * 1024));
    let mut ids = Vec::new();
    {
        let tx = db.transaction()?;
        for i in 0..16 {
            let id = format!("tool_overflow_{i:02}");
            tx.execute(
                "INSERT INTO tool_executions (
                    evidence_id, agent_id, turn_id, kind, created_at,
                    payload_json, content_hash, identity_incarnation,
                    input_evidence_revision, input_evidence_birth_seq
                 ) VALUES (?1, 'agent', 'turn-1', 'ExecCommand',
                           '2026-12-29T00:00:00Z', ?2, 'sha256:ovf', 1, ?3, ?3)",
                rusqlite::params![id, large_payload, i64::from(i + 1)],
            )?;
            ids.push(id);
        }
        tx.execute(
            "INSERT INTO tool_executions (
                evidence_id, agent_id, turn_id, kind, created_at,
                payload_json, content_hash, identity_incarnation,
                input_evidence_revision, input_evidence_birth_seq
             ) VALUES ('tool_foreign_inc', 'agent', 'turn-2', 'ExecCommand',
                       '2026-12-29T00:00:01Z', ?1, 'sha256:foreign', 2, 7, 17)",
            rusqlite::params![large_payload],
        )?;
        ids.push("tool_foreign_inc".to_owned());
        tx.execute(
            "INSERT INTO tool_executions (
                evidence_id, agent_id, turn_id, kind, created_at,
                payload_json, content_hash, identity_incarnation,
                input_evidence_revision, input_evidence_birth_seq
             ) VALUES ('tool_legacy_null', 'agent', 'turn-0', 'ExecCommand',
                       '2026-12-28T00:00:00Z', ?1, 'sha256:legacy', NULL, NULL, NULL)",
            rusqlite::params![large_payload],
        )?;
        ids.push("tool_legacy_null".to_owned());
        tx.commit()?;
    }
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;

    let placeholders = (3..3 + ids.len())
        .map(|idx| format!("?{idx}"))
        .collect::<Vec<_>>()
        .join(", ");
    // Exact production Step-1 cache-header SQL from `prefetch_family_batch_cached_tx`.
    let production_header_sql = format!(
        "SELECT
            r.evidence_id,
            r.content_hash,
            r.created_at,
            CASE WHEN r.identity_incarnation=?2 THEN r.input_evidence_revision ELSE NULL END
         FROM tool_executions r
         WHERE r.agent_id=?1 AND r.evidence_id IN ({placeholders})"
    );
    let build_params = || {
        let mut params = Vec::with_capacity(ids.len() + 2);
        params.push(rusqlite::types::Value::Text("agent".to_owned()));
        params.push(rusqlite::types::Value::Integer(1));
        for id in &ids {
            params.push(rusqlite::types::Value::Text(id.clone()));
        }
        params
    };

    let measure_cold_and_warm = || -> Result<(i32, i32, i32, std::collections::BTreeMap<String, Option<u64>>)> {
        let reader = Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        reader.execute_batch("PRAGMA cache_size = -16384;")?;
        let mut out = std::collections::BTreeMap::new();
        {
            let mut stmt = reader.prepare(&production_header_sql)?;
            // Reset after `prepare()` so `sqlite_schema` parsing on initial
            // connection open does not pollute pure query page-read counts.
            let _ = db_status_counter(&reader, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS, true);
            let _ = db_status_counter(&reader, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT, true);
            let rows = stmt.query_map(rusqlite::params_from_iter(build_params()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<u64>>(3)?))
            })?;
            for row in rows {
                let (id, rev) = row?;
                out.insert(id, rev);
            }
        }
        let cold_misses = db_status_counter(&reader, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS, true);
        let _ = db_status_counter(&reader, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT, true);
        {
            let mut stmt = reader.prepare(&production_header_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(build_params()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<u64>>(3)?,
                ))
            })?;
            for row in rows {
                let _ = row?;
            }
        }
        let warm_misses = db_status_counter(&reader, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS, true);
        let warm_hits = db_status_counter(&reader, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT, true);
        Ok((cold_misses, warm_misses, warm_hits, out))
    };

    let (before_cold_misses, before_warm_misses, before_warm_hits, before_rows) =
        measure_cold_and_warm()?;
    assert_eq!(before_rows.len(), 18);
    assert!(
        before_cold_misses > 500,
        "pre-v160 overflow-spilling rows must traverse overflow chains (got {before_cold_misses} misses)"
    );
    assert_eq!(before_warm_misses, 0);

    // Measure pre-v160 write pages for an 8-row insert batch.
    let _ = db_status_counter(&db, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_WRITE, true);
    {
        let tx = db.transaction()?;
        for i in 0..8 {
            tx.execute(
                "INSERT INTO tool_executions (
                    evidence_id, agent_id, turn_id, kind, created_at,
                    payload_json, content_hash, identity_incarnation,
                    input_evidence_revision, input_evidence_birth_seq
                 ) VALUES (?1, 'agent-write', 'turn-w', 'ExecCommand',
                           '2026-12-29T00:01:00Z', '{\"ok\":true}', 'sha256:w', 1, 1, ?2)",
                rusqlite::params![format!("pre_w_{i}"), i64::from(i + 1)],
            )?;
        }
        tx.commit()?;
    }
    let before_write_pages =
        db_status_counter(&db, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_WRITE, true);

    // Verify transactional failure rollback: aborting after CREATE INDEX rolls
    // back both `idx_tool_executions_cache_header` and `schema_migrations`.
    let step = MIGRATIONS
        .iter()
        .find(|m| m.version == TOOL_EXECUTIONS_CACHE_HEADER_INDEX_VERSION)
        .unwrap();
    db.execute_batch(
        "CREATE TRIGGER abort_v160 BEFORE INSERT ON schema_migrations
         BEGIN SELECT RAISE(ABORT, 'simulated_v160_failure'); END;",
    )?;
    assert!(apply_migration(&mut db, step, |_, _| Ok(())).is_err());
    let index_count_after_rollback: i64 = db.query_row(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type='index' AND name='idx_tool_executions_cache_header'",
        [],
        |r| r.get(0),
    )?;
    let max_version_after_rollback: i64 =
        db.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })?;
    assert_eq!(index_count_after_rollback, 0);
    assert_eq!(max_version_after_rollback, 159);
    db.execute_batch("DROP TRIGGER abort_v160;")?;

    // Apply v160 cleanly.
    apply_migration(&mut db, step, |_, _| Ok(()))?;
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let flag: i64 = db.query_row(
        "SELECT backward_compatible FROM schema_migrations WHERE version = ?1",
        [step.version],
        |r| r.get(0),
    )?;
    assert_eq!(flag, 1);

    // Verify EXPLAIN QUERY PLAN uses the covering index with zero table-heap
    // fallback and zero temporary B-tree sort.
    let plan_text = db
        .prepare(&format!("EXPLAIN QUERY PLAN {production_header_sql}"))?
        .query_map(rusqlite::params_from_iter(build_params()), |row| {
            row.get::<_, String>(3)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .join("\n");
    assert!(
        plan_text.contains("USING COVERING INDEX idx_tool_executions_cache_header"),
        "expected covering index plan, got:\n{plan_text}"
    );
    assert!(
        !plan_text.contains("sqlite_autoindex") && !plan_text.contains("TEMP B-TREE"),
        "unexpected heap fallback or temp sort in plan:\n{plan_text}"
    );

    let (after_cold_misses, after_warm_misses, after_warm_hits, after_rows) =
        measure_cold_and_warm()?;
    assert_eq!(after_rows, before_rows);
    assert_eq!(after_rows.get("tool_overflow_00"), Some(&Some(1)));
    assert_eq!(after_rows.get("tool_overflow_15"), Some(&Some(16)));
    assert_eq!(after_rows.get("tool_foreign_inc"), Some(&None));
    assert_eq!(after_rows.get("tool_legacy_null"), Some(&None));
    assert!(
        after_cold_misses <= 16 && after_cold_misses * 20 < before_cold_misses,
        "covering index must eliminate overflow page reads: before={before_cold_misses}, after={after_cold_misses}"
    );
    assert_eq!(after_warm_misses, 0);
    assert!(
        after_warm_hits * 20 < before_warm_hits,
        "warm covering reads must avoid touching overflow pages in cache: before={before_warm_hits}, after={after_warm_hits}"
    );

    // Verify bounded write amplification on an identical 8-row insert batch.
    let _ = db_status_counter(&db, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_WRITE, true);
    {
        let tx = db.transaction()?;
        for i in 0..8 {
            tx.execute(
                "INSERT INTO tool_executions (
                    evidence_id, agent_id, turn_id, kind, created_at,
                    payload_json, content_hash, identity_incarnation,
                    input_evidence_revision, input_evidence_birth_seq
                 ) VALUES (?1, 'agent-write', 'turn-w2', 'ExecCommand',
                           '2026-12-29T00:02:00Z', '{\"ok\":true}', 'sha256:w2', 1, 1, ?2)",
                rusqlite::params![format!("post_w_{i}"), i64::from(i + 100)],
            )?;
        }
        tx.commit()?;
    }
    let after_write_pages =
        db_status_counter(&db, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_WRITE, true);
    assert!(
        after_write_pages <= before_write_pages + 8,
        "unexpected write amplification: before={before_write_pages}, after={after_write_pages}"
    );

    // Bidirectional v159 <-> v160 compatibility: an older v159 binary accepts
    // the v160 ledger without downgrading and maintains the covering index on writes.
    assert!(check_history(&db, step.version, plan.current)?);
    db.execute(
        "INSERT INTO tool_executions (
            evidence_id, agent_id, turn_id, kind, created_at,
            payload_json, content_hash, identity_incarnation,
            input_evidence_revision, input_evidence_birth_seq
         ) VALUES ('written_by_v159', 'agent', 'turn-old', 'ExecCommand',
                   '2026-12-29T00:03:00Z', '{}', 'sha256:oldbin', 1, 99, 99)",
        [],
    )?;
    let covered_rev: Option<u64> = db.query_row(
        "SELECT CASE WHEN r.identity_incarnation=1 THEN r.input_evidence_revision ELSE NULL END
         FROM tool_executions r INDEXED BY idx_tool_executions_cache_header
         WHERE r.agent_id='agent' AND r.evidence_id='written_by_v159'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(covered_rev, Some(99));
    let ledger_head: i64 = db.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
        r.get(0)
    })?;
    assert_eq!(ledger_head, 160);
    Ok(())
}

#[test]
fn recent_evidence_indexes_tolerate_missing_tables() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    seed(&db, 154)?;
    for step in MIGRATIONS
        .iter()
        .filter(|m| (155..=160).contains(&m.version))
    {
        apply_migration(&mut db, step, |_, _| Ok(()))?;
    }
    Ok(())
}

#[test]
fn offline_recovery_rejects_conflicts_extra_versions_and_concurrent_writer() -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    let db = Connection::open(&path)?;
    seed(&db, 153)?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch("CREATE TABLE queue_injection_requests (id TEXT)")?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch("DROP TABLE queue_injection_requests")?;
    db.execute_batch(QUEUE_INJECTION_REQUESTS)?;
    db.execute_batch("CREATE INDEX extra ON queue_injection_requests(turn_id)")?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch(
        "DROP INDEX extra;
        INSERT INTO schema_migrations VALUES(154,'workspace_usage_active_reference_indexes','at')",
    )?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch(
        "DELETE FROM schema_migrations WHERE version=154;
        UPDATE schema_migrations SET name='wrong' WHERE version=1",
    )?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch(
        "UPDATE schema_migrations SET name='runtime_db_foundation' WHERE version=1;
        BEGIN IMMEDIATE",
    )?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch("ROLLBACK")?;
    assert!(check_history(&db, 153, 153)?);
    let backup = recover_queue_injection_v152(&path)?;
    assert!(check_history(&Connection::open(backup)?, 153, 153)?);
    assert!(check_history(&db, 152, 152)?);
    validate_queue_table(&db, true)?;
    Ok(())
}
