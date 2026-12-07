#!/usr/bin/env python3
"""Unit tests for benchmark/v130/compare.py (stdlib unittest only)."""

import json
import os
import shutil
import tempfile
import unittest
from pathlib import Path

import sys

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, str(Path(__file__).resolve().parent))
import compare  # noqa: E402


SAMPLE_STDERR = """2026-12-07T08:00:00.001Z  INFO holon::startup: startup phase startup_id=s1 agent_id=None generation=1 phase=storage_prepare state=started outcome="" elapsed_ms=0
2026-12-07T08:00:00.002Z  INFO holon::storage: runtime schema backup timings generation_ms=11 validation_ms=22 elapsed_ms=34
2026-12-07T08:00:00.003Z  INFO holon::storage: starting runtime database migration migration_version=130 migration_name=canonical_input_evidence_ownership
2026-12-07T08:00:00.004Z  INFO holon::storage: finished runtime database migration migration_version=130 migration_name=canonical_input_evidence_ownership duration_ms=210
2026-12-07T08:00:00.005Z  INFO holon::startup: v130 backfill phase finished phase=tombstone_backfill elapsed_ms=101
2026-12-07T08:00:00.006Z  INFO holon::startup: v130 backfill phase finished phase=scope_backfill elapsed_ms=202
2026-12-07T08:00:00.007Z  INFO holon::startup: v130 backfill phase finished phase=recovery_outcome_backfill elapsed_ms=303
2026-12-07T08:00:00.008Z  INFO holon::startup: startup phase counters startup_id=s1 phase=storage_prepare state=counters elapsed_ms=560 rows_scanned=7
2026-12-07T08:00:00.009Z  INFO holon::startup: startup phase startup_id=s1 agent_id=None generation=1 phase=storage_prepare state=finished outcome="" elapsed_ms=560
2026-12-07T08:00:00.010Z  INFO unrelated_target: noise=1
"""


class ParseLogTextTest(unittest.TestCase):
    def test_extracts_full_v130_contract(self):
        events = compare.parse_log_text(SAMPLE_STDERR)
        self.assertEqual(len(events["backfill_finished"]), 3)
        self.assertEqual(
            [e["phase"] for e in events["backfill_finished"]],
            [
                "tombstone_backfill",
                "scope_backfill",
                "recovery_outcome_backfill",
            ],
        )
        self.assertEqual(
            [e["elapsed_ms"] for e in events["backfill_finished"]], [101, 202, 303]
        )
        backup = events["backup_timings"][0]
        self.assertEqual(
            (backup["generation_ms"], backup["validation_ms"], backup["elapsed_ms"]),
            (11, 22, 34),
        )
        states = [(e["phase"], e["state"]) for e in events["startup_phase"]]
        self.assertEqual(
            states,
            [
                ("storage_prepare", "started"),
                ("storage_prepare", "finished"),
            ],
        )
        self.assertEqual(len(events["migration"]), 2)
        self.assertEqual(events["migration"][1]["duration_ms"], 210)

    def test_summarize_log_events(self):
        summary = compare.summarize_log_events(compare.parse_log_text(SAMPLE_STDERR))
        self.assertTrue(summary["storage_prepare_started_signal"])
        self.assertEqual(summary["storage_prepare_elapsed_ms"], 560)
        self.assertEqual(
            summary["backfill_ms"],
            {
                "tombstone_backfill": 101,
                "scope_backfill": 202,
                "recovery_outcome_backfill": 303,
            },
        )
        self.assertEqual(summary["missing_backfill_phases"], [])
        self.assertEqual(summary["backup_timings"]["elapsed_ms"], 34)
        self.assertEqual(
            summary["migrations_finished"],
            [
                {
                    "version": 130,
                    "name": "canonical_input_evidence_ownership",
                    "duration_ms": 210,
                }
            ],
        )

    def test_baseline_without_segments(self):
        summary = compare.summarize_log_events(
            compare.parse_log_text("2026-12-07T08:00:00.010Z  INFO other: noise\n")
        )
        self.assertFalse(summary["storage_prepare_started_signal"])
        self.assertIsNone(summary["storage_prepare_elapsed_ms"])
        self.assertEqual(summary["backfill_ms"], {})
        self.assertEqual(
            summary["missing_backfill_phases"],
            list(compare.EXPECTED_BACKFILL_PHASES),
        )
        self.assertIsNone(summary["backup_timings"])


class ParseGitShaTest(unittest.TestCase):
    def test_release_shape(self):
        self.assertEqual(
            compare.parse_embedded_git_sha("0.63.0 (0fd346182)"),
            ("0fd346182", False),
        )

    def test_dirty_shape(self):
        sha, dirty = compare.parse_embedded_git_sha("0.64.0 (4c2cf995b-dirty)")
        self.assertEqual(sha, "4c2cf995b")
        self.assertTrue(dirty)

    def test_no_sha(self):
        self.assertEqual(
            compare.parse_embedded_git_sha("0.63.0"), (None, False)
        )


class ProbeBinaryTest(unittest.TestCase):
    def _make_stub(self, tmp: Path) -> Path:
        stub = tmp / "holon-stub"
        stub.write_text('#!/bin/sh\necho "0.63.0 (0fd346182)"\n')
        stub.chmod(0o755)
        return stub

    def test_record_and_matching_expectations(self):
        with tempfile.TemporaryDirectory() as raw_tmp:
            tmp = Path(raw_tmp)
            stub = self._make_stub(tmp)
            record = compare.probe_binary(
                "baseline",
                stub,
                expect_sha256=compare.sha256_file(stub),
                expect_git_sha="0fd346182",
            )
            self.assertEqual(record["sha256"], compare.sha256_file(stub))
            self.assertEqual(record["git_sha"], "0fd346182")
            self.assertEqual(record["version_cmd"], ["version"])

    def test_sha256_mismatch_rejected(self):
        with tempfile.TemporaryDirectory() as raw_tmp:
            stub = self._make_stub(Path(raw_tmp))
            with self.assertRaises(compare.BinaryVerificationError):
                compare.probe_binary("baseline", stub, expect_sha256="0" * 64)

    def test_git_sha_mismatch_rejected(self):
        with tempfile.TemporaryDirectory() as raw_tmp:
            stub = self._make_stub(Path(raw_tmp))
            with self.assertRaises(compare.BinaryVerificationError):
                compare.probe_binary("baseline", stub, expect_git_sha="deadbee")


class BuildPlanTest(unittest.TestCase):
    def test_interleaving_counts_and_adjacency(self):
        versions = [
            compare.VersionSpec("baseline", Path("/bin/true")),
            compare.VersionSpec("candidate", Path("/bin/true")),
        ]
        tiers = [
            compare.Tier("small", Path("/tmp/small")),
            compare.Tier("large", Path("/tmp/large")),
        ]
        plan = compare.build_plan(versions, tiers, rounds=3)
        self.assertEqual(len(plan), 12)
        counts = {}
        for spec in plan:
            counts[(spec.version.label, spec.tier.name)] = (
                counts.get((spec.version.label, spec.tier.name), 0) + 1
            )
        self.assertEqual(
            counts,
            {("baseline", "small"): 3, ("baseline", "large"): 3,
             ("candidate", "small"): 3, ("candidate", "large"): 3},
        )
        for index in range(0, len(plan), 2):
            first, second = plan[index], plan[index + 1]
            self.assertEqual(first.round_index, second.round_index)
            self.assertEqual(first.tier.name, second.tier.name)
            self.assertNotEqual(first.version.label, second.version.label)
        rounds_seen = [spec.round_index for spec in plan]
        self.assertEqual(rounds_seen, [1] * 4 + [2] * 4 + [3] * 4)


class RunnerSmokeTest(unittest.TestCase):
    def test_synthetic_round_and_censored_timeout(self):
        stub_source = '''
import os, sys, time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

if sys.argv[1] == "version":
    print("0.0.0 (123abcd)")
    raise SystemExit

assert os.getenv("OPENAI_BASE_URL") == "http://127.0.0.1:1"
assert os.getenv("OPENAI_API_KEY") == "v130-synthetic-placeholder-not-a-credential"
assert not (Path(os.environ["HOLON_HOME"]) / ".env").exists()
stamp = datetime.now(timezone.utc).isoformat()
print(f"{stamp} INFO holon::daemon::lifecycle: starting pre-server runtime preparation", file=sys.stderr, flush=True)
print(f"{stamp} INFO holon::storage: finished runtime database migration migration_version=130 duration_ms=17",
      file=sys.stderr, flush=True)

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        assert self.path == "/health"
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"startup":{"phase":"ready"}}')

addr = sys.argv[sys.argv.index("--listen") + 1]
host, port = addr.split(":")
server = HTTPServer((host, int(port)), Handler)
print(f"Holon listening on {addr}", flush=True)
server.serve_forever()
'''
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fixture = root / "fixture"
            db = fixture / "state/runtime.sqlite"
            db.parent.mkdir(parents=True)
            db.write_bytes(b"fixture database test double")
            (fixture / ".env").write_text("must not be copied", encoding="utf-8")
            (fixture / "manifest.json").write_text(json.dumps({
                "manifest_version": 1, "synthetic": True, "schema_version": 129,
                "database": "state/runtime.sqlite", "database_bytes": db.stat().st_size,
                "database_sha256": compare.sha256_file(db), "actual_rows": 2,
            }), encoding="utf-8")
            stub = root / "stub"
            manifest = root / "manifest.json"
            for name, body, expected_rc in (
                ("ready", stub_source, 0),
                ("timeout", stub_source.replace("server.serve_forever()", "time.sleep(30)"), 1),
            ):
                with self.subTest(name=name):
                    stub.write_text(f"#!{sys.executable}\n" + body, encoding="utf-8")
                    stub.chmod(0o755)
                    manifest.write_text(json.dumps({
                        "schema": 1,
                        "versions": [{"label": "raw", "bin": "stub", "expect_git_sha": "123abcd",
                                      "expect_sha256": compare.sha256_file(stub)}],
                        "tiers": [{"name": "small", "fixture": "fixture"}],
                        "rounds": 1, "stop_timeout_s": 0.1,
                        "per_round_timeout_s": 2 if name == "ready" else 0.5,
                    }), encoding="utf-8")
                    out = root / name
                    result = compare.main([
                        "--manifest", str(manifest), "--out", str(out), "--tmp-root",
                        str(root / "copies"), "--min-free-mb", "1", "--allow-fewer-rounds",
                    ])
                    self.assertEqual(result, expected_rc)
                    data = json.loads((out / "results.json").read_text())
                    (record,) = data["rounds"]
                    self.assertEqual(record["log_summary"]["v130_ms"], 17)
                    self.assertEqual(data["config"]["tiers"][0]["receipt"]["actual_rows"], 2)
                    if name == "ready":
                        self.assertEqual(record["status"], "ok")
                        self.assertGreaterEqual(record["total_ready_ms"], 0)
                    else:
                        self.assertEqual(record["status"], "timeout")
                        self.assertIsNone(record["total_ready_ms"])
                        self.assertGreater(record["total_ready_ms_lower_bound"], 0)
                    self.assertFalse(any((root / "copies").iterdir()))
