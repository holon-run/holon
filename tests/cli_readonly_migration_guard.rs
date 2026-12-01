//! Compiled-binary gate: non-host CLI subcommands must not silently upgrade
//! an older `runtime.sqlite` (#4714).
//!
//! A historical Golden-DB snapshot (see `tests/fixtures/golden_db/`) is
//! copied into an isolated `HOLON_HOME`, and read-only/diagnostic CLI
//! subcommands run against it with the compiled `holon` binary. Facing an
//! existing database whose schema is older than this binary, the commands
//! must refuse with the actionable upgrade guidance and leave both the
//! database file and its `schema_migrations` ledger byte-identical: no
//! silent in-place migration that would break a running older daemon and
//! destroy `holon.prev` rollback. A fresh empty home still initializes
//! normally, so ordinary first-run CLI use is unaffected.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use rusqlite::Connection;

fn holon_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_holon")
        .map(PathBuf::from)
        .or_else(|| option_env!("CARGO_BIN_EXE_holon").map(PathBuf::from))
        .expect("CARGO_BIN_EXE_holon should be set for integration tests")
}

fn fixture_path(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/golden_db")
        .join(file)
}

struct Fixture {
    home: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("isolated HOLON_HOME");
        fs::create_dir_all(home.path().join("state")).unwrap();
        fs::create_dir_all(home.path().join("run")).unwrap();
        Self { home }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(holon_bin())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .env("HOLON_HOME", self.home.path())
            .env("HOLON_WORKSPACE_DIR", self.home.path())
            .env(
                "HOLON_SOCKET_PATH",
                self.home.path().join("run/control.sock"),
            )
            .env("HOLON_AGENT_ID", "main")
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .env("OPENAI_API_KEY", "offline-cli-migration-guard-key")
            .env("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")
            .env("RUST_LOG", "off")
            .current_dir(self.home.path())
            .args(args)
            .output()
            .expect("run compiled holon")
    }

    fn db_path(&self) -> PathBuf {
        self.home.path().join("state").join("runtime.sqlite")
    }

    /// Copies a historical snapshot into the isolated home and returns its
    /// exact bytes so later assertions can prove nothing touched the file.
    fn seed_snapshot(&self, file: &str) -> Vec<u8> {
        let source = fixture_path(file);
        assert!(
            source.is_file(),
            "golden-db snapshot missing: {}",
            source.display()
        );
        fs::copy(&source, self.db_path())
            .unwrap_or_else(|error| panic!("copy {}: {error}", source.display()));
        fs::read(self.db_path()).unwrap()
    }
}

fn schema_version(db_path: &Path) -> i64 {
    let connection =
        Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    connection
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

/// Runs one subcommand against a seeded snapshot and asserts the #4714
/// contract: the command fails with the upgrade guidance, and the database
/// file, its schema ledger, and its sidecar files stay untouched.
fn assert_guarded(snapshot: &str, expected_version: i64, args: &[&str]) {
    let fixture = Fixture::new();
    let before = fixture.seed_snapshot(snapshot);

    let output = fixture.run(args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(
        output.status.code(),
        Some(0),
        "`{}` must refuse on schema v{expected_version}:\nstdout:\n{}\nstderr:\n{stderr}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("requires an upgrade to"),
        "stderr must explain the schema gap:\n{stderr}"
    );
    assert!(
        stderr.contains("validate-startup --migrate"),
        "stderr must point at the explicit migration entry point:\n{stderr}"
    );

    let after = fs::read(fixture.db_path()).unwrap();
    assert_eq!(
        before,
        after,
        "`{}` must leave runtime.sqlite byte-identical",
        args.join(" ")
    );
    assert_eq!(
        schema_version(&fixture.db_path()),
        expected_version,
        "schema_migrations must stay at v{expected_version}"
    );
    assert!(
        !fixture.db_path().with_extension("sqlite-wal").exists(),
        "no WAL sidecar may appear"
    );
    assert!(
        !fixture.db_path().with_extension("sqlite-shm").exists(),
        "no SHM sidecar may appear"
    );
}

#[test]
fn offline_event_page_refuses_to_migrate_an_older_schema() {
    for (snapshot, version, agent) in [
        ("v46_queue_head_era.sqlite", 46, "golden-agent-v46"),
        ("v95_deep_lineage_era.sqlite", 95, "golden-agent-v95"),
        (
            "v123_interrupted_turn_drift.sqlite",
            123,
            "golden-agent-v123",
        ),
    ] {
        assert_guarded(
            snapshot,
            version,
            &[
                "events",
                "tail",
                "--offline",
                "--agent",
                agent,
                "--limit",
                "5",
            ],
        );
    }
}

#[test]
fn runtime_db_debug_commands_refuse_to_migrate_an_older_schema() {
    for args in [
        vec!["debug", "runtime-db", "audit", "--json"],
        vec!["debug", "runtime-db", "retention", "--dry-run", "--json"],
        vec!["debug", "runtime-db", "compact", "--json"],
    ] {
        assert_guarded("v95_deep_lineage_era.sqlite", 95, &args);
    }
}

#[test]
fn fresh_empty_home_still_initializes_for_offline_reads() {
    for precreate_empty_db in [false, true] {
        let fixture = Fixture::new();
        if precreate_empty_db {
            drop(Connection::open(fixture.db_path()).unwrap());
        }
        let output = fixture.run(&[
            "events",
            "tail",
            "--offline",
            "--agent",
            "main",
            "--limit",
            "5",
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(0),
            "an empty database must initialize and answer offline reads:\n{stderr}"
        );
        assert!(
            schema_version(&fixture.db_path()) > 0,
            "initialization must write the current schema ledger"
        );
    }
}

#[test]
fn newer_schema_than_the_binary_is_reported_not_migrated() {
    let fixture = Fixture::new();
    fixture.seed_snapshot("v123_interrupted_turn_drift.sqlite");
    {
        let connection = Connection::open(fixture.db_path()).unwrap();
        connection
            .execute(
                "INSERT INTO schema_migrations(version, name, applied_at)
                 VALUES(99000, 'future', '2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();
    }
    let before = fs::read(fixture.db_path()).unwrap();

    let output = fixture.run(&[
        "events",
        "tail",
        "--offline",
        "--agent",
        "golden-agent-v123",
        "--limit",
        "5",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(output.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(
        stderr.contains("newer than this binary supports"),
        "stderr must name the newer-schema failure:\n{stderr}"
    );
    let after = fs::read(fixture.db_path()).unwrap();
    assert_eq!(before, after, "the database file must stay byte-identical");
}
