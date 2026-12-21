use rusqlite::OptionalExtension;

use super::*;
use crate::types::{
    AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
};

type SchemaRow = (String, String, String, Option<String>);

fn schema(db: &RuntimeDb) -> Result<Vec<SchemaRow>> {
    db.with_read(|conn| {
        let mut query = conn
            .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

fn migrations(db: &RuntimeDb) -> Result<Vec<(i64, String)>> {
    db.with_read(|conn| {
        // Applied timestamps are expected to differ between fresh opens.
        let mut query =
            conn.prepare("SELECT version, name FROM schema_migrations ORDER BY version")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

fn writer_config(db: &RuntimeDb) -> Result<(String, Vec<i64>)> {
    let writer = db.writer.connection_mutex().lock().unwrap();
    let mode = writer.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    let settings = [
        "auto_vacuum",
        "busy_timeout",
        "cache_size",
        "foreign_keys",
        "query_only",
        "synchronous",
        "wal_autocheckpoint",
        "mmap_size",
    ]
    .into_iter()
    .map(|name| writer.pragma_query_value(None, name, |r| r.get(0)))
    .collect::<rusqlite::Result<_>>()?;
    Ok((mode, settings))
}

fn reader_query_only(db: &RuntimeDb) -> Result<bool> {
    // The pooled reader's authorizer allows only this PRAGMA.
    db.with_read(|conn| Ok(conn.pragma_query_value(None, "query_only", |r| r.get(0))?))
}

const KEY: &str = "template-fixture-isolation";

fn identity(db: &RuntimeDb) -> Result<Option<AgentIdentityRecord>> {
    db.with_read(|conn| {
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                [KEY],
                |row| row.get(0),
            )
            .optional()?;
        Ok(payload
            .map(|payload| serde_json::from_str(&payload))
            .transpose()?)
    })
}

fn write_identity(db: &RuntimeDb, name: &str) -> Result<()> {
    let mut record = AgentIdentityRecord::new(
        KEY,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    record.name = Some(name.into());
    db.agent_identities().upsert(&record)
}

#[test]
fn template_matches_fresh_and_copies_are_isolated() -> Result<()> {
    let fresh = TempRuntimeDb::new()?;
    let a = TempRuntimeDb::from_template()?;
    let b = TempRuntimeDb::from_template()?;
    assert_ne!(a.db.path(), b.db.path());
    assert_ne!(a.db.lock_path(), b.db.lock_path());
    assert_eq!(schema(&a.db)?, schema(&fresh.db)?);
    assert_eq!(migrations(&a.db)?, migrations(&fresh.db)?);
    assert_eq!(writer_config(&a.db)?, writer_config(&fresh.db)?);
    let fresh_reader_query_only = reader_query_only(&fresh.db)?;
    assert!(fresh_reader_query_only);
    assert!(identity(&fresh.db)?.is_none());
    for db in [&a.db, &b.db] {
        assert_eq!(reader_query_only(db)?, fresh_reader_query_only);
        assert!(identity(db)?.is_none());
    }

    write_identity(&a.db, "first")?;
    assert!(identity(&b.db)?.is_none());
    write_identity(&b.db, "second")?;
    assert_eq!(
        identity(&a.db)?.and_then(|record| record.name).as_deref(),
        Some("first")
    );
    assert_eq!(
        identity(&b.db)?.and_then(|record| record.name).as_deref(),
        Some("second")
    );
    assert!(identity(&TempRuntimeDb::from_template()?.db)?.is_none());
    Ok(())
}
