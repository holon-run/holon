use super::*;
use holon_storage::write_callback_phases::WriteCallbackPhases;
use rusqlite::Connection;
use std::sync::mpsc;
use std::time::Duration;

struct Fixture {
    _directory: tempfile::TempDir,
    db: RuntimeDb,
    path: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("runtime.sqlite");
        let db = RuntimeDb::open_and_migrate(path.clone(), directory.path().join("runtime.lock"))?;
        Ok(Self {
            _directory: directory,
            db,
            path,
        })
    }
}

/// A DEFERRED callback that reads first and then writes loses the read-to-write
/// upgrade when another connection holds the write lock. SQLite returns plain
/// `SQLITE_BUSY` (5) immediately instead of invoking the busy handler, exactly
/// as the release E2E log showed (`sqlite_code=5`, `elapsed_ms=0`). The
/// deferred-first contract must replay that definitely-not-committed rejection
/// on the immediate path, which waits for the competing writer and commits.
#[test]
fn deferred_upgrade_plain_busy_retries_on_immediate_path_and_commits() -> Result<()> {
    let fixture = Fixture::new()?;
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let path = fixture.path.clone();
    let holder = std::thread::spawn(move || -> Result<()> {
        let connection = Connection::open(&path)?;
        connection.busy_timeout(Duration::ZERO)?;
        connection.execute_batch("BEGIN IMMEDIATE")?;
        locked_tx.send(())?;
        let _ = release_rx.recv_timeout(Duration::from_secs(10));
        connection.execute_batch("COMMIT")?;
        Ok(())
    });
    locked_rx.recv_timeout(Duration::from_secs(10))?;

    let attempts = std::cell::Cell::new(0u32);
    let first_extended_code = std::cell::Cell::new(None);
    let result = fixture.db.transaction_deferred_first_with_callback_phases(
        RuntimeDbWriteContext::sync("runtime_db.deferred_retry_test", "runtime_metadata"),
        Some(&WriteCallbackPhases::default()),
        |tx| {
            let attempt = attempts.get() + 1;
            attempts.set(attempt);
            // This read is what makes the following write a read-to-write
            // upgrade rather than the first statement of the transaction.
            let _: i64 = tx.query_row("SELECT COUNT(*) FROM runtime_metadata", [], |row| {
                row.get(0)
            })?;
            let write = tx.execute(
                "INSERT INTO runtime_metadata(key,value,created_at,updated_at) \
                 VALUES('deferred-retry-test','ok','now','now')",
                [],
            );
            match (attempt, write) {
                (1, Err(error)) => {
                    first_extended_code
                        .set(error.sqlite_error().map(|sqlite| sqlite.extended_code));
                    let _ = release_tx.send(());
                    Err(error.into())
                }
                (1, Ok(_)) => {
                    let _ = release_tx.send(());
                    anyhow::bail!("deferred upgrade unexpectedly acquired the write lock")
                }
                (2, Ok(1)) => Ok(()),
                (attempt, other) => {
                    anyhow::bail!("unexpected deferred retry attempt {attempt}: {other:?}")
                }
            }
        },
    );
    let _ = release_tx.send(());
    holder.join().expect("holder thread panicked")?;
    result?;
    assert_eq!(
        attempts.get(),
        2,
        "the deferred rejection must be retried once"
    );
    assert_eq!(
        first_extended_code.get(),
        Some(rusqlite::ffi::SQLITE_BUSY),
        "the deferred upgrade must fail with plain SQLITE_BUSY, not only 517"
    );
    Ok(())
}

#[test]
fn completed_queue_settlement_keeps_deferred_snapshot_fallback_without_replaying_plain_busy(
) -> Result<()> {
    let fixture = Fixture::new()?;
    for fallback_busy in [false, true] {
        let mut attempts = 0;
        let result = fixture.db.transaction_for_completed_queue_settlement(
            RuntimeDbWriteContext::sync(
                "runtime_db.prepared_input.queue_settle",
                "runtime_metadata",
            ),
            &WriteCallbackPhases::default(),
            |_| {
                attempts += 1;
                let code = match attempts {
                    1 => rusqlite::ffi::SQLITE_BUSY_SNAPSHOT,
                    2 if fallback_busy => rusqlite::ffi::SQLITE_BUSY,
                    2 => return Ok(()),
                    _ => anyhow::bail!("unexpected replay of plain BUSY by the writer"),
                };
                Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None).into())
            },
        );
        assert_eq!(attempts, 2, "only the snapshot rejection gets a fallback");
        if fallback_busy {
            let error = result.unwrap_err();
            assert_eq!(
                persistence::sqlite_extended_code(&error),
                Some(rusqlite::ffi::SQLITE_BUSY)
            );
            assert_eq!(
                persistence_certainty(&error),
                Some(PersistenceCertainty::DefinitelyNotCommitted)
            );
        } else {
            result?;
        }
    }
    Ok(())
}
