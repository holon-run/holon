"""Apply one verified Holon inbox entry to a local SQLite database."""

import argparse
from contextlib import closing
import json
import sqlite3
import sys


SCHEMA = """
CREATE TABLE IF NOT EXISTS processed_operations (
    consumer_scope TEXT NOT NULL,
    action TEXT NOT NULL,
    operation_key TEXT NOT NULL,
    PRIMARY KEY (consumer_scope, action, operation_key)
);

CREATE TABLE IF NOT EXISTS effects (
    id INTEGER PRIMARY KEY,
    consumer_scope TEXT NOT NULL,
    action TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    operation_key TEXT
);
"""


def nonblank(value):
    return isinstance(value, str) and bool(value.strip())


def read_entry(detail, args):
    metadata = detail.get("metadata") if isinstance(detail, dict) else None
    if not isinstance(metadata, dict):
        raise ValueError("expected one Holon inbox detail object with metadata")
    if metadata.get("owner_agent_id") != args.owner_agent:
        raise ValueError("inbox entry does not belong to the configured owner")
    entry = metadata.get("entry")
    entry_id = entry.get("entry_id") if isinstance(entry, dict) else None
    if not nonblank(entry_id):
        raise ValueError("expected metadata.entry.entry_id")

    # Do not read a key or trust signal from the event payload or provenance.
    key = metadata.get("operation_key")
    if key is not None:
        if not nonblank(key):
            raise ValueError("metadata.operation_key must be a nonblank string")
        generation = metadata.get("binding_generation")
        binding = metadata.get("binding_id")
        if (
            args.trusted_binding is None
            or type(generation) is not int
            or (binding, generation) != args.trusted_binding
        ):
            raise ValueError("operation key does not come from the trusted binding generation")
    return entry_id, key


def consume(db, args, entry_id, key):
    scope = (args.consumer, args.action)
    with db:
        db.execute("BEGIN IMMEDIATE")
        if key is not None:
            claim = db.execute(
                """
                INSERT INTO processed_operations (consumer_scope, action, operation_key)
                VALUES (?, ?, ?)
                ON CONFLICT (consumer_scope, action, operation_key) DO NOTHING
                """,
                (*scope, key),
            )
            if claim.rowcount == 0:
                return "duplicate"
        db.execute(
            "INSERT INTO effects (consumer_scope, action, entry_id, operation_key) VALUES (?, ?, ?, ?)",
            (*scope, entry_id, key),
        )
        if args.fail_before_commit:
            raise ValueError("simulated failure before commit")
    return "applied"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True, help="path shared by consumer processes")
    parser.add_argument("--consumer", required=True, help="locally configured consumer scope")
    parser.add_argument("--action", required=True, help="locally configured processing action")
    parser.add_argument("--owner-agent", required=True, help="expected Holon inbox owner")
    parser.add_argument(
        "--verified-inbox-input",
        action="store_true",
        help="assert stdin came through the trusted inbox read path (or is the demo fixture)",
    )
    parser.add_argument(
        "--trusted-binding",
        nargs=2,
        metavar=("ID", "GENERATION"),
        help="locally configured binding generation allowed to supply operation keys",
    )
    parser.add_argument(
        "--fail-before-commit", action="store_true", help="demo: roll back a new effect"
    )
    args = parser.parse_args()
    if not args.verified_inbox_input:
        parser.error("--verified-inbox-input is required; do not pass raw events")
    if not all(nonblank(value) for value in (args.consumer, args.action, args.owner_agent)):
        parser.error("consumer, action, and owner-agent must not be blank")
    if args.trusted_binding is not None:
        binding, generation = args.trusted_binding
        if not nonblank(binding) or not generation.isascii() or not generation.isdecimal():
            parser.error("--trusted-binding needs a binding ID and nonnegative generation")
        try:
            args.trusted_binding = (binding, int(generation))
        except ValueError:
            parser.error("invalid --trusted-binding generation")

    try:
        entry_id, key = read_entry(json.load(sys.stdin), args)
        with closing(sqlite3.connect(args.db, timeout=10)) as db:
            db.executescript(SCHEMA)
            result = consume(db, args, entry_id, key)
    except (ValueError, sqlite3.Error) as error:
        print(f"consume: {error}", file=sys.stderr)
        return 1
    print(json.dumps({"result": result, "entry_id": entry_id}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
