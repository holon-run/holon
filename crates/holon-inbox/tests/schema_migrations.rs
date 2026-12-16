use chrono::{DateTime, Utc};
use holon_inbox::{InboxConfig, InboxError, InboxStore, WebhookOptions};
use rusqlite::Connection;
use sha2::{Digest, Sha256};

const APPLICATION_ID: i64 = 0x4849_4e42;
const CURRENT_VERSION: i64 = 7;

fn legacy_database(conn: &Connection, version: i64) {
    // Build actual historical schemas, never by stamping a current schema.
    conn.execute_batch(include_str!("fixtures/schema_v1.sql"))
        .unwrap();
    if version >= 2 {
        conn.execute_batch(include_str!("fixtures/schema_v2_migration.sql"))
            .unwrap();
    }
    if version >= 3 {
        conn.execute_batch(include_str!("fixtures/schema_v3_migration.sql"))
            .unwrap();
    }
    if version >= 4 {
        conn.execute_batch(include_str!("fixtures/schema_v4_migration.sql"))
            .unwrap();
    }
    if version >= 5 {
        conn.execute_batch("ALTER TABLE inbox_entries ADD COLUMN wake_filter_suppressed INTEGER NOT NULL DEFAULT 0").unwrap();
    }
    if version >= 6 {
        conn.execute_batch(include_str!("../src/schema_wake_batches.sql"))
            .unwrap();
    }
    conn.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", version).unwrap();
}

fn header(conn: &Connection) -> (i64, i64) {
    (
        conn.pragma_query_value(None, "application_id", |r| r.get(0))
            .unwrap(),
        conn.pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap(),
    )
}

fn current_schema(conn: &Connection) -> Vec<String> {
    assert_eq!(header(conn), (APPLICATION_ID, CURRENT_VERSION));
    // Compare logical columns (not ordinals, which ALTER TABLE can change),
    // foreign keys, and indexes, including expressions and partial predicates.
    let mut stmt = conn
        .prepare(
            r#"SELECT json_array('column', s.name, c.name, c.type, c."notnull", c.dflt_value, c.pk, c.hidden)
               FROM sqlite_schema AS s, pragma_table_xinfo(s.name) AS c
               WHERE s.type = 'table'
               UNION ALL
               SELECT json_array('fk', s.name, f."from", f."table", f."to", f.on_update, f.on_delete)
               FROM sqlite_schema AS s, pragma_foreign_key_list(s.name) AS f
               WHERE s.type = 'table'
               UNION ALL
               SELECT json_array('index', s.name, i.name, i."unique", i.origin, c.seqno, c.name, c.coll, c.desc, d.sql)
               FROM sqlite_schema AS s, pragma_index_list(s.name) AS i, pragma_index_xinfo(i.name) AS c
               JOIN sqlite_schema AS d ON d.name = i.name
               WHERE s.type = 'table'
               ORDER BY 1"#,
        )
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn v5_gate_proves_only_the_latest_eligible_position() {
    use holon_inbox::WakeRefresh;

    for (original, generation, ack_last) in [
        ("coalesced", 2, true), // revoked generation, rows retained
        ("quiet", 1, true),     // policy changed without rotating generation
        ("quiet", 1, false),    // a proven trigger can still display both
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v5.db");
        let conn = Connection::open(&path).unwrap();
        legacy_database(&conn, 5);
        let now = "2026-01-01T00:00:00Z";
        conn.execute(
            "INSERT INTO inbox_agent_state (owner_agent_id,head_position,eligible_wake_position,unread_count,updated_at)
             VALUES ('alice',2,2,?1,?2)", rusqlite::params![if ack_last {1} else {2}, now],
        ).unwrap();
        for (position, id, policy) in [(1, "first", original), (2, "last", "coalesced")] {
            conn.execute(
                "INSERT INTO inbox_bindings (binding_id,owner_agent_id,kind,status,notify_policy,created_at,updated_at)
                 VALUES (?1,'alice','mcp_subscription','active',?2,?3,?3)",
                (id, policy, now),
            ).unwrap();
            conn.execute(
                "INSERT INTO inbox_entries (owner_agent_id,position,entry_id,binding_id,binding_generation,source,
                     event_name,summary,provenance_json,occurred_at,received_at,acked_at)
                 VALUES ('alice',?1,?2,?2,1,'mcp_subscription','changed','old event','{}',?3,?3,?4)",
                (position, id, now, (ack_last && position == 2).then_some(now)),
            ).unwrap();
        }
        conn.execute(
            "UPDATE inbox_bindings SET notify_policy='coalesced',generation=?1 WHERE binding_id='first'",
            [generation],
        ).unwrap();
        drop(conn);
        let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
        let due = store.list_due_agent_wakes(Utc::now()).unwrap().remove(0);
        let refresh = store
            .refresh_wake("alice", &due.instance, 0, 2, 10)
            .unwrap();
        if ack_last {
            assert!(matches!(
                refresh,
                WakeRefresh::LegacyUnproven { first_position: 1 }
            ));
        } else {
            assert!(matches!(refresh, WakeRefresh::Ready((2, entries)) if entries.len() == 2));
        }
    }
}

#[test]
fn historical_databases_upgrade_to_the_fresh_schema() {
    let dir = tempfile::tempdir().unwrap();
    let fresh_path = dir.path().join("fresh.db");
    let fresh = Connection::open(&fresh_path).unwrap();
    assert_eq!(header(&fresh), (0, 0));
    drop(InboxStore::open(&fresh_path, InboxConfig::default()).unwrap());
    let expected_schema = current_schema(&fresh);

    for version in 1..CURRENT_VERSION {
        let path = dir.path().join(format!("v{version}.db"));
        let conn = Connection::open(&path).unwrap();
        legacy_database(&conn, version);
        conn.execute_batch(
            "INSERT INTO inbox_bindings (binding_id, owner_agent_id, kind, status, created_at, updated_at)
                 VALUES ('old-binding', 'alice', 'mcp_subscription', 'degraded', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO inbox_entries (owner_agent_id, position, entry_id, binding_id, binding_generation, source,
                 event_name, summary, provenance_json, occurred_at, received_at)
                 VALUES ('alice', 1, 'old-entry', 'old-binding', 1, 'mcp_subscription', 'changed',
                 'old event', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
        )
        .unwrap();
        if version >= 3 {
            conn.execute(
                "UPDATE inbox_bindings SET mcp_failure_kind = 'input_contract' WHERE binding_id = 'old-binding'",
                [],
            )
            .unwrap();
        }
        if version >= 4 {
            conn.execute(
                "UPDATE inbox_entries SET entity_key = 'v1:test:42', operation_key = 'v1:test:42:write' WHERE entry_id = 'old-entry'",
                [],
            )
            .unwrap();
        }
        let historical_token = format!("tok-{:032}", 1);
        if version >= 2 {
            conn.execute_batch(
                "INSERT INTO inbox_bindings (binding_id, owner_agent_id, kind, status, created_at, updated_at)
                 VALUES ('webhook:alice:default', 'alice', 'webhook', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO inbox_webhook_tokens (binding_id, owner_agent_id, webhook_name, token_sha256,
                   token_fingerprint, token_secret, created_at, updated_at)
                 VALUES ('webhook:alice:default', 'alice', 'default', ?1, ?2, ?3, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                rusqlite::params![
                    format!("{:x}", Sha256::digest(historical_token.as_bytes())),
                    &historical_token[..16],
                    &historical_token,
                ],
            )
            .unwrap();
        }

        let mut store = InboxStore::open(&path, InboxConfig::default())
            .unwrap_or_else(|err| panic!("v{version} migration failed: {err}"));
        assert_eq!(current_schema(&conn), expected_schema, "v{version}");
        let entry: (String, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT summary, entity_key, operation_key FROM inbox_entries WHERE entry_id = 'old-entry'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(entry.0, "old event", "v{version}");
        assert_eq!(entry.1.as_deref(), (version >= 4).then_some("v1:test:42"));
        assert_eq!(
            entry.2.as_deref(),
            (version >= 4).then_some("v1:test:42:write")
        );
        let (unread, groups) = store.read_wake_preview("alice", 1, 1).unwrap();
        assert_eq!((unread, groups.len()), (1, 1), "v{version}");
        let diagnostic: Option<String> = conn
            .query_row(
                "SELECT mcp_failure_kind FROM inbox_bindings WHERE binding_id = 'old-binding'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            diagnostic.as_deref(),
            (version >= 3).then_some("input_contract")
        );
        let new_token = format!("tok-{:032}", 2);
        let webhook = store
            .ensure_webhook_binding(
                "alice",
                "default",
                WebhookOptions::default(),
                || new_token.clone(),
                DateTime::<Utc>::UNIX_EPOCH,
            )
            .unwrap();
        assert_eq!(
            webhook.token,
            if version == 1 {
                new_token
            } else {
                historical_token
            }
        );
        assert!(store
            .resolve_active_webhook_by_token(&webhook.token)
            .unwrap()
            .is_some());
        // Upgrading to v7 must never auto-migrate legacy remote_checkpoint rows
        // into inbox_source_streams.
        assert!(
            store.list_source_streams().unwrap().is_empty(),
            "v{version}"
        );
        drop(store);
        drop(InboxStore::open(&path, InboxConfig::default()).unwrap());
    }
}

#[test]
fn rejects_unknown_versions_without_relabeling_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unsupported.db");
    let conn = Connection::open(&path).unwrap();
    legacy_database(&conn, 3);
    for version in [0, CURRENT_VERSION + 1] {
        conn.pragma_update(None, "user_version", version).unwrap();
        assert!(matches!(
            InboxStore::open(&path, InboxConfig::default()),
            Err(InboxError::Invalid("not a supported inbox database"))
        ));
        assert_eq!(header(&conn), (APPLICATION_ID, version));
    }
}
