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

#[test]
fn read_only_open_never_creates_sidecars_or_touches_mtimes() {
    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state/runtime.sqlite");
    let lock_path = home.path().join("state/runtime.lock");
    drop(RuntimeDb::open_and_migrate(&db_path, &lock_path).unwrap());

    let before = snapshot_dir(home.path());
    let connection = open_for_inspection(&db_path, StartupValidationMode::ReadOnly).unwrap();
    let _: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    drop(connection);
    let after = snapshot_dir(home.path());
    assert_eq!(
        before, after,
        "read-only inspection must not write the data directory"
    );
}

#[test]
fn pending_wal_is_inspected_through_a_zero_write_copy() {
    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state/runtime.sqlite");
    let lock_path = home.path().join("state/runtime.lock");
    drop(RuntimeDb::open_and_migrate(&db_path, &lock_path).unwrap());

    // Hold a live writer so the WAL keeps uncheckpointed frames: closing
    // every connection can truncate `-wal` to zero bytes even though the
    // file itself survives, which would silently skip the copy path.
    let writer = Connection::open(&db_path).unwrap();
    writer
            .execute(
                "INSERT OR REPLACE INTO runtime_metadata (key, value, created_at, updated_at)
                 VALUES ('validate_startup_wal_fixture', 'pending', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();
    let wal = sidecar_path(&db_path, "-wal");
    assert!(
        std::fs::metadata(&wal).is_ok_and(|metadata| metadata.len() > 0),
        "the fixture must leave pending WAL frames"
    );

    let state_dir = home.path().join("state");
    let before = snapshot_dir(&state_dir);
    let expected = max_known_migration_version();
    let inspection = open_for_inspection(&db_path, StartupValidationMode::ReadOnly).unwrap();
    assert!(
        inspection._copy.is_some(),
        "pending WAL frames must be read through the zero-write copy"
    );
    let version: i64 = inspection
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    drop(inspection);
    // Snapshot while the writer still holds the WAL; closing the last
    // connection checkpoints and removes the sidecars.
    let after = snapshot_dir(&state_dir);
    assert_eq!(version, expected);
    assert_eq!(
        before, after,
        "WAL inspection must not write the source data directory"
    );
    drop(writer);
}

#[test]
fn resource_exhaustion_fixture_reports_backfill_failure_without_schema_advance() {
    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state/runtime.sqlite");
    let lock_path = home.path().join("state/runtime.lock");
    drop(RuntimeDb::open_and_migrate(&db_path, &lock_path).unwrap());
    let before = read_schema_version_best_effort(&db_path, StartupValidationMode::Migrate).unwrap();
    let target = MigrationTarget {
        version: before,
        name: "fixture_migration".to_string(),
    };
    // The post-#4433 shape: a bounded backfill resource limit aborts the
    // upgrade. The raw chain must never reach the operator message.
    let error = anyhow::anyhow!(
        "runtime database migration failed: input evidence resource exhausted: reference depth"
    );
    let failure = migration_failure(
        &error,
        &db_path,
        Some(before),
        &target,
        StartupValidationMode::Migrate,
    );
    assert_eq!(failure.code, FailureCode::BackfillResourceExhausted);
    assert_eq!(failure.phase, PhaseName::Migrate);
    assert_eq!(failure.migration_version, Some(before));
    assert_eq!(failure.migration_name.as_deref(), Some("fixture_migration"));
    assert_eq!(
        failure.persistence_certainty,
        Some(PersistenceCertainty::Unchanged)
    );
    assert!(failure.retryable);
    assert!(failure.operator_message.chars().count() <= MAX_OPERATOR_MESSAGE_CHARS);
    assert!(!failure.operator_message.contains("reference depth"));
    assert!(!failure.operator_message.contains("ResourceExhausted"));
    assert_eq!(
        read_schema_version_best_effort(&db_path, StartupValidationMode::Migrate),
        Some(before),
        "a failed backfill must not advance the persisted schema version"
    );
}

#[test]
fn operator_messages_are_bounded_and_collapsed() {
    let message = "a".repeat(MAX_OPERATOR_MESSAGE_CHARS * 2);
    let bounded = bounded_message(&format!("  {message}\n\n  tail  "));
    assert_eq!(bounded.chars().count(), MAX_OPERATOR_MESSAGE_CHARS);
    assert_eq!(bounded_message("  two   words  "), "two words");
}

#[test]
fn legacy_episode_memory_names_are_not_reported_as_mismatch() {
    assert!(legacy_episode_memory_name(81, "episode_memory_results"));
    assert!(legacy_episode_memory_name(91, "episode_memory_results"));
    assert!(!legacy_episode_memory_name(92, "episode_memory_results"));
    assert!(!legacy_episode_memory_name(81, "another_name"));
}
