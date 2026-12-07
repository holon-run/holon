#!/usr/bin/env python3
"""Generate a disposable, offline v129 InputEvidence benchmark home."""

import argparse
import hashlib
import json
import random
import sqlite3
import sys
from collections import Counter, defaultdict
from contextlib import closing
from pathlib import Path

sys.dont_write_bytecode = True
from fixture_schema import AT, GOLDEN, GOLDEN_SHA256, V129_COMMIT, build_schema, digest_file


ROOT = Path(__file__).resolve().parents[2]
DB = Path("state/runtime.sqlite")
DEFAULT_SEED = 4954
BOUNDARY = "synthetic-v130-benchmark-boundary"
BATCH = 2048
FAMILIES = ("message", "turn", "tool_execution", "brief", "transcript")
BODY_TABLES = dict(zip(FAMILIES, ("messages", "turn_records", "tool_executions", "briefs",
                                 "transcript_entries")))
INSERT_BODY = {
    "message": """INSERT INTO messages
        (evidence_id,agent_id,message_id,message_seq,created_at,kind,payload_json)
        VALUES (?,?,?,?,?,'operator_prompt',?)""",
    "turn": """INSERT INTO turn_records
        (turn_id,agent_id,turn_index,created_at,completed_at,terminal_kind,
         owner_kind,owner_id,payload_json)
        VALUES (?,?,?,?,?,'completed','agent_lifecycle',?,?)""",
    "tool_execution": """INSERT INTO tool_executions
        (evidence_id,agent_id,created_at,kind,content_hash,payload_json)
        VALUES (?,?,?,'benchmark_noop',?,?)""",
    "brief": """INSERT INTO briefs
        (evidence_id,agent_id,created_at,kind,payload_json)
        VALUES (?,?,?,'result',?)""",
    "transcript": """INSERT INTO transcript_entries
        (evidence_id,agent_id,transcript_seq,created_at,kind,payload_json)
        VALUES (?,?,?,?,'incoming_message',?)""",
}


def compact(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False)


def digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def make_body(family, record, agent, seq, text):
    base = dict(id=record, agent_id=agent, created_at=AT)
    fp = dict(content_hash=None, sequence=None, turn_index=None, created_at=AT, owner_kind=None,
              owner_id=None, revision_marker="canonical_body", payload_bytes=0,
              related_turn_id=None, frozen_payload_digest=None)
    if family == "message":
        payload = dict(
            base, message_seq=seq, kind="operator_prompt",
            origin=dict(kind="operator", actor_id="synthetic-benchmark"), authority_class="operator_instruction",
            priority="normal", trigger_kind="operator_input", body=dict(type="text", text=text),
            metadata={},
        )
        columns = (record, agent, record, seq, AT)
        fp["sequence"] = seq
    elif family == "turn":
        payload = dict(
            turn_id=record, agent_id=agent, turn_index=seq, created_at=AT,
            owner=dict(kind="agent_lifecycle", agent_id=agent),
            terminal=dict(kind="completed", completed_at=AT, duration_ms=0),
        )
        columns = (record, agent, seq, AT, AT, agent)
        fp.update(turn_index=seq, owner_kind="agent_lifecycle", owner_id=agent)
    elif family == "tool_execution":
        payload = dict(
            base, tool_name="benchmark_noop", completed_at=AT, authority_class="runtime_instruction",
            status="success", input={"benchmark": text}, output={}, summary=text,
        )
        columns = (record, agent, AT)
    elif family == "brief":
        payload = dict(base, kind="result", text=text)
        columns = (record, agent, AT)
        fp["revision_marker"] = "0"
    else:
        payload = dict(base, transcript_seq=seq, kind="incoming_message", data={"text": text})
        columns = (record, agent, seq, AT)
        fp["sequence"] = seq
    body = compact(payload)
    if family == "tool_execution":
        fp["content_hash"] = "sha256:" + digest(body)
        columns = (*columns, fp["content_hash"])
    fp["payload_bytes"] = len(body.encode())
    return (*columns, body), fp, digest(body)


def empty_upgrade_roots():
    # A legacy scope with no Work or Task history still needs to record that
    # its upgrade captured those empty domains; daemon bootstrap checks these
    # fixed proofs after the schema migrations have committed.
    return compact(dict(
        work_item_ids=[], source_refs=[], record_digests={}, unavailable_refs=[],
        work_domain_checkpoint=dict(
            policy_version=1, result_table_observed=True,
            nonopen=dict(work_item_ids=[], is_exhaustive=True),
            record_digests={}, unavailable_refs=[], latest_results={},
            completion_sources={}, turn_wait_keys={}, task_wait_keys={}, trigger_wait_keys={},
        ),
        task_domain_checkpoint=dict(
            policy_version=1, task_table_observed=True, result_table_observed=True,
            record_digests={}, projection_digests={}, unavailable_refs=[],
            terminal=dict(task_ids=[], is_exhaustive=True),
        ),
    ))


def register_scopes(db, agents):
    db.execute(
        "INSERT INTO runtime_metadata (key,value,created_at,updated_at) VALUES (?,?,?,?)",
        ("episode_continuity/v1/upgrade_boundary", BOUNDARY, AT, AT),
    )
    for agent in agents:
        # Current evidence in incarnation 2 must not be confused with v129
        # archived incarnation 1 entries with the same agent_id.
        identity = dict(
            agent_id=agent, kind="named", visibility="public", ownership="self_owned",
            profile_preset="public_named", status="active", revision=0, incarnation=2,
            created_at=AT, updated_at=AT,
        )
        db.execute(
            """INSERT INTO agent_identities
               (agent_id,kind,visibility,ownership,profile_preset,status,created_at,updated_at,payload_json)
               VALUES (?,'named','public','self_owned','public_named','active',?,?,?)""",
            (agent, AT, AT, compact(identity)),
        )
        seed_id = agent + "-seed"
        db.execute(
            """INSERT INTO episode_continuity_seeds
               (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
                roots_json,candidate_payloads_json,import_required,captured_at)
               VALUES (?,?,1,?,2,'upgrade_identity',?,'{}',0,?)""",
            (seed_id, agent, BOUNDARY, empty_upgrade_roots(), AT),
        )
        db.execute("INSERT INTO agent_episode_continuity VALUES (?,2,1,'legacy_adopted',?,?)",
                   (agent, seed_id, AT))
        db.executemany("INSERT INTO input_query_birth_cursors VALUES (?,?,0)", ((agent, 1), (agent, 2)))


def agent_rows(rows, distribution):
    count = min(32, max(2, rows // (2 * len(FAMILIES))))
    if distribution == "balanced":
        return [rows // count + int(i < rows % count) for i in range(count)]
    # Keep a nonempty cold tail even for tiny developer fixtures.
    cold = max(count - 1, rows // 100)
    return [rows - cold] + [
        cold // (count - 1) + int(i < cold % (count - 1)) for i in range(count - 1)
    ]


def populate(db, rows, distribution, seed):
    sizes = agent_rows(rows, distribution)
    agents = [f"synthetic-agent-{i:02d}" for i in range(len(sizes))]
    rng = random.Random(seed)
    with db:
        register_scopes(db, agents)
        for agent, size in zip(agents, sizes):
            seed_id = agent + "-seed"
            fixed_manifest = []
            offset = rng.randrange(len(FAMILIES))
            for start in range(0, size, BATCH):
                bodies = defaultdict(list)
                current, births, eligible = [], [], []
                for i in range(start, min(start + BATCH, size)):
                    family = FAMILIES[(i + offset) % len(FAMILIES)]
                    # A stride relatively prime to the family cycle rotates
                    # these cases through all families, even in the hot scope.
                    case = i % 101
                    row_id = f"{agent}-{family}-{i + 1:07d}"
                    columns, fp, content_digest = make_body(
                        family, row_id, agent, i + 1, f"synthetic benchmark {rng.getrandbits(64):016x}"
                    )
                    bodies[family].append(columns)
                    if case == 1:  # no present proof; exercise fixed-member validation
                        fp["frozen_payload_digest"] = content_digest
                        raw = compact(fp)
                        eligible.append((seed_id, family, row_id, raw))
                        fixed_manifest.append(({"family": family, "id": row_id}, raw, None))
                    else:
                        availability = "pruned" if case == 2 else "present"
                        inc = 1 if case == 3 else 2
                        current.append((agent, inc, family, row_id, i + 1, content_digest,
                                        compact(fp), availability, seed_id))
                        if availability == "present":
                            births.append((agent, inc, family, row_id, i + 1))
                for family, params in bodies.items():
                    db.executemany(INSERT_BODY[family], params)
                db.executemany(
                    """INSERT INTO input_evidence_current
                       (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                        fingerprint_json,availability,qualification,seed_id)
                       VALUES (?,?,?,?,?,?,?,?,'committed_writer',?)""", current,
                )
                db.executemany("INSERT INTO input_query_birth_members VALUES (?,?,?,?,?)", births)
                db.executemany("INSERT INTO input_evidence_eligibility VALUES (?,'upgrade',?,?,?,1)", eligible)
            # Sort by the Rust InputEvidenceFamily enum order, then by id.
            fixed_manifest.sort(key=lambda member: (FAMILIES.index(member[0]["family"]), member[0]["id"]))
            empty_digest = digest("[]")
            capture_digest = digest(compact((fixed_manifest, empty_digest, empty_digest)))
            db.execute("INSERT INTO input_evidence_captures VALUES (?,'upgrade',1,1,?)",
                       (seed_id, capture_digest))
            db.execute("UPDATE input_query_birth_cursors SET high_water=? WHERE agent_id=?", (size, agent))


def report_rows(db, requested):
    by_agent = defaultdict(Counter)
    cases = Counter()
    for agent, family, branch, count in db.execute(
        """SELECT agent_id,family,CASE WHEN availability='pruned' THEN 'tombstone'
               WHEN identity_incarnation=1 THEN 'prior_generation' ELSE 'scoped_current' END,COUNT(*)
           FROM input_evidence_current GROUP BY 1,2,3
           UNION ALL
           SELECT s.agent_id,e.family,'fixed_seed',COUNT(*)
           FROM input_evidence_eligibility e JOIN episode_continuity_seeds s USING(seed_id)
           GROUP BY 1,2"""
    ):
        by_agent[agent][family] += count
        cases[branch] += count
    total = sum(cases.values())
    if total != requested or db.execute("PRAGMA foreign_key_check").fetchone():
        raise ValueError(f"fixture rows or foreign keys invalid: expected {requested}, found {total}")
    families = sum(by_agent.values(), Counter())
    for family, table in BODY_TABLES.items():
        counts = dict(db.execute(f"SELECT agent_id,COUNT(*) FROM {table} GROUP BY agent_id"))
        expected = {agent: rows[family] for agent, rows in by_agent.items() if rows[family]}
        if counts != expected:
            raise ValueError(f"canonical {family} body counts differ from evidence rows")
    return {
        "actual_rows": total,
        "rows_by_family": dict(families),
        "rows_by_agent": {
            agent: {"total": sum(counts.values()), "by_family": dict(counts)}
            for agent, counts in by_agent.items()
        },
        "rows_by_v130_case": dict(cases),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", required=True, type=Path, help="new directory; no existing home is opened")
    parser.add_argument("--rows", required=True, type=int, help="input evidence rows (benchmark sizes: 10000 and 1000000)")
    parser.add_argument("--distribution", required=True, choices=("balanced", "concentrated"))
    parser.add_argument("--seed", type=int, default=DEFAULT_SEED)
    args = parser.parse_args()
    if args.rows < 2:
        parser.error("--rows must be at least 2")
    try:
        args.output_dir.mkdir(mode=0o700)  # intentionally reject existing directories and symlinks
        path = args.output_dir / DB
        path.parent.mkdir(mode=0o700)
        with closing(sqlite3.connect(path)) as db:
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("PRAGMA page_size=4096")
            db.execute("PRAGMA journal_mode=DELETE")
            sql_hashes = build_schema(db, ROOT)
            populate(db, args.rows, args.distribution, args.seed)
            row_report = report_rows(db, args.rows)
            (sqlite_user_version,) = db.execute("PRAGMA user_version").fetchone()
        result = dict(
            manifest_version=1, synthetic=True, schema_version=129, sqlite_user_version=sqlite_user_version,
            database=DB.as_posix(),
            seed=args.seed, requested_rows=args.rows, distribution=args.distribution,
            **row_report,
            database_sha256=digest_file(path), database_bytes=path.stat().st_size,
            sqlite_version=sqlite3.sqlite_version, python_version=".".join(map(str, sys.version_info[:3])),
            schema_provenance={
                "golden_v125": GOLDEN, "golden_v125_sha256": GOLDEN_SHA256,
                "historical_commit": V129_COMMIT, "migration_sql_sha256": sql_hashes,
            },
            generator_sha256={name: digest_file(Path(__file__).with_name(name))
                              for name in ("generate.py", "fixture_schema.py")},
        )
        text = json.dumps(result, indent=2, sort_keys=True) + "\n"
        (args.output_dir / "manifest.json").write_text(text, encoding="utf-8")
        sys.stdout.write(text)
    except (OSError, sqlite3.Error, ValueError) as error:
        parser.exit(1, f"fixture generation failed (no usable fixture without manifest.json): {error}\n")


if __name__ == "__main__":
    main()
