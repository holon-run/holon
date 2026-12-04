use anyhow::Result;
use tempfile::TempDir;

use super::RuntimeDb;

pub struct TempRuntimeDb {
    pub db: RuntimeDb,
    _temp_dir: TempDir,
}

impl TempRuntimeDb {
    pub fn new() -> Result<Self> {
        Self::open_in(tempfile::tempdir()?)
    }

    fn open_in(temp_dir: TempDir) -> Result<Self> {
        let db = RuntimeDb::open_and_migrate(
            temp_dir.path().join("state/runtime.sqlite"),
            temp_dir.path().join("state/runtime.lock"),
        )?;
        Ok(Self {
            db,
            _temp_dir: temp_dir,
        })
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod template {
    use std::{fs, sync::OnceLock};

    use anyhow::{anyhow, Context, Result};
    use tempfile::TempDir;

    use super::TempRuntimeDb;

    impl TempRuntimeDb {
        /// Opt in only for tests that do not exercise fresh initialization.
        pub(crate) fn from_template() -> Result<Self> {
            Self::open_in(Self::stage_template_copy()?)
        }

        pub(super) fn stage_template_copy() -> Result<TempDir> {
            let temp_dir = tempfile::tempdir()?;
            let image = Self::template_image()?;
            let state_dir = temp_dir.path().join("state");
            fs::create_dir(&state_dir)?;
            fs::write(state_dir.join("runtime.sqlite"), image)
                .context("writing private runtime DB fixture copy")?;
            Ok(temp_dir)
        }

        pub(super) fn template_image() -> Result<&'static [u8]> {
            // Cache bytes, not a TempDir (statics are never dropped), and
            // retain the first error rather than silently using a fresh DB.
            static IMAGE: OnceLock<Result<Vec<u8>, String>> = OnceLock::new();
            IMAGE
                .get_or_init(|| build_image().map_err(|error| format!("{error:#}")))
                .as_deref()
                .map_err(|error| anyhow!("building runtime DB fixture template: {error}"))
        }
    }

    fn build_image() -> Result<Vec<u8>> {
        let source = TempRuntimeDb::new()?;
        let image_path = source._temp_dir.path().join("template.sqlite");
        let image_name = image_path.to_str().context("non-UTF-8 template path")?;
        // SQLite materializes a consistent single-file backup, including
        // committed pages still in the source WAL.
        source
            .db
            .connection()?
            .execute("VACUUM INTO ?1", [image_name])
            .context("snapshotting freshly migrated runtime DB")?;
        fs::read(image_path).context("reading runtime DB fixture template")
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests {
    use std::time::Instant;

    use rusqlite::{Connection, OptionalExtension};

    use super::*;
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    };

    type SchemaRow = (String, String, String, Option<String>);

    fn schema(db: &RuntimeDb) -> Result<Vec<SchemaRow>> {
        db.with_read(|conn| {
            let mut query = conn.prepare(
                "SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name",
            )?;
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
        fn pragma(conn: &Connection, name: &str) -> rusqlite::Result<i64> {
            conn.pragma_query_value(None, name, |r| r.get(0))
        }
        let writer = db.writer.connection_mutex().lock().unwrap();
        let mode = writer.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        let settings = [
            "auto_vacuum",
            "busy_timeout",
            "foreign_keys",
            "synchronous",
            "wal_autocheckpoint",
            "mmap_size",
        ]
        .into_iter()
        .map(|name| pragma(&writer, name))
        .collect::<rusqlite::Result<_>>()?;
        Ok((mode, settings))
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
        for db in [&fresh.db, &a.db, &b.db] {
            assert!(db.with_read(|conn| Ok(conn.pragma_query_value(
                None,
                "query_only",
                |r| r.get::<_, bool>(0),
            )?))?);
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

    #[test]
    #[ignore = "manual paired timing; run in a dedicated test process"]
    fn measure_fixture_setup() -> Result<()> {
        fn fresh_us() -> Result<u128> {
            let start = Instant::now();
            let _fixture = TempRuntimeDb::new()?;
            Ok(start.elapsed().as_micros())
        }

        fn copy_us() -> Result<(u128, u128, u128)> {
            let start = Instant::now();
            let temp_dir = TempRuntimeDb::stage_template_copy()?;
            let staged = Instant::now();
            let _fixture = TempRuntimeDb::open_in(temp_dir)?;
            let end = Instant::now();
            Ok((
                (end - start).as_micros(),
                (staged - start).as_micros(),
                (end - staged).as_micros(),
            ))
        }

        let start = Instant::now();
        TempRuntimeDb::template_image()?;
        let template = start.elapsed().as_micros();
        let (first, stage, open) = copy_us()?;
        println!(
            "fixture_bootstrap,sqlite={},template_us={template},first_copy_us={first},stage_us={stage},open_us={open}",
            rusqlite::version()
        );
        fresh_us()?;
        for pair in 0..32 {
            let (fresh, (copy, stage, open)) = if pair % 2 == 0 {
                (fresh_us()?, copy_us()?)
            } else {
                let copied = copy_us()?;
                (fresh_us()?, copied)
            };
            println!("fixture_pair,{pair},{fresh},{copy},{stage},{open}");
        }
        Ok(())
    }
}
