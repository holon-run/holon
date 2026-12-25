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
fn ancestor_symlink_retarget_to_same_inode_hardlink_with_distinct_wal_quarantines() -> Result<()> {
    use std::os::unix::fs::{symlink, MetadataExt};

    let directory = tempdir()?;
    let dir_a = directory.path().join("dir-a");
    let dir_b = directory.path().join("dir-b");
    fs::create_dir_all(&dir_a)?;
    fs::create_dir_all(&dir_b)?;

    let db_a = dir_a.join("runtime.sqlite");
    let db_b = dir_b.join("runtime.sqlite");
    let conn_a = open_connection(&db_a, &crate::diagnostics::NO_DIAGNOSTICS)?;
    configure_persistent_database(&conn_a)?;
    conn_a.execute_batch("CREATE TABLE items(v INTEGER); INSERT INTO items VALUES (1);")?;

    // Hardlink B/runtime.sqlite to A/runtime.sqlite so both share the exact
    // same (dev, ino), while creating a distinct WAL sidecar in dir-b.
    fs::hard_link(&db_a, &db_b)?;
    fs::write(sidecar_path(&db_b, "-wal"), b"distinct-wal-sidecar")?;

    let link_dir = directory.path().join("active");
    symlink(&dir_a, &link_dir)?;
    let via_link = link_dir.join("runtime.sqlite");
    let writer = RuntimeDbWriter::open(via_link.clone(), conn_a)?;
    writer.ensure_protected()?;

    let stat_before = fs::metadata(&via_link)?;
    let lstat_before = fs::symlink_metadata(&via_link)?;

    // Atomically retarget ancestor symlink `active` from dir-a to dir-b.
    let replacement_link = directory.path().join("active-next");
    symlink(&dir_b, &replacement_link)?;
    fs::rename(&replacement_link, &link_dir)?;

    let stat_after = fs::metadata(&via_link)?;
    let lstat_after = fs::symlink_metadata(&via_link)?;
    assert_eq!(
        (stat_before.dev(), stat_before.ino()),
        (stat_after.dev(), stat_after.ino()),
        "hardlinked main db keeps identical stat (dev, ino) across ancestor symlink retarget"
    );
    assert_eq!(
        (lstat_before.dev(), lstat_before.ino()),
        (lstat_after.dev(), lstat_after.ino()),
        "hardlinked main db keeps identical lstat (dev, ino) across ancestor symlink retarget"
    );

    let error = writer
        .ensure_protected()
        .expect_err("ancestor symlink retarget to distinct WAL namespace must quarantine");
    assert!(error
        .chain()
        .any(|source| source.is::<RuntimeDbProtectionError>()));
    let status = writer.protection_status();
    assert_eq!(status.state, RuntimeDbProtectionState::Quarantined);
    assert!(
        status
            .evidence
            .as_deref()
            .is_some_and(|e| e.contains("canonical path drifted from bound protection target")),
        "unexpected quarantine evidence: {:?}",
        status.evidence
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
