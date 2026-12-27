use anyhow::Result;
use chrono::Utc;
use holon_storage::migrations::{
    apply_migration, backfill_wait_condition_payload_columns, backfill_work_item_recheck_columns,
    current_schema_version, ensure_migration_table, max_known_migration_version, timestamp,
    MIGRATIONS,
};
use rusqlite::{params, Connection};

#[test]
fn current_read_ownership_is_a_pair_of_positive_integers() -> Result<()> {
    let mut conn = Connection::open_in_memory()?;
    ensure_migration_table(&conn)?;
    conn.execute_batch(
        "CREATE TABLE queue_entries(message_id TEXT PRIMARY KEY, agent_id TEXT, status TEXT);
         CREATE TABLE audit_events(audit_event_id TEXT PRIMARY KEY, agent_id TEXT,
             event_seq INTEGER, kind TEXT, created_at TEXT, data_json TEXT);
         INSERT INTO queue_entries VALUES ('existing','agent','queued');
         INSERT INTO audit_events VALUES ('existing','agent',1,'kind','date','{}');",
    )?;
    let migration = MIGRATIONS.iter().find(|row| row.version == 129).unwrap();
    for _ in 0..2 {
        apply_migration(&mut conn, migration, |_, _| Ok(()))?;
    }

    for table in ["queue_entries", "audit_events"] {
        let pair_sql = format!("SELECT identity_incarnation,current_read_revision FROM {table}");
        let load = |row: &rusqlite::Row<'_>| {
            Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?))
        };
        assert_eq!(conn.query_row(&pair_sql, [], load)?, (None, None));
        let update = format!("UPDATE {table} SET identity_incarnation=?1,current_read_revision=?2");
        for invalid in [
            params![None::<i64>, 1],
            params![0, 1],
            params![0, None::<i64>],
            params![1, -1],
            params![1.5, 1],
            params![1, 1.5],
        ] {
            assert!(conn.execute(&update, invalid).is_err(), "{table}");
        }
        if table == "audit_events" {
            conn.execute(&update, params![3, None::<i64>])?;
            assert_eq!(conn.query_row(&pair_sql, [], load)?, (Some(3), None));
        } else {
            assert!(conn.execute(&update, params![3, None::<i64>]).is_err());
        }
        conn.execute(&update, params![3, 5])?;
        assert_eq!(conn.query_row(&pair_sql, [], load)?, (Some(3), Some(5)));
    }
    let insert = "INSERT INTO current_read_prune_tombstones VALUES ('agent',?1,?2,'existing',?3)";
    assert_eq!(conn.execute(insert, params![3, "queue", 5])?, 1);
    for invalid in [
        params![3, "queue", 5],
        params![3, "timer", 5],
        params![0, "queue", 5],
        params![4, "queue", 1.5],
    ] {
        assert!(conn.execute(insert, invalid).is_err());
    }
    Ok(())
}

#[test]
fn canonical_work_ownership_copies_bodyless_prunes_and_keeps_old_rows() -> Result<()> {
    let mut conn = Connection::open_in_memory()?;
    ensure_migration_table(&conn)?;
    conn.execute_batch(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE work_items(work_item_id TEXT PRIMARY KEY, agent_id TEXT, state TEXT NOT NULL, payload_json TEXT);
         CREATE TABLE wait_conditions(wait_condition_id TEXT PRIMARY KEY, agent_id TEXT, payload_json TEXT);
         CREATE TABLE work_item_continuations(continuation_id TEXT PRIMARY KEY, agent_id TEXT, payload_json TEXT);
         CREATE TABLE episode_continuity_seeds(seed_id TEXT PRIMARY KEY);
         CREATE TABLE execution_protocol_attempts(agent_id TEXT, payload_json TEXT);
         CREATE TABLE work_domain_records(
           agent_id TEXT, identity_incarnation INTEGER, family TEXT, record_id TEXT,
           revision INTEGER, availability TEXT
         );
         INSERT INTO work_domain_records VALUES
           ('agent', 3, 'work', 'bodyless', 41, 'pruned'),
           ('agent', 3, 'wait', 'bodyless', 42, 'pruned'),
           ('agent', 3, 'frame', 'bodyless', 43, 'pruned'),
           ('agent', 3, 'work', 'unobserved', 44, 'absent');",
    )?;
    let payload = serde_json::json!({
        "id": "existing",
        "agent_id": "agent",
        "workspace_id": "ws-test",
        "revision": 1,
        "objective": "Test work item",
        "state": "open",
        "plan_status": "draft",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
    });
    conn.execute(
        "INSERT INTO work_items (work_item_id, agent_id, state, payload_json)
         VALUES ('existing', 'agent', 'open', ?1)",
        [payload.to_string()],
    )?;
    conn.execute_batch(holon_storage::schema::INPUT_EVIDENCE_SCHEMA)?;
    let migration = MIGRATIONS.iter().find(|row| row.version == 125).unwrap();
    for _ in 0..2 {
        apply_migration(&mut conn, migration, |_, _| Ok(()))?;
    }
    let revisions = conn
        .prepare("SELECT prune_revision FROM work_prune_tombstones ORDER BY prune_revision")?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(revisions, vec![41, 42, 43]);
    assert_eq!(
        conn.query_row("SELECT count(*) FROM work_domain_records", [], |row| {
            row.get::<_, i64>(0)
        })?,
        4
    );
    assert!(conn
        .execute("UPDATE work_items SET identity_incarnation=3", [])
        .is_err());
    assert_eq!(
        conn.query_row(
            "SELECT identity_incarnation, work_publication_revision FROM work_items WHERE work_item_id='existing'",
            [],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?))
        )?,
        (None, None)
    );
    assert!(conn
        .execute(
            "UPDATE work_items SET identity_incarnation=0, work_publication_revision=1",
            []
        )
        .is_err());
    assert!(conn
        .execute(
            "UPDATE work_items SET identity_incarnation=1, work_publication_revision=0",
            []
        )
        .is_err());
    assert_eq!(
        conn.execute(
            "UPDATE work_items SET identity_incarnation=1, work_publication_revision=1 WHERE work_item_id='existing'",
            []
        )?,
        1
    );
    Ok(())
}

#[test]
fn runtime_db_schema_version_comes_from_schema_migrations() -> Result<()> {
    let connection = Connection::open_in_memory()?;
    ensure_migration_table(&connection)?;
    connection.execute(
        "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
        (
            max_known_migration_version() + 1,
            "future_test",
            Utc::now().to_rfc3339(),
        ),
    )?;

    assert_eq!(
        current_schema_version(&connection)?,
        max_known_migration_version() + 1
    );
    Ok(())
}

fn create_legacy_wait_conditions_table(
    conn: &Connection,
    include_payload_columns: bool,
) -> Result<()> {
    let extra = if include_payload_columns {
        ", wake_sources_json TEXT NOT NULL DEFAULT '[]', continuation_json TEXT"
    } else {
        ""
    };
    conn.execute_batch(&format!(
        "CREATE TABLE wait_conditions (
            wait_condition_id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL,
            work_item_id TEXT,
            status TEXT NOT NULL,
            kind TEXT NOT NULL,
            source TEXT,
            subject_ref TEXT,
            waiting_for TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            expires_at TEXT,
            resolved_at TEXT,
            cancelled_at TEXT,
            last_turn_id TEXT,
            payload_json TEXT NOT NULL{extra}
        );"
    ))?;
    Ok(())
}

fn create_legacy_work_items_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE work_items (
            work_item_id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL,
            state TEXT NOT NULL,
            objective TEXT NOT NULL,
            plan_status TEXT,
            readiness TEXT,
            revision INTEGER NOT NULL,
            current_focus INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            completed_at TEXT,
            plan_artifact_path TEXT,
            last_turn_id TEXT,
            last_message_id TEXT,
            causation_id TEXT,
            correlation_id TEXT,
            payload_json TEXT NOT NULL
        );",
    )?;
    Ok(())
}

#[test]
fn backfill_wait_condition_payload_columns_adds_skips_and_handles_missing_table() -> Result<()> {
    let now = Utc::now();
    let rich_payload = serde_json::json!({
        "id": "wc-1",
        "agent_id": "agent-a",
        "status": "active",
        "kind": "external",
        "source": "test",
        "subject_ref": "github:owner/repo#1",
        "waiting_for": "external",
        "wake_sources": [{"kind": "external_ingress", "external_trigger_id": "trigger-123"}],
        "continuation": {"action": "check_pr"},
        "created_at": now.to_rfc3339(),
        "updated_at": now.to_rfc3339()
    })
    .to_string();

    // Missing table is a clean no-op.
    backfill_wait_condition_payload_columns(&Connection::open_in_memory()?)?;

    for (
        case,
        has_columns,
        id,
        payload_json,
        existing_wake_sources,
        expected_wake,
        expected_cont,
    ) in [
        (
            "adds_columns_and_backfills",
            false,
            "wc-1",
            rich_payload.as_str(),
            None,
            "external_ingress",
            Some("check_pr"),
        ),
        (
            "preserves_existing_values",
            true,
            "wc-2",
            "{}",
            Some("[\"existing\"]"),
            "[\"existing\"]",
            None,
        ),
    ] {
        let conn = Connection::open_in_memory()?;
        create_legacy_wait_conditions_table(&conn, has_columns)?;
        if let Some(existing) = existing_wake_sources {
            conn.execute(
                "INSERT INTO wait_conditions (wait_condition_id, agent_id, status, kind, waiting_for, created_at, updated_at, payload_json, wake_sources_json)
                 VALUES (?1, 'agent-a', 'active', 'external', 'external', ?2, ?2, ?3, ?4)",
                params![id, timestamp(now), payload_json, existing],
            )?;
        } else {
            conn.execute(
                "INSERT INTO wait_conditions (wait_condition_id, agent_id, status, kind, waiting_for, created_at, updated_at, payload_json)
                 VALUES (?1, 'agent-a', 'active', 'external', 'external', ?2, ?2, ?3)",
                params![id, timestamp(now), payload_json],
            )?;
        }

        backfill_wait_condition_payload_columns(&conn)?;

        let (wake_sources, continuation): (String, Option<String>) = conn.query_row(
            "SELECT wake_sources_json, continuation_json FROM wait_conditions WHERE wait_condition_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if existing_wake_sources.is_some() {
            assert_eq!(wake_sources, expected_wake, "case={case}");
        } else {
            assert!(
                wake_sources.contains(expected_wake),
                "case={case}: expected {expected_wake:?} in {wake_sources:?}"
            );
        }
        if let Some(expected_cont) = expected_cont {
            assert!(
                continuation
                    .as_deref()
                    .is_some_and(|value| value.contains(expected_cont)),
                "case={case}: expected {expected_cont:?} in {continuation:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn backfill_work_item_recheck_columns_adds_skips_and_handles_missing_table() -> Result<()> {
    let now = Utc::now();
    let recheck_time = now + chrono::Duration::hours(1);

    // Missing table is a clean no-op.
    backfill_work_item_recheck_columns(&Connection::open_in_memory()?)?;

    let cases = [
        (
            "fills_blocked_by_and_recheck_at",
            "wi-1",
            serde_json::json!({
                "id": "wi-1",
                "agent_id": "agent-a",
                "workspace_id": "ws-test",
                "revision": 1,
                "objective": "Test work item",
                "state": "open",
                "plan_status": "draft",
                "blocked_by": "external:github:owner/repo#1",
                "recheck_at": recheck_time.to_rfc3339(),
                "created_at": now.to_rfc3339(),
                "updated_at": now.to_rfc3339()
            }),
            Some("external:github:owner/repo#1"),
            true,
        ),
        (
            "skips_when_absent",
            "wi-2",
            serde_json::json!({
                "id": "wi-2",
                "agent_id": "agent-a",
                "workspace_id": "ws-test",
                "revision": 1,
                "objective": "Test work item",
                "state": "open",
                "plan_status": "draft",
                "created_at": now.to_rfc3339(),
                "updated_at": now.to_rfc3339()
            }),
            None,
            false,
        ),
    ];

    for (case, id, payload, expected_blocked_by, expect_recheck_at) in cases {
        let conn = Connection::open_in_memory()?;
        create_legacy_work_items_table(&conn)?;
        conn.execute(
            "INSERT INTO work_items (work_item_id, agent_id, state, objective, revision, current_focus, created_at, updated_at, payload_json)
             VALUES (?1, 'agent-a', 'open', 'Test work item', 1, 0, ?2, ?2, ?3)",
            params![id, timestamp(now), payload.to_string()],
        )?;

        backfill_work_item_recheck_columns(&conn)?;

        let (blocked_by, recheck_at): (Option<String>, Option<String>) = conn.query_row(
            "SELECT blocked_by, recheck_at FROM work_items WHERE work_item_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(blocked_by.as_deref(), expected_blocked_by, "case={case}");
        if expect_recheck_at {
            assert!(
                recheck_at.as_deref().is_some_and(|value| !value.is_empty()),
                "case={case}: expected non-empty recheck_at, got {recheck_at:?}"
            );
        } else {
            assert!(recheck_at.is_none(), "case={case}");
        }
    }
    Ok(())
}

#[test]
fn workspace_usage_active_reference_indexes_supports_sparse_schemas_and_corrupt_tool_execution_history(
) -> Result<()> {
    let migration = MIGRATIONS
        .iter()
        .find(|row| {
            row.name == holon_storage::migrations::WORKSPACE_USAGE_ACTIVE_REFERENCE_INDEXES_NAME
        })
        .expect("workspace_usage_active_reference_indexes migration registered");

    // 1. Sparse schema without tool_executions / tasks / turn_records is an idempotent no-op.
    let mut sparse = Connection::open_in_memory()?;
    ensure_migration_table(&sparse)?;
    for _ in 0..2 {
        apply_migration(&mut sparse, migration, |_, _| Ok(()))?;
    }
    assert_eq!(
        sparse.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name IN (
                'idx_tool_executions_pending_candidates',
                'idx_tasks_nonterminal',
                'idx_turn_records_nonterminal'
            )",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        0
    );

    // 2. Populated schema with pre-existing corrupt tool_executions JSON migrates cleanly
    //    and keeps corrupt rows both writable and visible via the partial index.
    let mut conn = Connection::open_in_memory()?;
    ensure_migration_table(&conn)?;
    conn.execute_batch(
        "CREATE TABLE tool_executions (
            evidence_id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL,
            payload_json TEXT NOT NULL
        );
        CREATE TABLE tasks (
            task_id TEXT PRIMARY KEY,
            status TEXT NOT NULL
        );
        CREATE TABLE turn_records (
            turn_id TEXT PRIMARY KEY,
            terminal_kind TEXT
        );
        INSERT INTO tool_executions VALUES
            ('ev_done', 'alice', '{\"status\":\"success\"}'),
            ('ev_pending', 'alice', '{\"status\":\"pending\"}'),
            ('ev_corrupt', 'alice', '{not-json');
        INSERT INTO tasks VALUES
            ('task_done', 'completed'),
            ('task_live', 'running');
        INSERT INTO turn_records VALUES
            ('turn_done', 'completed'),
            ('turn_live', NULL);",
    )?;

    for _ in 0..2 {
        apply_migration(&mut conn, migration, |_, _| Ok(()))?;
    }

    // Corrupt updates/inserts remain writable after index creation.
    conn.execute(
        "INSERT INTO tool_executions VALUES ('ev_corrupt_2', 'alice', ']broken')",
        [],
    )?;

    let matched_ids: Vec<String> = conn
        .prepare(
            "SELECT evidence_id
             FROM tool_executions INDEXED BY idx_tool_executions_pending_candidates
             WHERE CASE WHEN json_valid(payload_json)
                   THEN json_extract(payload_json, '$.status') = 'pending'
                   ELSE 1 END
             ORDER BY evidence_id ASC",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        matched_ids,
        vec!["ev_corrupt", "ev_corrupt_2", "ev_pending"],
        "partial index must include pending and malformed rows while excluding completed rows"
    );

    Ok(())
}

#[test]
fn workspace_usage_agent_states_indexes_supports_sparse_schemas_and_corrupt_agent_states_history(
) -> Result<()> {
    let compat_migration = MIGRATIONS
        .iter()
        .find(|row| row.version == 155)
        .expect("migration_compatibility_declarations migration registered");
    let migration = MIGRATIONS
        .iter()
        .find(|row| {
            row.name == holon_storage::migrations::WORKSPACE_USAGE_AGENT_STATES_INDEXES_NAME
        })
        .expect("workspace_usage_agent_states_indexes migration registered");

    // 1. Sparse schema without agent_states (or missing active_workspace_id / current_run_id)
    //    is an idempotent no-op.
    let mut sparse = Connection::open_in_memory()?;
    ensure_migration_table(&sparse)?;
    apply_migration(&mut sparse, compat_migration, |_, _| Ok(()))?;
    for _ in 0..2 {
        apply_migration(&mut sparse, migration, |_, _| Ok(()))?;
    }
    sparse.execute_batch(
        "CREATE TABLE agent_states (
            agent_id TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL
        );",
    )?;
    apply_migration(&mut sparse, migration, |_, _| Ok(()))?;
    assert_eq!(
        sparse.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_agent_states_workspace_usage_candidates'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        0
    );

    // 2. Real agent_states columns with retired, column-bound undecodable,
    //    active, session, run, non-object, and corrupt JSON rows migrate
    //    idempotently and filter cleanly.
    let mut conn = Connection::open_in_memory()?;
    ensure_migration_table(&conn)?;
    apply_migration(&mut conn, compat_migration, |_, _| Ok(()))?;
    conn.execute_batch(
        "CREATE TABLE agent_states (
            agent_id TEXT PRIMARY KEY,
            active_workspace_id TEXT,
            current_run_id TEXT,
            payload_json TEXT NOT NULL
        );
        INSERT INTO agent_states VALUES
            ('subagent_retired_1', NULL, NULL, '{\"id\":\"subagent_retired_1\",\"status\":\"stopped\",\"attached_workspaces\":[\"ws_a\"]}'),
            ('subagent_retired_2', NULL, NULL, '{\"id\":\"subagent_retired_2\",\"active_workspace_entry\":null,\"worktree_session\":null,\"current_run_id\":null}'),
            ('agent_active', 'ws_a', NULL, '{\"id\":\"agent_active\",\"active_workspace_entry\":{\"workspace_id\":\"ws_a\"}}'),
            ('agent_col_ws_malformed', 'ws_a', NULL, '{\"id\":123,\"attached_workspaces\":[\"ws_a\"]}'),
            ('agent_legacy_wt', NULL, NULL, '{\"id\":\"agent_legacy_wt\",\"worktree_session\":{\"worktree_path\":\"/tmp/wt\"}}'),
            ('agent_open_run', NULL, 'run_42', '{\"id\":\"agent_open_run\",\"current_run_id\":\"run_42\"}'),
            ('agent_non_object', NULL, NULL, '[]'),
            ('agent_corrupt_pre', NULL, NULL, '{not-json');",
    )?;

    for _ in 0..2 {
        apply_migration(&mut conn, migration, |_, _| Ok(()))?;
    }

    // Corrupt updates/inserts remain writable after index creation.
    conn.execute(
        "INSERT INTO agent_states VALUES ('agent_corrupt_post', NULL, NULL, ']broken')",
        [],
    )?;

    let matched_ids: Vec<String> = conn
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
        matched_ids,
        vec![
            "agent_active",
            "agent_col_ws_malformed",
            "agent_corrupt_post",
            "agent_corrupt_pre",
            "agent_legacy_wt",
            "agent_non_object",
            "agent_open_run",
        ],
        "partial index must include column-bound, active, legacy-session, open-run, and malformed rows while excluding retired/idle subagents"
    );

    Ok(())
}

#[test]
fn workspace_state_execution_root_indexes_supports_sparse_schemas_and_corrupt_history() -> Result<()>
{
    let compat_migration = MIGRATIONS
        .iter()
        .find(|row| row.version == 155)
        .expect("migration_backward_compatibility migration registered");
    let migration = MIGRATIONS
        .iter()
        .find(|row| {
            row.name == holon_storage::migrations::WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_NAME
        })
        .expect("workspace_state_execution_root_indexes migration registered");

    // 1. Sparse schema without `execution_root_entries` (or missing columns) is a clean no-op.
    let mut sparse = Connection::open_in_memory()?;
    ensure_migration_table(&sparse)?;
    apply_migration(&mut sparse, compat_migration, |_, _| Ok(()))?;
    for _ in 0..2 {
        apply_migration(&mut sparse, migration, |_, _| Ok(()))?;
    }
    sparse.execute_batch(
        "CREATE TABLE execution_root_entries (
            execution_root_id TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL
        );",
    )?;
    apply_migration(&mut sparse, migration, |_, _| Ok(()))?;
    assert_eq!(
        sparse.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name LIKE 'idx_execution_root_entries_%'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        0
    );

    // 2. Full `execution_root_entries` schema indexes active, registrar, and malformed rows
    //    while leaving corrupt rows writable.
    let mut conn = Connection::open_in_memory()?;
    ensure_migration_table(&conn)?;
    apply_migration(&mut conn, compat_migration, |_, _| Ok(()))?;
    conn.execute_batch(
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
            ('root_active_ws', 'ws_a', '/tmp/a1', 'git_worktree_root', '2026-01-01T00:00:00Z', NULL,
             '{\"execution_root_id\":\"root_active_ws\",\"workspace_id\":\"ws_a\",\"worktree\":{\"registered_by_agent_id\":\"agent_1\"}}'),
            ('root_removed_ws', 'ws_a', '/tmp/a2', 'git_worktree_root', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z',
             '{\"execution_root_id\":\"root_removed_ws\",\"workspace_id\":\"ws_a\",\"removed_at\":\"2026-01-02T00:00:00Z\",\"worktree\":{\"registered_by_agent_id\":\"agent_1\"}}'),
            ('root_non_obj', 'ws_b', '/tmp/b1', 'git_worktree_root', '2026-01-01T00:00:00Z', NULL, '[]'),
            ('root_bad_wt', 'ws_b', '/tmp/b2', 'git_worktree_root', '2026-01-01T00:00:00Z', NULL, '{\"worktree\":123}'),
            ('root_bad_reg', 'ws_b', '/tmp/b3', 'git_worktree_root', '2026-01-01T00:00:00Z', NULL, '{\"worktree\":{\"registered_by_agent_id\":99}}'),
            ('root_corrupt_pre', 'ws_b', '/tmp/b4', 'git_worktree_root', '2026-01-01T00:00:00Z', NULL, '{broken');",
    )?;

    for _ in 0..2 {
        apply_migration(&mut conn, migration, |_, _| Ok(()))?;
    }
    conn.execute(
        "INSERT INTO execution_root_entries VALUES
            ('root_corrupt_post', 'ws_b', '/tmp/b5', 'git_worktree_root', '2026-01-01T00:00:00Z', NULL, ']corrupt')",
        [],
    )?;

    let active_ws: Vec<String> = conn
        .prepare(
            "SELECT execution_root_id
             FROM execution_root_entries INDEXED BY idx_execution_root_entries_workspace_active
             WHERE workspace_id = 'ws_a' AND removed_at IS NULL",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(active_ws, vec!["root_active_ws"]);

    let registrar_active: Vec<String> = conn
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
                   END) = 'agent_1'
               AND removed_at IS NULL",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(registrar_active, vec!["root_active_ws"]);

    let malformed: Vec<String> = conn
        .prepare(
            "SELECT execution_root_id
             FROM execution_root_entries INDEXED BY idx_execution_root_entries_malformed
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
             ORDER BY execution_root_id ASC",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        malformed,
        vec![
            "root_bad_reg",
            "root_bad_wt",
            "root_corrupt_post",
            "root_corrupt_pre",
            "root_non_obj",
        ]
    );

    Ok(())
}
