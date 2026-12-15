"""Upgrade snapshot consistency: one read-only SQLite transaction per sample.

Covers the upgrade-volume sampling contract from holon #5334: the reader must
observe one consistent transaction even while a writer commits to the WAL,
must not treat stale main-database copies as the online result, and must
fail closed on read failure or lock timeout. Harness-level tests pin the
docker invocation so the live volume is never copied out file by file.
"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest.mock import patch
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
RUNNER_PATH = ROOT / "scripts/docker_e2e/runner.py"
READER_PATH = ROOT / "scripts/docker_e2e/upgrade_snapshot.py"


def _load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


runner = _load("scripts.docker_e2e.runner", RUNNER_PATH)

SCHEMA = [
    "CREATE TABLE schema_migrations ("
    "version INTEGER PRIMARY KEY, name TEXT, applied_at TEXT)",
    "CREATE TABLE agent_states (agent_id TEXT PRIMARY KEY)",
    "CREATE TABLE messages ("
    "evidence_id TEXT, message_id TEXT, turn_id TEXT, "
    "payload_json TEXT, created_at TEXT)",
    "CREATE TABLE briefs ("
    "evidence_id TEXT, message_id TEXT, turn_id TEXT, "
    "payload_json TEXT, created_at TEXT)",
]


def create_database(path: Path, journal_mode: str = "wal") -> sqlite3.Connection:
    connection = sqlite3.connect(str(path), check_same_thread=False)
    connection.execute(f"PRAGMA journal_mode={journal_mode}")
    for statement in SCHEMA:
        connection.execute(statement)
    return connection


def seed_generation(connection: sqlite3.Connection, generation: int) -> None:
    """Commit one migration row plus its marker message atomically."""
    with connection:
        connection.execute(
            "INSERT INTO schema_migrations VALUES (?, ?, 'fixture')",
            (generation, f"migration_{generation}"),
        )
        connection.execute(
            "INSERT INTO messages VALUES (?, ?, ?, ?, ?)",
            (
                f"evidence-{generation}",
                f"message-{generation}",
                "turn-1",
                json.dumps({"generation": generation, "marker": "UPGRADE-FIXTURE"}),
                "2026-12-15T00:00:00Z",
            ),
        )


def run_reader(
    marker: str, output: Path, database: Path, lock_timeout: float = 5.0
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            str(READER_PATH),
            marker,
            str(output),
            str(lock_timeout),
            str(database),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )


class ReaderConsistencyTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        self.database = self.root / "runtime.sqlite"
        self.output = self.root / "snapshot.json"

    def tearDown(self) -> None:
        self.directory.cleanup()

    def read_report(self) -> dict[str, Any]:
        return json.loads(self.output.read_text())

    def test_reader_sees_wal_commit_that_main_database_lacks(self) -> None:
        connection = create_database(self.database)
        seed_generation(connection, 1)
        connection.execute("PRAGMA wal_checkpoint(PASS)")  # frame 1 to main db
        seed_generation(connection, 2)  # committed to WAL only
        # Stale main-database copy: the old sequential-copy trap.
        stale = self.root / "stale.sqlite"
        stale.write_bytes(
            self.database.read_bytes()
        )  # main file only, WAL not applied
        stale_connection = sqlite3.connect(f"file:{stale}?mode=ro", uri=True)
        stale_revision = stale_connection.execute(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations"
        ).fetchone()[0]
        stale_connection.execute("PRAGMA integrity_check")
        stale_connection.close()
        self.assertEqual(stale_revision, 1)
        self.assertIn("wal", str(self.database.parent / "runtime.sqlite-wal"))

        result = run_reader("UPGRADE-FIXTURE", self.output, self.database)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = self.read_report()
        self.assertEqual(report["status"], "ok")
        self.assertEqual(report["schema_revision"], 2)
        self.assertEqual(report["journal_mode"], "wal")
        self.assertEqual(report["integrity_check"], "ok")
        self.assertEqual(len(report["messages"]), 2)

    def test_reader_holds_one_transaction_across_concurrent_commits(self) -> None:
        connection = create_database(self.database)
        seed_generation(connection, 1)
        connection.commit()
        stop = threading.Event()
        failures: list[str] = []

        def writer() -> None:
            generation = 1
            while not stop.is_set():
                generation += 1
                seed_generation(connection, generation)
                if generation % 3 == 0:
                    connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")

        thread = threading.Thread(target=writer)
        thread.start()
        try:
            for _ in range(20):
                result = run_reader("UPGRADE-FIXTURE", self.output, self.database)
                self.assertEqual(result.returncode, 0, result.stderr)
                report = self.read_report()
                revision = report["schema_revision"]
                generations = {
                    json.loads(row["payload_json"])["generation"]
                    for row in report["messages"]
                }
                # Same-transaction guarantee: no message may outrun the
                # reported revision and the migration of every observed
                # message generation must be committed in the same view.
                if any(generation > revision for generation in generations):
                    failures.append(f"message ahead of revision: {report}")
                versions = {row["version"] for row in report["schema_migrations"]}
                if not generations.issubset(versions):
                    failures.append(f"message without migration: {report}")
        finally:
            stop.set()
            thread.join()
            connection.close()
        self.assertEqual(failures, [])

    def test_reader_supports_databases_without_wal(self) -> None:
        connection = create_database(self.database, journal_mode="delete")
        seed_generation(connection, 1)
        connection.close()
        result = run_reader("UPGRADE-FIXTURE", self.output, self.database)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = self.read_report()
        self.assertEqual(report["status"], "ok")
        self.assertEqual(report["journal_mode"], "delete")
        self.assertEqual(report["schema_revision"], 1)

    def test_reader_fails_closed_on_missing_database(self) -> None:
        result = run_reader(
            "UPGRADE-FIXTURE", self.output, self.root / "absent.sqlite"
        )
        self.assertNotEqual(result.returncode, 0)
        report = self.read_report()
        self.assertEqual(report["status"], "collection-failed")
        self.assertIn("OperationalError", str(report["error"]))

    def test_reader_fails_closed_on_lock_timeout_without_touching_source(self) -> None:
        connection = create_database(self.database, journal_mode="delete")
        seed_generation(connection, 1)
        before = hashlib.sha256(self.database.read_bytes()).hexdigest()
        connection.execute("BEGIN EXCLUSIVE")
        try:
            result = run_reader(
                "UPGRADE-FIXTURE", self.output, self.database, lock_timeout=0.5
            )
        finally:
            connection.rollback()
            connection.close()
        self.assertNotEqual(result.returncode, 0)
        report = self.read_report()
        self.assertEqual(report["status"], "collection-failed")
        self.assertIn("locked", str(report["error"]))
        after = hashlib.sha256(self.database.read_bytes()).hexdigest()
        self.assertEqual(before, after)

    def test_reader_returns_empty_marker_rows_for_foreign_marker(self) -> None:
        connection = create_database(self.database)
        seed_generation(connection, 1)
        connection.close()
        result = run_reader("OTHER-MARKER", self.output, self.database)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = self.read_report()
        self.assertEqual(report["messages"], [])
        self.assertEqual(report["briefs"], [])


class HarnessSnapshotTests(unittest.TestCase):
    def make_harness(self, evidence_root: Path) -> runner.CaseHarness:
        harness = runner.CaseHarness(
            case_id="upgrade-snapshot-case",
            image="holon:test",
            model="test/model",
            requires_model=False,
            credential_envs=[],
            env_file=None,
            runtime_env={},
            evidence_root=evidence_root,
            timeout_seconds=10,
            keep=False,
        )
        harness.volume = "upgrade-volume"
        harness.container = "upgrade-container"
        return harness

    def snapshot_side_effect(self, harness: runner.CaseHarness, report: dict):
        def docker(*args: str, **kwargs: Any):
            if args[0] == "inspect":
                return subprocess.CompletedProcess(
                    list(args), 0, stdout="{}", stderr=""
                )
            if args[0] == "run" and any("upgrade_snapshot.py" in a for a in args):
                output = (
                    harness.evidence
                    / "upgrade-test-runtime-state"
                    / "upgrade-db.json"
                )
                output.write_text(json.dumps(report))
            return subprocess.CompletedProcess(list(args), 0, stdout="", stderr="")

        return docker

    def test_snapshot_reads_volume_in_one_read_only_transaction(self) -> None:
        report = {
            "status": "ok",
            "integrity_check": "ok",
            "schema_revision": 90,
            "schema_migrations": [{"version": 90, "name": "fixture", "applied_at": "t"}],
            "agent_ids": ["agent-a"],
            "canonical_relation_agents": [],
            "messages": [],
            "briefs": [],
            "baseline": [],
            "journal_mode": "wal",
            "database_path": "/var/lib/holon/state/runtime.sqlite",
            "read_mode": "sqlite-single-read-only-transaction",
        }
        with tempfile.TemporaryDirectory() as directory:
            harness = self.make_harness(Path(directory))
            calls: list[tuple[tuple[str, ...], dict[str, Any]]] = []

            def docker(*args: str, **kwargs: Any):
                calls.append((args, kwargs))
                return self.snapshot_side_effect(harness, report)(*args, **kwargs)

            with patch.object(harness, "docker", side_effect=docker):
                snapshot = harness.upgrade_db_snapshot("upgrade-test", "MARKER")
            self.assertEqual(snapshot["schema_revision"], 90)
            self.assertEqual(snapshot["container"], "upgrade-container")
            self.assertEqual(snapshot["volume"], "upgrade-volume")
            self.assertEqual(snapshot["image"], "holon:test")
            # The online database is never copied file by file.
            self.assertFalse(any(args[0] == "cp" for args, _ in calls))
            run_calls = [args for args, _ in calls if args[0] == "run"]
            self.assertEqual(len(run_calls), 1)
            args = run_calls[0]
            self.assertIn("upgrade-volume:/var/lib/holon:ro", args)
            self.assertIn("MARKER", args)
            self.assertIn("--entrypoint", args)
            evidence = json.loads(
                (harness.evidence / "upgrade-test-upgrade-db.json").read_text()
            )
            self.assertEqual(evidence["schema_revision"], 90)

    def test_snapshot_fails_closed_when_helper_fails(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            harness = self.make_harness(Path(directory))

            def docker(*args: str, **kwargs: Any):
                if args[0] == "inspect":
                    return subprocess.CompletedProcess(list(args), 0, stdout="{}")
                return subprocess.CompletedProcess(
                    list(args), 1, stdout="", stderr="helper exploded"
                )

            with patch.object(harness, "docker", side_effect=docker):
                with self.assertRaises(AssertionError) as raised:
                    harness.upgrade_db_snapshot("upgrade-test", "MARKER")
            self.assertIn("collection failed", str(raised.exception))
            self.assertIn("helper exploded", str(raised.exception))

    def test_snapshot_fails_closed_on_reported_collection_failure(self) -> None:
        report = {
            "status": "collection-failed",
            "error": "OperationalError: database is locked",
            "database_path": "/var/lib/holon/state/runtime.sqlite",
            "read_mode": "sqlite-single-read-only-transaction",
        }
        with tempfile.TemporaryDirectory() as directory:
            harness = self.make_harness(Path(directory))
            with patch.object(
                harness,
                "docker",
                side_effect=self.snapshot_side_effect(harness, report),
            ):
                with self.assertRaises(AssertionError) as raised:
                    harness.upgrade_db_snapshot("upgrade-test", "MARKER")
            self.assertIn("database is locked", str(raised.exception))


class VersionMismatchTests(unittest.TestCase):
    def fresh_evidence(self, top: int) -> dict[str, Any]:
        return {
            "schema_revision": top,
            "schema_migrations": [
                {"version": version, "name": f"migration_{version}", "applied_at": "t"}
                for version in range(81, top + 1)
            ],
        }

    def test_equal_revision_passes_without_mismatch_report(self) -> None:
        migrated = {
            "schema_revision": 90,
            "schema_migrations": [
                {"version": v, "name": f"migration_{v}", "applied_at": "t"}
                for v in range(81, 91)
            ],
            "read_mode": "sqlite-single-read-only-transaction",
        }
        with tempfile.TemporaryDirectory() as directory:
            evidence = Path(directory) / "fresh.json"
            evidence.write_text(json.dumps(self.fresh_evidence(90)))
            harness = runner.CaseHarness(
                case_id="mismatch-case",
                image="holon:test",
                model="test/model",
                requires_model=False,
                credential_envs=[],
                env_file=None,
                runtime_env={},
                evidence_root=Path(directory),
                timeout_seconds=10,
                keep=False,
            )
            runner.require_upgrade_schema_revision(
                harness, "upgrade-v030-migrated", migrated, 90, evidence
            )
            self.assertFalse(
                (Path(directory) / "upgrade-v030-migrated-version-mismatch.json")
                .exists()
            )

    def test_low_version_report_names_first_missing_migration(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            database = Path(directory) / "low-version.sqlite"
            connection = create_database(database, journal_mode="delete")
            for version in range(81, 91):
                with connection:
                    connection.execute(
                        "INSERT INTO schema_migrations VALUES (?, ?, 't')",
                        (version, f"migration_{version}"),
                    )
            connection.close()
            before = hashlib.sha256(database.read_bytes()).hexdigest()
            report = runner.upgrade_schema_mismatch_report(
                {
                    "schema_revision": 90,
                    "schema_migrations": [
                        {"version": v, "name": f"migration_{v}", "applied_at": "t"}
                        for v in range(81, 91)
                    ],
                    "read_mode": "sqlite-single-read-only-transaction",
                },
                self.fresh_evidence(93),
            )
            self.assertEqual(report["last_committed_version"], 90)
            self.assertEqual(report["expected_fresh_revision"], 93)
            self.assertEqual(report["first_missing_migration"]["version"], 91)
            self.assertEqual(report["migration_errors"], "unknown")
            self.assertEqual(report["migrated_sampled_via"], "sqlite-single-read-only-transaction")
            # The report only describes the source; it never modifies it.
            self.assertEqual(
                hashlib.sha256(database.read_bytes()).hexdigest(), before
            )

    def test_mismatch_failure_writes_report_and_fails(self) -> None:
        migrated = {
            "schema_revision": 90,
            "schema_migrations": [
                {"version": v, "name": f"migration_{v}", "applied_at": "t"}
                for v in range(81, 91)
            ],
            "read_mode": "sqlite-single-read-only-transaction",
        }
        with tempfile.TemporaryDirectory() as directory:
            evidence = Path(directory) / "fresh.json"
            evidence.write_text(json.dumps(self.fresh_evidence(93)))
            harness = runner.CaseHarness(
                case_id="mismatch-case",
                image="holon:test",
                model="test/model",
                requires_model=False,
                credential_envs=[],
                env_file=None,
                runtime_env={},
                evidence_root=Path(directory),
                timeout_seconds=10,
                keep=False,
            )
            with self.assertRaises(AssertionError) as raised:
                runner.require_upgrade_schema_revision(
                    harness, "upgrade-v030-migrated", migrated, 93, evidence
                )
            self.assertIn("did not migrate", str(raised.exception))
            report = json.loads(
                (
                    harness.evidence
                    / "upgrade-v030-migrated-version-mismatch.json"
                ).read_text()
            )
            self.assertEqual(report["first_missing_migration"]["version"], 91)


if __name__ == "__main__":
    unittest.main()
