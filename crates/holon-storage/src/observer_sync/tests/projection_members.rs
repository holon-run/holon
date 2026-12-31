use super::*;
use rusqlite::TransactionBehavior;

const SOURCES: &[&str] = &[
    "agent_identities",
    "agent_lifecycle_attachment_records",
    "agent_durability_records",
    "agent_states",
    "queue_entries",
    "audit_events",
    "audit_event_retention_watermarks",
    "runtime_sequences",
    "briefs",
    "work_items",
    "messages",
    "transcript_entries",
];

#[test]
fn ordered_borrowed_members_ignore_hidden_corruption_and_retry_in_one_view() -> Result<()> {
    let mut connection = migrated_connection()?;
    // Deliberately insert the members in the opposite order to verification.
    for id in ["z-public", "a-public", "hidden", "deleted"] {
        let tx = connection.transaction()?;
        write_identity(
            &tx,
            &AgentIdentityRecord::new(
                id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ),
        )?;
        tx.commit()?;
    }
    connection.execute_batch(
        "PRAGMA ignore_check_constraints = ON;
         UPDATE agent_identities SET ownership = 'parent_supervised', payload_json = 'null'
           WHERE agent_id = 'hidden';
         UPDATE agent_identities SET status = 'deleted', payload_json = 'null'
           WHERE agent_id = 'deleted';
         PRAGMA ignore_check_constraints = OFF;",
    )?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
    assert!(SYNC.verify_projection_snapshot_view(&transaction)?);
    for id in ["z-public", "a-public"] {
        // Valid JSON with an invalid typed State: the selected member must
        // still undergo the original per-projection assembly validation.
        transaction.execute(
            "INSERT INTO agent_states (agent_id, status, updated_at, payload_json)
             VALUES (?1, 'stopped', '2026-01-01T00:00:00Z', 'null')",
            [id],
        )?;
    }
    let error = SYNC
        .verify_projection_snapshot_view(&transaction)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("unreadable projection agent state payload for a-public"),
        "{error:#}"
    );
    transaction.execute("DELETE FROM agent_states WHERE agent_id = 'a-public'", [])?;
    let error = SYNC
        .verify_projection_snapshot_view(&transaction)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("unreadable projection agent state payload for z-public"),
        "{error:#}"
    );
    transaction.execute("DELETE FROM agent_states WHERE agent_id = 'z-public'", [])?;
    assert!(SYNC.verify_projection_snapshot_view(&transaction)?);
    transaction.rollback()?;
    assert!(connection.is_autocommit());
    assert!(SYNC.verify_projection_snapshot_view(&connection)?);
    Ok(())
}

#[test]
fn empty_members_still_require_metadata_and_every_projection_source() -> Result<()> {
    let mut connection = migrated_connection()?;
    assert!(SYNC.verify_projection_snapshot_view(&connection)?);
    for key in [
        "runtime_id",
        "event_log_epoch",
        "visibility_policy_generation",
    ] {
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM runtime_metadata WHERE key = ?1", [key])?;
        let error = SYNC
            .verify_projection_snapshot_view(&transaction)
            .unwrap_err();
        assert!(format!("{error:#}").contains(key), "{error:#}");
        transaction.rollback()?;
    }
    let transaction = connection.transaction()?;
    transaction.execute(
        "UPDATE runtime_metadata SET value = 'not-a-generation'
         WHERE key = 'visibility_policy_generation'",
        [],
    )?;
    let error = SYNC
        .verify_projection_snapshot_view(&transaction)
        .unwrap_err();
    assert!(format!("{error:#}").contains("invalid visibility policy generation"));
    transaction.rollback()?;
    assert!(SYNC.verify_projection_snapshot_view(&connection)?);

    // The source-presence gate must run before attempting metadata or rows.
    let connection = Connection::open_in_memory()?;
    for table in SOURCES {
        connection.execute_batch(&format!("CREATE TABLE {table} (unused INTEGER)"))?;
    }
    for table in SOURCES {
        connection.execute_batch(&format!("DROP TABLE {table}"))?;
        assert!(
            !SYNC.verify_projection_snapshot_view(&connection)?,
            "{table}"
        );
        connection.execute_batch(&format!("CREATE TABLE {table} (unused INTEGER)"))?;
    }
    Ok(())
}

#[test]
fn empty_members_validate_original_roster_columns_and_retry_after_rollback() -> Result<()> {
    let mut connection = migrated_connection()?;
    for (table, columns) in [
        (
            "agent_identities",
            &[
                "agent_id",
                "payload_json",
                "status",
                "ownership",
                "kind",
                "parent_agent_id",
                "delegated_from_task_id",
            ][..],
        ),
        (
            "runtime_sequences",
            &["domain", "scope_key", "last_value"][..],
        ),
        (
            "audit_event_retention_watermarks",
            &["scope_key", "oldest_retained_seq"][..],
        ),
        (
            "briefs",
            &[
                "agent_id",
                "evidence_id",
                "created_event_seq",
                "created_at",
                "preview",
            ][..],
        ),
        ("agent_states", &["agent_id", "payload_json"][..]),
        ("queue_entries", &["agent_id", "status"][..]),
        ("messages", &["agent_id", "created_at", "evidence_id"][..]),
        (
            "transcript_entries",
            &["agent_id", "created_at", "evidence_id"][..],
        ),
    ] {
        for column in columns {
            let transaction = connection.transaction()?;
            if matches!(table, "messages" | "transcript_entries") {
                let remaining = ["evidence_id", "agent_id", "created_at"]
                    .into_iter()
                    .filter(|candidate| candidate != column)
                    .map(|name| format!("{name} TEXT"))
                    .collect::<Vec<_>>()
                    .join(", ");
                transaction.execute_batch(&format!(
                    "DROP TABLE {table};
                     CREATE TABLE {table} ({remaining});"
                ))?;
            } else {
                transaction.execute_batch(&format!(
                    "ALTER TABLE {table} RENAME COLUMN {column} TO saved_{column}"
                ))?;
            }
            let before: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM observer_sync_capability_verifications",
                [],
                |row| row.get(0),
            )?;
            let error = SYNC
                .verify_projection_snapshot_view(&transaction)
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("no such column"),
                "{table}.{column}: {error:#}"
            );
            let after: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM observer_sync_capability_verifications",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(before, after);
            transaction.rollback()?;
            assert!(connection.is_autocommit());
            assert!(SYNC.verify_projection_snapshot_view(&connection)?);
        }
    }
    Ok(())
}

#[test]
fn persistent_independent_sql_excludes_null_ownership_children_and_ephemeral_independents(
) -> Result<()> {
    let mut connection = migrated_connection()?;
    let tx = connection.transaction()?;

    // 1. Standard persistent independent agent -> included.
    let persistent = AgentIdentityRecord::new(
        "independent-persistent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    write_identity(&tx, &persistent)?;

    // 2. Internal ephemeral independent runtime (legacy durability field) -> excluded.
    let mut legacy_ephemeral = AgentIdentityRecord::new(
        "independent-legacy-ephemeral",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    legacy_ephemeral.durability = Some(holon_domain::AgentDurability::Ephemeral);
    write_identity(&tx, &legacy_ephemeral)?;

    // 3. Canonical ephemeral independent runtime -> excluded.
    let canonical_ephemeral = AgentIdentityRecord::new(
        "independent-canonical-ephemeral",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    write_identity(&tx, &canonical_ephemeral)?;
    tx.execute(
        "INSERT INTO agent_durability_records (agent_id, revision, durability, created_at, payload_json)
         VALUES ('independent-canonical-ephemeral', 1, 'ephemeral', '2026-01-01T00:00:00Z', '{}')",
        [],
    )?;

    // 4. Legacy child with NULL ownership -> excluded (mirrors AgentIdentityRecord::ownership()).
    let mut legacy_null_child = AgentIdentityRecord::new(
        "legacy-null-ownership-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("independent-persistent".into()),
        Some("task-1".into()),
    );
    legacy_null_child.ownership = None;
    write_identity(&tx, &legacy_null_child)?;
    tx.execute(
        "UPDATE agent_identities SET ownership = NULL WHERE agent_id = 'legacy-null-ownership-child'",
        [],
    )?;

    tx.commit()?;

    let mut stmt = connection.prepare(AGENT_ROSTER_IDENTITIES_SQL)?;
    let selected: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(selected, vec!["independent-persistent".to_string()]);
    Ok(())
}

#[test]
fn evidence_id_type_probes_use_primary_key_index_and_reject_null_blob_and_numeric_values(
) -> Result<()> {
    let mut connection = migrated_connection()?;
    for (table, sql) in [
        ("messages", MESSAGES_NON_TEXT_EVIDENCE_ID_SQL),
        (
            "transcript_entries",
            TRANSCRIPT_ENTRIES_NON_TEXT_EVIDENCE_ID_SQL,
        ),
    ] {
        let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let details = statement
            .query_map([], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(
            details
                .iter()
                .filter(|detail| detail.contains("SEARCH"))
                .count()
                == 3,
            "{table}: {details:?}"
        );
        assert!(
            details.iter().all(|detail| {
                !detail.contains(&format!("SCAN {table}"))
                    && (!detail.contains("SEARCH") || detail.contains("USING COVERING INDEX"))
            }),
            "{table}: {details:?}"
        );
    }

    // Valid edge-case UTF-8 text IDs must pass on both tables.
    for id in ["", "\0", "ev-1", "zzz\u{10ffff}"] {
        connection.execute(
            "INSERT INTO messages (evidence_id, agent_id, created_at, kind, payload_json)
             VALUES (?1, 'alpha', '2026-01-01T00:00:00Z', 'user_input', '{}')",
            [id],
        )?;
        connection.execute(
            "INSERT INTO transcript_entries (evidence_id, agent_id, created_at, kind, payload_json)
             VALUES (?1, 'alpha', '2026-01-01T00:00:00Z', 'user_message', '{}')",
            [id],
        )?;
    }
    assert!(SYNC.verify_projection_snapshot_view(&connection)?);
    assert!(connection.is_autocommit());

    // NULL and BLOB evidence_id values must fail whole-table verification even with zero active members,
    // and autocommit must be restored after every failure.
    for (label, literal, expected_class) in [
        ("null", "NULL", "null"),
        ("empty_blob", "X''", "blob"),
        ("nul_blob", "X'00'", "blob"),
        ("ascii_blob", "X'616263'", "blob"),
        ("invalid_utf8_blob", "X'fffe'", "blob"),
    ] {
        for (table, kind) in [
            ("messages", "user_input"),
            ("transcript_entries", "user_message"),
        ] {
            connection.execute_batch(&format!(
                "INSERT INTO {table} (evidence_id, agent_id, created_at, kind, payload_json)
                 VALUES ({literal}, 'inactive-agent', '2026-01-01T00:00:00Z', '{kind}', '{{}}')"
            ))?;
            let error = SYNC
                .verify_projection_snapshot_view(&connection)
                .unwrap_err();
            assert!(
                connection.is_autocommit(),
                "autocommit leaked after {table} {label}"
            );
            assert!(
                format!("{error:#}").contains(&format!(
                    "unreadable {table} evidence_id storage class {expected_class}"
                )),
                "{table} {label}: {error:#}"
            );
            if literal == "NULL" {
                connection
                    .execute_batch(&format!("DELETE FROM {table} WHERE evidence_id IS NULL"))?;
            } else {
                connection.execute_batch(&format!(
                    "DELETE FROM {table} WHERE typeof(evidence_id) = 'blob'"
                ))?;
            }
            assert!(SYNC.verify_projection_snapshot_view(&connection)?);
            assert!(connection.is_autocommit());
        }
    }

    // Numeric storage classes (INTEGER / REAL) stored in an un-affinitized evidence_id column
    // must also be rejected and leave autocommit intact.
    for (table, sql) in [
        ("messages", MESSAGES_NON_TEXT_EVIDENCE_ID_SQL),
        (
            "transcript_entries",
            TRANSCRIPT_ENTRIES_NON_TEXT_EVIDENCE_ID_SQL,
        ),
    ] {
        let tx = connection.transaction()?;
        tx.execute_batch(&format!(
            "DROP TABLE {table};
             CREATE TABLE {table} (
               evidence_id PRIMARY KEY,
               agent_id TEXT NOT NULL,
               created_at TEXT NOT NULL
             );"
        ))?;
        for (literal, expected_class) in [("0", "integer"), ("-42", "integer"), ("3.5", "real")] {
            tx.execute_batch(&format!(
                "INSERT INTO {table} (evidence_id, agent_id, created_at)
                 VALUES ({literal}, 'inactive-agent', '2026-01-01T00:00:00Z')"
            ))?;
            let err = verify_evidence_id_text_storage(&tx, table, sql).unwrap_err();
            assert!(
                format!("{err:#}").contains(&format!(
                    "unreadable {table} evidence_id storage class {expected_class}"
                )),
                "{table} {literal}: {err:#}"
            );
            tx.execute_batch(&format!("DELETE FROM {table}"))?;
        }
        assert!(SYNC.verify_projection_snapshot_view(&tx)?);
        assert!(!tx.is_autocommit());
        tx.rollback()?;
        assert!(connection.is_autocommit());
    }
    Ok(())
}

#[test]
fn projection_verification_skips_latest_conversation_sorts_and_holds_one_deferred_read_view(
) -> Result<()> {
    thread_local! {
        static TRACED_SQL: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    fn record_traced_sql(sql: &str) {
        TRACED_SQL.with(|log| log.borrow_mut().push(sql.to_string()));
    }

    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("projection_view.sqlite");
    let mut verifier = crate::connection::open_connection(&db_path, &NO_DIAGNOSTICS)?;
    crate::connection::configure_persistent_database(&verifier)?;
    crate::migrations::migrate(&mut verifier, |_, _| Ok(()))?;
    seed_runtime_metadata(&verifier)?;

    for id in ["a-public", "z-public"] {
        let tx = verifier.transaction()?;
        write_identity(
            &tx,
            &AgentIdentityRecord::new(
                id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ),
        )?;
        tx.execute(
            "INSERT INTO messages (evidence_id, agent_id, created_at, kind, payload_json)
             VALUES (?1, ?2, '2026-01-02T00:00:00Z', 'user_input', '{}')",
            rusqlite::params![format!("msg-{id}"), id],
        )?;
        tx.execute(
            "INSERT INTO transcript_entries (evidence_id, agent_id, created_at, kind, payload_json)
             VALUES (?1, ?2, '2026-01-03T00:00:00Z', 'user_message', '{}')",
            rusqlite::params![format!("tx-{id}"), id],
        )?;
        tx.commit()?;
    }

    // 1. SQL statement trace proves verify_projection_snapshot_view never executes the
    //    per-agent ORDER BY created_at DESC conversation anchor queries, while runtime
    //    collect_agent_projection_anchors still executes them and returns exact IDs.
    TRACED_SQL.with(|log| log.borrow_mut().clear());
    verifier.trace(Some(record_traced_sql));
    assert!(SYNC.verify_projection_snapshot_view(&verifier)?);
    assert!(verifier.is_autocommit());
    TRACED_SQL.with(|log| {
        let statements = log.borrow();
        assert!(
            !statements.iter().any(|sql| {
                (sql.contains("FROM messages") || sql.contains("FROM transcript_entries"))
                    && sql.contains("ORDER BY created_at DESC")
            }),
            "unexpected conversation latest-anchor sort during verification: {statements:?}"
        );
    });
    TRACED_SQL.with(|log| log.borrow_mut().clear());
    let runtime_snapshot = SYNC.collect_agent_projection_anchors(&verifier, "a-public")?;
    verifier.trace(None);
    let row = runtime_snapshot.row.expect("active member row");
    assert_eq!(row.latest_message_id.as_deref(), Some("msg-a-public"));
    assert_eq!(
        row.latest_transcript_entry_id.as_deref(),
        Some("tx-a-public")
    );
    TRACED_SQL.with(|log| {
        let statements = log.borrow();
        assert!(
            statements.iter().any(
                |sql| sql.contains("FROM messages") && sql.contains("ORDER BY created_at DESC")
            ),
            "{statements:?}"
        );
        assert!(
            statements.iter().any(|sql| {
                sql.contains("FROM transcript_entries") && sql.contains("ORDER BY created_at DESC")
            }),
            "{statements:?}"
        );
    });

    // 2. Concurrent writer commit mid-verification proves verify_projection_snapshot_view
    //    holds one consistent DEFERRED read view across member iteration and restores autocommit.
    let writer = crate::connection::open_connection(&db_path, &NO_DIAGNOSTICS)?;
    let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let writer_thread = std::thread::spawn(move || -> Result<()> {
        req_rx.recv().expect("receive concurrent write trigger");
        writer.execute(
            "INSERT INTO agent_states (agent_id, status, updated_at, payload_json)
             VALUES ('z-public', 'stopped', '2026-01-01T00:00:00Z', 'null')",
            [],
        )?;
        done_tx.send(()).expect("ack concurrent write");
        Ok(())
    });
    let done_rx = std::sync::Mutex::new(done_rx);
    TRACED_SQL.with(|log| log.borrow_mut().clear());
    verifier.trace(Some(record_traced_sql));
    let concurrent_committed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let concurrent_committed_hook = std::sync::Arc::clone(&concurrent_committed);
    verifier.progress_handler(
        1,
        Some(move || {
            let snapshot_started = TRACED_SQL.with(|log| {
                log.borrow()
                    .iter()
                    .any(|sql| sql.contains("FROM agent_identities"))
            });
            if snapshot_started
                && !concurrent_committed_hook.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                req_tx.send(()).expect("signal concurrent writer");
                done_rx
                    .lock()
                    .unwrap()
                    .recv()
                    .expect("wait for concurrent writer commit");
            }
            false
        }),
    );
    assert!(SYNC.verify_projection_snapshot_view(&verifier)?);
    verifier.progress_handler(0, None::<fn() -> bool>);
    verifier.trace(None);
    writer_thread.join().expect("writer thread join")?;
    assert!(concurrent_committed.load(std::sync::atomic::Ordering::SeqCst));
    assert!(verifier.is_autocommit());

    // A fresh verification view now observes the committed corrupt state, fails, and still restores autocommit.
    let error = SYNC.verify_projection_snapshot_view(&verifier).unwrap_err();
    assert!(
        format!("{error:#}").contains("unreadable projection agent state payload for z-public"),
        "{error:#}"
    );
    assert!(verifier.is_autocommit());
    Ok(())
}

#[test]
fn deferred_read_view_commit_failure_rolls_back_to_autocommit_and_preserves_caller_tx() -> Result<()>
{
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};

    fn deny_commit(context: AuthContext<'_>) -> Authorization {
        match context.action {
            // rusqlite 0.31 maps SQLite's `"COMMIT"` action string to `TransactionOperation::Unknown`
            // while mapping `"BEGIN"` and `"ROLLBACK"` to `Begin` and `Rollback`.
            AuthAction::Transaction {
                operation: TransactionOperation::Unknown | TransactionOperation::Release,
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }
    }

    let mut connection = migrated_connection()?;
    assert!(connection.is_autocommit());

    // 1. Owned deferred read view: if `COMMIT` fails while still inside the transaction,
    //    `Drop` must execute `ROLLBACK` so `connection.is_autocommit()` is restored.
    connection.authorizer(Some(deny_commit));
    let error = SYNC
        .verify_projection_snapshot_view(&connection)
        .unwrap_err();
    assert!(
        connection.is_autocommit(),
        "commit failure leaked open transaction: {error:#}"
    );
    connection.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    assert!(SYNC.verify_projection_snapshot_view(&connection)?);
    assert!(connection.is_autocommit());

    // 2. Caller-owned transaction: `DeferredReadViewGuard` must neither commit nor roll back
    //    the outer transaction.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
    transaction.authorizer(Some(deny_commit));
    assert!(SYNC.verify_projection_snapshot_view(&transaction)?);
    assert!(!transaction.is_autocommit());
    transaction.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    transaction.rollback()?;
    assert!(connection.is_autocommit());
    Ok(())
}
