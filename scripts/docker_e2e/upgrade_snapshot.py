#!/usr/bin/env python3
"""Read upgrade validation items from the runtime database in one transaction.

This script runs inside a helper container with the runtime volume mounted
read-only. Every validation item is read inside a single SQLite read-only
transaction, so commits that land in the WAL between item queries cannot
split the sampled view, and the online database is never copied out file by
file. A read failure or lock timeout is reported as a collection failure and
exits nonzero so callers fail closed instead of falling back to stale copies.
"""

from __future__ import annotations

import json
import sqlite3
import sys
import time


DATABASE_PATH = "/var/lib/holon/state/runtime.sqlite"
DEFAULT_LOCK_TIMEOUT_SECONDS = 30.0


def rows(
    connection: sqlite3.Connection,
    query: str,
    parameters: tuple[object, ...] = (),
) -> list[dict[str, object]]:
    return [dict(row) for row in connection.execute(query, parameters)]


def collect(connection: sqlite3.Connection, marker: str) -> dict[str, object]:
    # The first read starts the deferred transaction; every later query in
    # this function observes the same snapshot until rollback.
    tables = {
        row[0]
        for row in connection.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table'"
        )
    }
    has_baseline = "schema_migration_baselines" in tables
    has_canonical_relations = "agent_durability_records" in tables
    return {
        "integrity_check": connection.execute("PRAGMA integrity_check").fetchone()[0],
        "journal_mode": connection.execute("PRAGMA journal_mode").fetchone()[0],
        "schema_revision": connection.execute(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations"
        ).fetchone()[0],
        "schema_migrations": rows(
            connection,
            "SELECT version, name, applied_at FROM schema_migrations ORDER BY version",
        ),
        "agent_ids": [
            row[0]
            for row in connection.execute(
                "SELECT agent_id FROM agent_states ORDER BY agent_id"
            )
        ],
        "canonical_relation_agents": (
            [
                row[0]
                for row in connection.execute(
                    "SELECT DISTINCT agent_id FROM agent_durability_records "
                    "ORDER BY agent_id"
                )
            ]
            if has_canonical_relations
            else []
        ),
        "messages": rows(
            connection,
            "SELECT evidence_id, message_id, turn_id, payload_json "
            "FROM messages WHERE payload_json LIKE ? ORDER BY created_at",
            (f"%{marker}%",),
        ),
        "briefs": rows(
            connection,
            "SELECT evidence_id, message_id, turn_id, payload_json "
            "FROM briefs WHERE payload_json LIKE ? ORDER BY created_at",
            (f"%{marker}%",),
        ),
        "baseline": (
            rows(
                connection,
                "SELECT baseline_id, source_version, target_version, "
                "covered_versions_json, schema_fingerprint "
                "FROM schema_migration_baselines",
            )
            if has_baseline
            else []
        ),
    }


def main() -> int:
    marker = sys.argv[1]
    output_path = sys.argv[2]
    lock_timeout = (
        float(sys.argv[3]) if len(sys.argv) > 3 else DEFAULT_LOCK_TIMEOUT_SECONDS
    )
    database = sys.argv[4] if len(sys.argv) > 4 else DATABASE_PATH
    report: dict[str, object] = {
        "database_path": database,
        "read_mode": "sqlite-single-read-only-transaction",
        "sampled_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "lock_timeout_seconds": lock_timeout,
        "status": "ok",
    }
    try:
        connection = sqlite3.connect(
            f"file:{database}?mode=ro", uri=True, timeout=lock_timeout
        )
        connection.row_factory = sqlite3.Row
        try:
            connection.execute("BEGIN DEFERRED")
            snapshot = collect(connection, marker)
            connection.rollback()
        finally:
            connection.close()
    except sqlite3.Error as error:
        report["status"] = "collection-failed"
        report["error"] = f"{type(error).__name__}: {error}"
        with open(output_path, "w", encoding="utf-8") as output:
            json.dump(report, output, indent=2, sort_keys=True)
        return 1
    report.update(snapshot)
    with open(output_path, "w", encoding="utf-8") as output:
        json.dump(report, output, indent=2, sort_keys=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
