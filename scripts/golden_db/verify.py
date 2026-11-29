#!/usr/bin/env python3
"""Desensitization checklist for the Golden-DB snapshots (#4716).

Every snapshot under ``tests/fixtures/golden_db/`` is a checked-in SQLite
database at a historical schema cross-section. This tool is the machine
readable half of the checklist promised by the issue:

* structure: ``PRAGMA integrity_check``, ``PRAGMA foreign_key_check``,
  ``user_version`` and the applied ``schema_migrations`` history must
  match the snapshot's declared cross-section;
* content: no text column anywhere in the database may contain secrets,
  absolute home paths, temp paths, emails, or the operator's account
  name; content-bearing columns must carry the synthetic ``golden``
  marker;
* manifest: ``manifest.json`` digests, sizes and row counts must match
  the files on disk, and every file must respect the size budget.

``--update`` refreshes the computed manifest fields after a
``GOLDEN_DB_REGEN=1`` regeneration (see tests/fixtures/golden_db/README.md);
the static provenance fields stay hand-maintained.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sqlite3
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIXTURES_DIR = ROOT / "tests" / "fixtures" / "golden_db"
MANIFEST = FIXTURES_DIR / "manifest.json"
SIZE_BUDGET_BYTES = 768 * 1024
SYNTHETIC_MARKER = "golden"

FORBIDDEN_PATTERNS: list[tuple[re.Pattern[str], str]] = [
    (re.compile(r"/home/|/Users/|/root/"), "absolute home path"),
    (re.compile(r"/tmp/|/var/folders/|/private/tmp/"), "temp path"),
    (
        re.compile(r"sk-[A-Za-z0-9]{16,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}"),
        "credential-shaped token",
    ),
    (
        re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"),
        "email address",
    ),
    (re.compile(r"jolestar"), "operator account name"),
]

# Columns whose business content must carry the synthetic marker. Structural
# JSON keys, enum names, timestamps and generated ids are exempt.
CONTENT_COLUMNS: dict[str, list[str]] = {
    "messages": ["payload_json"],
    "briefs": ["payload_json"],
    "transcript_entries": ["payload_json"],
    "work_items": ["objective", "payload_json"],
    "agent_deletion_jobs": ["payload_json"],
}


def sha256_of(path: Path) -> str:
    hasher = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 16), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def table_names(connection: sqlite3.Connection) -> list[str]:
    rows = connection.execute(
        "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"
    ).fetchall()
    return [row[0] for row in rows]


def snapshot_row_counts(connection: sqlite3.Connection) -> dict[str, int]:
    counts = {}
    for name in table_names(connection):
        counts[name] = connection.execute(f'SELECT COUNT(*) FROM "{name}"').fetchone()[0]
    return {key: value for key, value in sorted(counts.items()) if value}


def check_content(connection: sqlite3.Connection, path: Path) -> list[str]:
    problems: list[str] = []
    for table in table_names(connection):
        info = connection.execute(f'PRAGMA table_info("{table}")').fetchall()
        text_columns = [row[1] for row in info if row[2] and "TEXT" in row[2].upper()] or [
            row[1] for row in info
        ]
        for column in text_columns:
            rows = connection.execute(
                f'SELECT "{column}" FROM "{table}" WHERE "{column}" IS NOT NULL'
            ).fetchall()
            for (value,) in rows:
                text = value if isinstance(value, str) else str(value)
                for pattern, label in FORBIDDEN_PATTERNS:
                    if pattern.search(text):
                        problems.append(
                            f"{path.name}:{table}.{column} contains {label}"
                        )
    for table, columns in CONTENT_COLUMNS.items():
        if table not in table_names(connection):
            continue
        for column in columns:
            rows = connection.execute(
                f'SELECT "{column}" FROM "{table}" WHERE "{column}" IS NOT NULL'
            ).fetchall()
            for (value,) in rows:
                text = value if isinstance(value, str) else str(value)
                if SYNTHETIC_MARKER not in text and len(text) > 8:
                    problems.append(
                        f"{path.name}:{table}.{column} lacks synthetic marker: {text[:80]!r}"
                    )
    return problems


def check_snapshot(path: Path) -> tuple[list[str], dict]:
    problems: list[str] = []
    connection = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        integrity = connection.execute("PRAGMA integrity_check").fetchone()[0]
        if integrity != "ok":
            problems.append(f"{path.name}: integrity_check={integrity}")
        violations = connection.execute("PRAGMA foreign_key_check").fetchall()
        if violations:
            problems.append(f"{path.name}: foreign_key_check={violations[:4]}")
        user_version = connection.execute("PRAGMA user_version").fetchone()[0]
        applied = connection.execute(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations"
        ).fetchone()[0]
        counts = snapshot_row_counts(connection)
        problems.extend(check_content(connection, path))
    finally:
        connection.close()
    for suffix in ("-wal", "-shm", "-journal"):
        sidecar = path.with_name(path.name + suffix)
        if sidecar.exists():
            problems.append(f"{path.name}: sidecar {sidecar.name} must not be checked in")
    size = path.stat().st_size
    if size > SIZE_BUDGET_BYTES:
        problems.append(
            f"{path.name}: {size} bytes exceeds the {SIZE_BUDGET_BYTES} byte budget"
        )
    facts = {
        "sha256": sha256_of(path),
        "size_bytes": size,
        "user_version": user_version,
        "applied_migrations": applied,
        "row_counts": counts,
    }
    return problems, facts


def run(fixtures_dir: Path, update: bool = False) -> list[str]:
    """Validate (or with ``update``, refresh) the snapshot checklist.

    Returns the list of problems; an empty list means the checklist passed.
    """
    manifest_path = fixtures_dir / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    problems: list[str] = []
    for entry in manifest["snapshots"]:
        path = fixtures_dir / entry["file"]
        if not path.is_file():
            problems.append(f"{entry['file']}: missing snapshot file")
            continue
        entry_problems, facts = check_snapshot(path)
        problems.extend(entry_problems)
        if entry["source_schema_version"] != facts["user_version"]:
            problems.append(
                f"{entry['file']}: manifest version {entry['source_schema_version']}"
                f" != user_version {facts['user_version']}"
            )
        if entry["source_schema_version"] != facts["applied_migrations"]:
            problems.append(
                f"{entry['file']}: applied history {facts['applied_migrations']}"
                f" != declared {entry['source_schema_version']}"
            )
        if update:
            entry.update(facts)
        else:
            for key in ("sha256", "size_bytes", "row_counts", "user_version", "applied_migrations"):
                if entry.get(key) != facts[key]:
                    problems.append(
                        f"{entry['file']}: manifest {key} mismatch"
                        f" ({entry.get(key)!r} != {facts[key]!r}); rerun with --update"
                    )
    if update:
        manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--update", action="store_true", help="refresh computed manifest fields")
    parser.add_argument("--fixtures-dir", type=Path, default=FIXTURES_DIR)
    args = parser.parse_args()
    problems = run(args.fixtures_dir, args.update)
    if problems:
        for problem in problems:
            print(f"FAIL {problem}", file=sys.stderr)
        return 1
    print(f"golden-db checklist passed for {args.fixtures_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
