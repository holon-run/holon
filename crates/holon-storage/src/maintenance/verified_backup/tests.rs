use super::*;

#[test]
fn space_error_decision_reports_required_and_available() {
    assert!(backup_space_error(100, 99, Path::new("/tmp/x.bak"))
        .expect("insufficient space must error")
        .contains("requires at least 100 bytes"));
    assert!(backup_space_error(100, 99, Path::new("/tmp/x.bak"))
        .expect("message names the target")
        .contains("/tmp/x.bak"));
    assert_eq!(backup_space_error(100, 100, Path::new("/tmp/x.bak")), None);
    assert_eq!(backup_space_error(0, 0, Path::new("/tmp/x.bak")), None);
}

#[test]
fn disk_full_classification_keeps_other_io_errors_out() {
    let enospc = anyhow::Error::new(io::Error::from_raw_os_error(28));
    assert!(error_chain_indicates_disk_full(&enospc));
    let sqlite_full = anyhow::Error::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code: rusqlite::ErrorCode::DiskFull,
            extended_code: 13,
        },
        None,
    ));
    assert!(error_chain_indicates_disk_full(&sqlite_full));
    let shm_map = anyhow::Error::new(io::Error::new(
        io::ErrorKind::Other,
        "Error code 4874: I/O error within the xShmMap method",
    ));
    assert!(!error_chain_indicates_disk_full(&shm_map));
    let textual = anyhow::anyhow!("database or disk is full");
    assert!(error_chain_indicates_disk_full(&textual));
}

fn backup_fixture() -> Result<(tempfile::TempDir, PathBuf)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state/runtime.sqlite");
    let db = open_connection(&path, &crate::diagnostics::NO_DIAGNOSTICS)?;
    db.execute_batch(
        "CREATE TABLE example (id INTEGER PRIMARY KEY); INSERT INTO example VALUES (1);",
    )?;
    Ok((dir, path))
}

fn backup_artifacts(dir: &tempfile::TempDir) -> usize {
    std::fs::read_dir(dir.path().join("state"))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "bak"))
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn create_verified_backup_enforces_preflight_cleanup_and_success() -> anyhow::Result<()> {
    let error_cases: [(&str, &str, test_hooks::Faults, bool, &[&str]); 3] = [
        (
            "insufficient_space_fails_fast",
            "space-preflight",
            test_hooks::Faults {
                free_space_override: Some(1),
                ..Default::default()
            },
            true,
            &[
                "insufficient disk space",
                "requires at least",
                "bytes available",
            ],
        ),
        (
            "disk_full_attributes_enospc_and_cleans_up",
            "disk-full",
            test_hooks::Faults {
                vacuum_failure: Some(io::Error::from_raw_os_error(28)),
                ..Default::default()
            },
            false,
            // The underlying ENOSPC reason stays visible instead of an opaque
            // shared-memory I/O error.
            &[
                "disk full while writing runtime database backup",
                "os error 28",
            ],
        ),
        (
            "integrity_failure_removes_artifact",
            "bad-integrity",
            test_hooks::Faults {
                integrity_result: Some("main database is corrupt".to_string()),
                ..Default::default()
            },
            false,
            &["failed integrity check"],
        ),
    ];
    for (case, label, faults, forbid_open, expected_substrings) in error_cases {
        let (dir, path) = backup_fixture()?;
        let _guard = test_hooks::install(faults);
        let error = create_verified_backup(
            &path,
            label,
            || {
                assert!(
                    !forbid_open,
                    "case={case}: insufficient space must prevent opening the source database"
                );
                open_connection(&path, &crate::diagnostics::NO_DIAGNOSTICS)
            },
            &crate::diagnostics::NO_DIAGNOSTICS,
        )
        .expect_err("expected backup creation error");
        let message = format!("{error:#}");
        for substring in expected_substrings {
            assert!(
                message.contains(substring),
                "case={case}: expected {substring:?} in {message:?}"
            );
        }
        assert_eq!(backup_artifacts(&dir), 0, "case={case}");
    }

    let (dir, path) = backup_fixture()?;
    let _guard = test_hooks::install(test_hooks::Faults {
        free_space_override: Some(u64::MAX),
        ..Default::default()
    });
    let backup = create_verified_backup(
        &path,
        "happy-path",
        || open_connection(&path, &crate::diagnostics::NO_DIAGNOSTICS),
        &crate::diagnostics::NO_DIAGNOSTICS,
    )?;
    assert!(backup.is_file());
    assert!(backup.metadata()?.len() > 0);
    assert_eq!(backup_artifacts(&dir), 1);
    Ok(())
}

#[test]
fn prune_verified_backups_enforces_retention_and_label_isolation() -> anyhow::Result<()> {
    let (dir, path) = backup_fixture()?;
    let state = dir.path().join("state");
    for stamp in ["20260101T000000.000000001Z", "20260102T000000.000000001Z"] {
        std::fs::write(
            state.join(format!("runtime.sqlite.schema-upgrade.{stamp}.bak")),
            b"stub",
        )?;
    }
    assert!(prune_verified_backups(&path, "schema-upgrade", 3).is_empty());
    assert_eq!(backup_artifacts(&dir), 2);

    for stamp in [
        "20260103T000000.000000001Z",
        "20260104T000000.000000001Z",
        "20260105T000000.000000001Z",
    ] {
        std::fs::write(
            state.join(format!("runtime.sqlite.schema-upgrade.{stamp}.bak")),
            b"stub",
        )?;
    }
    // A foreign-label backup must never be considered for pruning.
    std::fs::write(
        state.join("runtime.sqlite.scheduler-recovery.20260101T000000.000000001Z.bak"),
        b"stub",
    )?;

    let deleted_names: Vec<String> = prune_verified_backups(&path, "schema-upgrade", 3)
        .iter()
        .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
        .collect();
    // Lexical filename order equals timestamp order.
    assert_eq!(deleted_names.len(), 2);
    assert!(deleted_names[0].contains("20260101T000000.000000001Z"));
    assert!(deleted_names[1].contains("20260102T000000.000000001Z"));

    let remaining: Vec<String> = std::fs::read_dir(&state)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".bak"))
        .collect();
    assert_eq!(remaining.len(), 4, "three retained plus the foreign label");
    assert!(remaining
        .iter()
        .any(|name| name.starts_with("runtime.sqlite.scheduler-recovery.")));
    assert!(remaining
        .iter()
        .any(|name| name.starts_with("runtime.sqlite.schema-upgrade.20260105T000000.000000001Z")));
    Ok(())
}
