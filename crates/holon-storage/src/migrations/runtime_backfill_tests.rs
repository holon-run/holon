use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tracing_subscriber::prelude::*;

#[derive(Clone)]
struct CommitLog {
    path: PathBuf,
    seen: Arc<AtomicUsize>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CommitLog {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Committed(bool);

        impl tracing::field::Visit for Committed {
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}

            fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
                if field.name() == "committed" {
                    self.0 = value;
                }
            }
        }

        let mut committed = Committed::default();
        event.record(&mut committed);
        if committed.0 {
            // Verify that the schema record is externally visible as the event
            // is emitted, not merely when apply_migration returns.
            let reader = Connection::open(&self.path).unwrap();
            assert_eq!(current_schema_version(&reader).unwrap(), 130);
            self.seen.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[test]
fn runtime_backfill_failure_rolls_back_schema_and_migration_record() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    ensure_migration_table(&connection)?;
    let migration = Migration {
        version: 94,
        name: "explicit_episode_continuity",
        sql: "CREATE TABLE capture_probe (value TEXT NOT NULL);",
    };

    let err = apply_migration(&mut connection, &migration, |tx, step| {
        assert!(matches!(step, RuntimeBackfill::EpisodeContinuity));
        tx.execute("INSERT INTO capture_probe VALUES ('partial')", [])?;
        bail!("injected runtime backfill failure");
    })
    .unwrap_err();
    assert_eq!(err.to_string(), "injected runtime backfill failure");
    assert!(!table_exists(&connection, "capture_probe")?);
    assert_eq!(current_schema_version(&connection)?, 0);

    apply_migration(&mut connection, &migration, |tx, step| {
        assert!(matches!(step, RuntimeBackfill::EpisodeContinuity));
        tx.execute("INSERT INTO capture_probe VALUES ('complete')", [])?;
        Ok(())
    })?;
    assert_eq!(current_schema_version(&connection)?, migration.version);
    assert_eq!(
        connection.query_row("SELECT value FROM capture_probe", [], |r| r
            .get::<_, String>(0))?,
        "complete"
    );
    Ok(())
}

#[test]
fn v130_reports_commit_only_after_sqlite_makes_it_visible() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("commit-probe.sqlite");
    let mut connection = Connection::open(&path)?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    ensure_migration_table(&connection)?;
    let probes = CommitLog {
        path,
        seen: Arc::default(),
    };
    let migration = Migration {
        version: 130,
        name: "canonical_input_evidence_ownership",
        sql: "CREATE TABLE commit_parent (id INTEGER PRIMARY KEY);
              CREATE TABLE commit_child (
                 parent INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED
              );",
    };
    tracing::subscriber::with_default(tracing_subscriber::registry().with(probes.clone()), || {
        let failure = apply_migration(&mut connection, &migration, |tx, step| {
            assert!(matches!(
                step,
                RuntimeBackfill::CanonicalInputEvidenceOwnership
            ));
            // The backfill succeeds; SQLite rejects the actual COMMIT.
            tx.execute("INSERT INTO commit_child VALUES (1)", [])?;
            Ok(())
        })
        .unwrap_err();
        assert!(failure
            .to_string()
            .contains("FOREIGN KEY constraint failed"));
        assert_eq!(probes.seen.load(Ordering::Relaxed), 0);
        assert_eq!(current_schema_version(&connection)?, 0);

        apply_migration(&mut connection, &migration, |_, _| Ok(()))?;
        assert_eq!(probes.seen.load(Ordering::Relaxed), 1);
        apply_migration(&mut connection, &migration, |_, _| {
            panic!("a committed version must not run again")
        })?;
        assert_eq!(probes.seen.load(Ordering::Relaxed), 1);
        Ok(())
    })
}
