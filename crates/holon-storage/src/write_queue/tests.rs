use std::fs;

use tempfile::tempdir;

use super::*;
use crate::connection::configure_persistent_database;

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut path = db_path.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

#[test]
fn sidecar_divergence_quarantines_writer_without_reconcile() -> Result<()> {
    let directory = tempdir()?;
    let db_path = directory.path().join("runtime.sqlite");
    let connection = open_connection(&db_path, &crate::diagnostics::NO_DIAGNOSTICS)?;
    configure_persistent_database(&connection)?;
    connection.execute_batch(
        "CREATE TABLE values_seen(value INTEGER NOT NULL);
             INSERT INTO values_seen(value) VALUES (1);",
    )?;
    let writer = RuntimeDbWriter::open(db_path.clone(), connection)?;
    let wal_path = sidecar_path(&db_path, "-wal");

    fs::remove_file(&wal_path)?;
    let first_error = writer
        .append_wait_once::<()>(|_| panic!("quarantined writer must not begin a transaction"))
        .expect_err("deleted-open WAL must quarantine the writer");
    assert!(first_error
        .chain()
        .any(|source| source.is::<RuntimeDbProtectionError>()));
    let first_status = writer.protection_status();
    assert_eq!(first_status.state, RuntimeDbProtectionState::Quarantined);
    assert!(first_status
        .evidence
        .as_deref()
        .is_some_and(|evidence| evidence.contains("deleted-open sidecar")));
    assert!(!wal_path.exists(), "quarantine must not recreate the WAL");

    let second_error = writer
        .open_connection()
        .expect_err("quarantined writer must reject new connections");
    assert!(second_error
        .chain()
        .any(|source| source.is::<RuntimeDbProtectionError>()));
    assert_eq!(writer.protection_status(), first_status);
    assert!(!wal_path.exists(), "quarantine must remain fail-stop");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn bound_canonical_path_unifies_writer_and_late_or_rebuilt_readers_until_stop_and_rebind(
) -> Result<()> {
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;

    use crate::diagnostics::NO_DIAGNOSTICS;
    use crate::read_block::ReadOrigin;
    use crate::reader_pool::RuntimeDbReaderPool;

    let directory = tempdir()?;
    let dir_a = directory.path().join("dir-a");
    let dir_b = directory.path().join("dir-b");
    fs::create_dir_all(&dir_a)?;
    fs::create_dir_all(&dir_b)?;

    let db_a = dir_a.join("runtime.sqlite");
    let db_b = dir_b.join("runtime.sqlite");
    let seed_a = open_connection(&db_a, &NO_DIAGNOSTICS)?;
    configure_persistent_database(&seed_a)?;
    seed_a.execute_batch("CREATE TABLE items(v INTEGER); INSERT INTO items VALUES (11);")?;
    drop(seed_a);

    let seed_b = open_connection(&db_b, &NO_DIAGNOSTICS)?;
    configure_persistent_database(&seed_b)?;
    seed_b.execute_batch("CREATE TABLE items(v INTEGER); INSERT INTO items VALUES (99);")?;
    drop(seed_b);

    let link_dir = directory.path().join("active");
    symlink(&dir_a, &link_dir)?;
    let via_link = link_dir.join("runtime.sqlite");
    let canonical_a = db_a.canonicalize()?;
    let canonical_b = db_b.canonicalize()?;

    // 1. Reject a writer handle opened on a different path even if it shares the exact
    // same `(dev, ino)` via hardlink, preventing mixed WAL namespaces.
    {
        let hardlink_dir = directory.path().join("hardlink-peer");
        fs::create_dir_all(&hardlink_dir)?;
        let hardlink_db = hardlink_dir.join("runtime.sqlite");
        fs::hard_link(&canonical_a, &hardlink_db)?;
        let wrong_path_conn = Connection::open(&hardlink_db)?;
        let err =
            RuntimeDbWriter::open_starting(via_link.clone(), wrong_path_conn, &NO_DIAGNOSTICS)
                .err()
                .expect("writer connection opened on non-bound path must be rejected");
        assert!(err
            .chain()
            .any(|source| source.is::<RuntimeDbProtectionError>()));
        assert!(format!("{err:#}").contains("differs from bound canonical path"));
    }

    // 2. Bind writer + reader pool via symlink alias `active/runtime.sqlite` -> `dir-a`.
    let conn_a = open_connection(&via_link, &NO_DIAGNOSTICS)?;
    configure_persistent_database(&conn_a)?;
    let writer = RuntimeDbWriter::open(via_link.clone(), conn_a)?;
    assert_eq!(writer.bound_path(), canonical_a.as_path());
    let pool = RuntimeDbReaderPool::with_capacity(Arc::clone(writer.state()), 2, "ordinary");

    let initial: Vec<i64> = pool.with_read_at(ReadOrigin::UNKNOWN, |conn| {
        assert_eq!(conn.path().map(Path::new), Some(canonical_a.as_path()));
        let mut stmt = conn.prepare("SELECT v FROM items ORDER BY v")?;
        let rows = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(rows)
    })?;
    assert_eq!(initial, vec![11]);
    assert_eq!(pool.stats().connections_opened, 1);

    // 3. Atomically retarget `active` from `dir-a` to `dir-b` while live.
    // Live path redirection is unsupported: writer, existing readers, late lazy
    // readers, rebuilt readers, and WAL/SHM checks all stay pinned to `canonical_a`.
    let replacement_link = directory.path().join("active-next");
    symlink(&dir_b, &replacement_link)?;
    fs::rename(&replacement_link, &link_dir)?;
    assert_eq!(via_link.canonicalize()?, canonical_b);

    writer.ensure_protected()?;
    writer.append_wait_once(|tx| {
        tx.execute("INSERT INTO items VALUES (22)", [])?;
        Ok(())
    })?;

    // Hold reader #1 busy so the pool must lazily open reader #2 AFTER `active` -> `dir-b`.
    let (held_tx, held_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let pool_holder = pool.clone();
    let holder_expected_a = canonical_a.clone();
    let holder = std::thread::spawn(move || -> Result<Vec<i64>> {
        pool_holder.with_read_at(ReadOrigin::UNKNOWN, |conn| {
            assert_eq!(
                conn.path().map(Path::new),
                Some(holder_expected_a.as_path())
            );
            held_tx.send(())?;
            release_rx.recv_timeout(Duration::from_secs(5))?;
            let mut stmt = conn.prepare("SELECT v FROM items ORDER BY v")?;
            let rows = stmt
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            Ok(rows)
        })
    });
    held_rx.recv_timeout(Duration::from_secs(5))?;

    let expected_a = canonical_a.clone();
    let late_reader_values: Vec<i64> = pool.with_read_at(ReadOrigin::UNKNOWN, move |conn| {
        assert_eq!(
            conn.path().map(Path::new),
            Some(expected_a.as_path()),
            "late reader opened after symlink retarget must still use bound canonical path"
        );
        let mut stmt = conn.prepare("SELECT v FROM items ORDER BY v")?;
        let rows = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(rows)
    })?;
    assert_eq!(late_reader_values, vec![11, 22]);
    assert_eq!(pool.stats().connections_opened, 2);
    release_tx.send(())?;
    assert_eq!(holder.join().expect("holder thread")?, vec![11, 22]);

    // Force both pooled connections to be discarded (unfinished transactions) so
    // the next checkout must physically rebuild connection #3 after the symlink retarget.
    for _ in 0..2 {
        let _ = pool.with_read_at(ReadOrigin::UNKNOWN, |conn| {
            conn.execute_batch("BEGIN")?;
            Ok(())
        });
    }
    assert_eq!(pool.stats().current_connections, 0);
    let expected_a = canonical_a.clone();
    let rebuilt_values: Vec<i64> = pool.with_read_at(ReadOrigin::UNKNOWN, move |conn| {
        assert_eq!(conn.path().map(Path::new), Some(expected_a.as_path()));
        let mut stmt = conn.prepare("SELECT v FROM items ORDER BY v")?;
        let rows = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(rows)
    })?;
    assert_eq!(rebuilt_values, vec![11, 22]);
    assert_eq!(pool.stats().connections_opened, 3);

    // 4. Stop (drop) the old instance and restart via `via_link`: the new instance
    // rebinds cleanly to `canonical_b` (`dir-b/runtime.sqlite`).
    drop(pool);
    drop(writer);

    let conn_b = open_connection(&via_link, &NO_DIAGNOSTICS)?;
    configure_persistent_database(&conn_b)?;
    let restarted_writer = RuntimeDbWriter::open(via_link.clone(), conn_b)?;
    assert_eq!(restarted_writer.bound_path(), canonical_b.as_path());
    let restarted_pool =
        RuntimeDbReaderPool::with_capacity(Arc::clone(restarted_writer.state()), 2, "ordinary");
    let expected_b = canonical_b.clone();
    let rebound_values: Vec<i64> =
        restarted_pool.with_read_at(ReadOrigin::UNKNOWN, move |conn| {
            assert_eq!(conn.path().map(Path::new), Some(expected_b.as_path()));
            let mut stmt = conn.prepare("SELECT v FROM items ORDER BY v")?;
            let rows = stmt
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            Ok(rows)
        })?;
    assert_eq!(rebound_values, vec![99]);

    // 5. Removing the bound target's WAL still quarantines the rebound instance fail-closed.
    fs::remove_file(sidecar_path(&canonical_b, "-wal"))?;
    let quarantine_err = restarted_pool
        .with_read_at(ReadOrigin::UNKNOWN, |_| Ok(()))
        .expect_err("deleted-open WAL on bound canonical path must quarantine");
    assert!(quarantine_err
        .chain()
        .any(|source| source.is::<RuntimeDbProtectionError>()));
    assert_eq!(
        restarted_writer.protection_status().state,
        RuntimeDbProtectionState::Quarantined
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn main_db_or_directory_replacement_and_concurrent_quarantine_preserve_first_fault_without_revival(
) -> Result<()> {
    // Case 1: Main DB file replaced in place.
    {
        let directory = tempdir()?;
        let db_path = directory.path().join("runtime.sqlite");
        let conn = open_connection(&db_path, &crate::diagnostics::NO_DIAGNOSTICS)?;
        configure_persistent_database(&conn)?;
        conn.execute_batch("CREATE TABLE t(v INTEGER); INSERT INTO t VALUES (1);")?;
        let writer = RuntimeDbWriter::open(db_path.clone(), conn)?;

        let replacement = directory.path().join("replacement.sqlite");
        fs::write(&replacement, b"replacement")?;
        fs::rename(&replacement, &db_path)?;

        let err = writer
            .ensure_protected()
            .expect_err("replaced main DB file must quarantine");
        assert!(err
            .chain()
            .any(|source| source.is::<RuntimeDbProtectionError>()));
        assert_eq!(
            writer.protection_status().state,
            RuntimeDbProtectionState::Quarantined
        );
    }

    // Case 2: Parent directory moved/replaced and concurrent threads observe
    // first fault without ever overwriting evidence or reviving quarantine.
    {
        let directory = tempdir()?;
        let state_dir = directory.path().join("state");
        fs::create_dir_all(&state_dir)?;
        let db_path = state_dir.join("runtime.sqlite");
        let conn = open_connection(&db_path, &crate::diagnostics::NO_DIAGNOSTICS)?;
        configure_persistent_database(&conn)?;
        conn.execute_batch("CREATE TABLE t(v INTEGER); INSERT INTO t VALUES (1);")?;
        let writer = Arc::new(RuntimeDbWriter::open(db_path.clone(), conn)?);
        let wal_path = sidecar_path(&db_path, "-wal");

        // Trigger initial deleted-open WAL quarantine.
        fs::remove_file(&wal_path)?;
        let first_err = writer
            .ensure_protected()
            .expect_err("deleted-open WAL must quarantine");
        let first_status = writer.protection_status();
        assert_eq!(first_status.state, RuntimeDbProtectionState::Quarantined);
        assert!(first_status
            .evidence
            .as_deref()
            .is_some_and(|e| e.contains("deleted-open sidecar")));
        let first_msg = first_err.to_string();

        // Replace parent directory afterwards and hammer concurrently across threads:
        // neither `ensure_protected`, `ensure_not_quarantined`, nor `activate_sidecar_protection`
        // may overwrite first-fault evidence or revive the quarantined instance.
        let moved_dir = directory.path().join("state-old");
        fs::rename(&state_dir, &moved_dir)?;
        fs::create_dir_all(&state_dir)?;
        fs::write(&db_path, b"new-db")?;

        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for i in 0..8 {
            let writer = Arc::clone(&writer);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let res = if i % 2 == 0 {
                    writer.ensure_protected()
                } else {
                    writer.activate_sidecar_protection()
                };
                res.expect_err("quarantined writer must stay quarantined")
                    .to_string()
            }));
        }
        for handle in handles {
            let msg = handle.join().expect("worker panicked");
            assert_eq!(msg, first_msg, "first-fault quarantine evidence drifted");
        }
        assert_eq!(writer.protection_status(), first_status);
    }
    Ok(())
}
