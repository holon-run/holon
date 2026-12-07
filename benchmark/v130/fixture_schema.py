"""Rebuild an empty v129 database from v125 golden DDL and published migrations."""

import hashlib
import re
import sqlite3
import subprocess
from contextlib import closing


V129_COMMIT = "58a823f5f318522ef1bc2cbd43dde9430200a65c"
GOLDEN = "tests/fixtures/golden_db/v125_pre_canonical_scheduling.sqlite"
GOLDEN_SHA256 = "7e50b3b7ca94f6ccf5f6e8d42438ece8dc376315d1b941308ae6d5c32bb12d25"
STORAGE = "crates/holon-storage/src"
AT = "2026-01-01T00:00:00.000Z"
MIGRATIONS = {
    126: "provider_recovery_successors",
    127: "acp_model_requests",
    128: "canonical_scheduling_ownership",
    129: "canonical_current_read_ownership",
}

# All inputs scanned by the historical v128 Scheduling and v129 CurrentRead
# backfills (ownership tables on the right are created by their real DDL).
# The Rust hooks cannot produce writes when these tables have no rows. Do not
# use this procedure to migrate a populated database.
BACKFILL_INPUTS = {
    128: (
        "scheduling_domain_records", "scheduling_domain_current",
        "episode_continuity_seeds", "agent_episode_continuity", "timers",
        "timer_wakes", "external_triggers",
    ),
    129: ("current_read_qualification", "episode_memory_results", "agent_episode_continuity"),
}


def digest_file(path):
    with path.open("rb") as stream:
        digest = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def historical_source(root, path):
    try:
        return subprocess.check_output(
            ["git", "show", f"{V129_COMMIT}:{STORAGE}/{path}"], cwd=root,
            stderr=subprocess.PIPE, text=True,
        )
    except subprocess.CalledProcessError as error:
        raise ValueError(f"checkout must have local Git history for {V129_COMMIT}: {path}") from error


def match_one(pattern, source):
    values = re.findall(pattern, source, re.DOTALL)
    if len(values) != 1:
        raise ValueError(f"expected a single match in pinned v129 source: {pattern}")
    return values[0]


def migration_sql(root):
    registry = historical_source(root, "migrations.rs")
    for version, name in MIGRATIONS.items():
        declaration = rf'version: {version},\s+name: "{name}",\s+sql: '
        if version <= 127:
            sql = match_one(declaration + r'r#"(.*?)"#,', registry)
        else:
            match_one(declaration + rf'(schema::{name.upper()}_SCHEMA),', registry)
            sql = historical_source(root, f"schema/{name}.sql")
        if version == 129:
            # This index is concatenated with canonical_current_read_ownership.sql
            # in event_page.rs, rather than stored in the .sql file.
            index_source = historical_source(root, "schema/event_page.rs")
            expression = match_one(r'r#"(CASE WHEN json_valid\(data_json\).*?)"#', index_source)
            before, after = match_one(
                r'const CANONICAL_CURRENT_READ_OWNERSHIP_SCHEMA: &str = concat!\(\s*'
                r'include_str!\("canonical_current_read_ownership.sql"\),\s*"\\n",\s*'
                r'"([^"]+)",\s*event_page_kind_key!\(\),\s*"([^"]+)"\s*\);',
                index_source,
            )
            sql += "\n" + re.sub(r"\\\n[ \t]*", "", before) + expression + after
        yield version, name, sql


def build_schema(connection, root):
    golden = root / GOLDEN
    if digest_file(golden) != GOLDEN_SHA256:
        raise ValueError("checked-in golden v125 database does not match pinned SHA-256")
    with closing(sqlite3.connect(f"{golden.as_uri()}?mode=ro&immutable=1", uri=True)) as source:
        ledger = source.execute(
            "SELECT version,name,applied_at FROM schema_migrations ORDER BY version"
        ).fetchall()
        if [row[0] for row in ledger] != list(range(1, 126)):
            raise ValueError("unexpected golden v125 migration history")
        # Replay DDL only. Never copy agent, recovery, or business rows from the
        # golden image. Existing object SQL is already the post-v125 layout.
        with connection:
            for (sql,) in source.execute(
                "SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL "
                "AND name NOT GLOB 'sqlite_*' ORDER BY rowid"
            ):
                connection.execute(sql)
            for table, rows in (
                ("schema_migrations", ledger),
                ("schema_migration_baselines", source.execute(
                    "SELECT * FROM schema_migration_baselines ORDER BY baseline_id"
                )),
            ):
                for row in rows:
                    placeholders = ",".join("?" for _ in row)
                    connection.execute(f"INSERT INTO {table} VALUES ({placeholders})", row)

    hashes = {}
    for version, name, sql in migration_sql(root):
        # Mirror the historical migration transaction: apply actual SQL before
        # recording the corresponding ledger entry. Runtime reads the ledger,
        # not SQLite's PRAGMA user_version, which is intentionally untouched.
        connection.executescript("BEGIN IMMEDIATE;\n" + sql)
        with connection:
            for table in BACKFILL_INPUTS.get(version, ()):
                if connection.execute(f"SELECT 1 FROM {table} LIMIT 1").fetchone():
                    raise ValueError(f"v{version} Rust backfill is not a no-op: {table}")
            connection.execute(
                "INSERT INTO schema_migrations (version,name,applied_at) VALUES (?,?,?)",
                (version, name, AT),
            )
        hashes[str(version)] = hashlib.sha256(sql.encode()).hexdigest()

    if connection.execute("SELECT MAX(version),COUNT(*) FROM schema_migrations").fetchone() != (129, 129):
        raise ValueError("unexpected final migration ledger")
    return hashes
