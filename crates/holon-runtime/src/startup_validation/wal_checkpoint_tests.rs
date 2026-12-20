use super::*;

fn snapshot_dir(dir: &Path) -> Vec<(String, u64, std::time::SystemTime)> {
    let mut entries = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                metadata.len(),
                metadata.modified().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
}

/// A live daemon's `wal_checkpoint(TRUNCATE)` can briefly leave an empty
/// `-wal` sidecar while the main database file still reflects the pre-
/// checkpoint schema. Read-only inspection must still route through the
/// zero-write copy instead of opening the main file with `immutable=1`
/// (which ignores WAL and would read a stale schema version).
#[test]
fn empty_wal_sidecar_still_uses_the_zero_write_copy() {
    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state/runtime.sqlite");
    let lock_path = home.path().join("state/runtime.lock");
    drop(RuntimeDb::open_and_migrate(&db_path, &lock_path).unwrap());

    // Hold a live writer so the WAL keeps pending frames, then simulate the
    // mid-checkpoint window where `-wal` has been truncated to zero bytes
    // while the main file is still the pre-checkpoint snapshot.
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute(
            "INSERT OR REPLACE INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES ('validate_startup_empty_wal_fixture', 'pending', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
    let wal = sidecar_path(&db_path, "-wal");
    assert!(
        std::fs::metadata(&wal).is_ok_and(|metadata| metadata.len() > 0),
        "the fixture must leave pending WAL frames"
    );
    // Truncate the `-wal` in place (open with truncate) while the writer holds
    // it open, reproducing the transient "empty but present" sidecar.
    std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&wal)
        .unwrap();
    assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);

    let inspection = open_for_inspection(&db_path, StartupValidationMode::ReadOnly).unwrap();
    assert!(
        inspection._copy.is_some(),
        "an empty -wal sidecar must still route through the zero-write copy"
    );
    let version: i64 = inspection
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, max_known_migration_version());
    drop(inspection);
    drop(writer);
}

/// With no sidecars present, the immutable fast path is used and never writes.
#[test]
fn sidecar_free_database_uses_the_immutable_fast_path() {
    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state/runtime.sqlite");
    let lock_path = home.path().join("state/runtime.lock");
    drop(RuntimeDb::open_and_migrate(&db_path, &lock_path).unwrap());
    // A WAL-mode runtime leaves `-wal`/`-shm` behind even after the last
    // connection closes. Remove them to represent a sidecar-free snapshot.
    let _ = std::fs::remove_file(sidecar_path(&db_path, "-wal"));
    let _ = std::fs::remove_file(sidecar_path(&db_path, "-shm"));
    assert!(!sidecar_path(&db_path, "-wal").exists());
    assert!(!sidecar_path(&db_path, "-shm").exists());

    let state_dir = home.path().join("state");
    let before = snapshot_dir(&state_dir);
    let inspection = open_for_inspection(&db_path, StartupValidationMode::ReadOnly).unwrap();
    assert!(
        inspection._copy.is_none(),
        "a sidecar-free database should use the immutable fast path"
    );
    drop(inspection);
    let after = snapshot_dir(&state_dir);
    assert_eq!(
        before, after,
        "the immutable fast path must not write the data directory"
    );
}
