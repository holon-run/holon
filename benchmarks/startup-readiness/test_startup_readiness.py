#!/usr/bin/env python3
"""Unit and abnormal-cleanup tests for benchmarks/startup-readiness (#5317)."""

from __future__ import annotations

import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import fixture as fx  # noqa: E402
import run  # noqa: E402


class ReadinessGateTests(unittest.TestCase):
    def test_reconciling_http_200_is_not_ready(self) -> None:
        self.assertFalse(
            fx.is_healthy_and_ready(
                200,
                {"ok": True, "healthy": False, "startup": {"phase": "reconciling", "elapsed_ms": 50}},
            )
        )
        self.assertFalse(
            fx.is_healthy_and_ready(
                200,
                {"ok": True, "healthy": True, "startup": {"phase": "reconciling", "elapsed_ms": 50}},
            )
        )
        self.assertFalse(
            fx.is_healthy_and_ready(
                200,
                {"ok": True, "healthy": False, "startup": {"phase": "ready", "elapsed_ms": 50}},
            )
        )
        self.assertFalse(
            fx.is_healthy_and_ready(
                503,
                {"ok": True, "healthy": True, "startup": {"phase": "ready", "elapsed_ms": 50}},
            )
        )
        self.assertTrue(
            fx.is_healthy_and_ready(
                200,
                {"ok": True, "healthy": True, "startup": {"phase": "ready", "elapsed_ms": 50}},
            )
        )


class LogParserTests(unittest.TestCase):
    def test_parses_current_and_future_5316_startup_logs(self) -> None:
        sample = textwrap.dedent(
            """\
            2026-12-14T08:00:00.001Z  INFO holon::startup: startup phase startup_id=startup_abc phase="storage_prepare" state="finished" outcome="ok" elapsed_ms=14 error_class=""
            2026-12-14T08:00:00.002Z  INFO holon::startup: startup phase startup_id=startup_abc phase="storage_prepare.open_lock" state="finished" outcome="ok" elapsed_ms=6 error_class=""
            2026-12-14T08:00:00.010Z  INFO holon::startup: startup phase startup_id=startup_abc phase="host_init" state="finished" outcome="ok" elapsed_ms=22 error_class=""
            2026-12-14T08:00:00.020Z  INFO holon::startup: startup phase startup_id=startup_abc phase="control_obligations" state="finished" outcome="ok" elapsed_ms=1 error_class=""
            2026-12-14T08:00:00.025Z  INFO holon::startup: startup phase startup_id=startup_abc phase="startup_scope_selection" state="finished" outcome="ok" elapsed_ms=5 error_class=""
            2026-12-14T08:00:00.040Z  INFO holon::startup: startup phase startup_id=startup_abc phase="startup_recovery_tx" state="finished" outcome="ok" elapsed_ms=15 error_class=""
            2026-12-14T08:00:00.080Z  INFO holon::startup: startup phase startup_id=startup_abc phase="startup_checkpoint_settlement" state="finished" outcome="ok" elapsed_ms=40 error_class=""
            2026-12-14T08:00:00.090Z  INFO holon::startup: startup phase startup_id=startup_abc phase="stale_wait_scan" state="finished" outcome="ok" elapsed_ms=4 error_class=""
            2026-12-14T08:00:00.100Z  INFO holon::startup: startup phase startup_id=startup_abc phase="stale_wait_commit" state="finished" outcome="ok" elapsed_ms=10 error_class=""
            2026-12-14T08:00:00.101Z  INFO holon::startup: startup phase startup_id=startup_abc phase="task_stop_sweep" state="finished" outcome="ok" elapsed_ms=1 error_class=""
            2026-12-14T08:00:00.102Z  INFO holon_runtime::host::startup_recovery: startup durable reconciliation completed startup_id=startup_abc queue_entries_changed=7 interrupted_turns=7 superseded_turns=0 orphaned_claim_turns=0 daemon_restart_turns=0 interrupted_execution_attempts=7 work_item_source_revisions_reconciled=0 invariant_violations=0 stale_waits_cancelled=0
            2026-12-14T08:00:00.103Z  INFO holon::startup: startup phase startup_id=startup_abc phase="durable_reconcile" state="finished" outcome="ok" elapsed_ms=80 error_class=""
            2026-12-14T08:00:00.104Z  INFO holon::startup: startup phase counters startup_id=startup_abc phase="durable_reconcile" state="counters" elapsed_ms=80 attributed_ms=76 unattributed_ms=4 rows_scanned=25 rows_decoded=14 bytes_decoded=0 transactions=8 write_tx_count=8 max_write_tx_ms=15 candidates=25 batches=7 skipped=0 failed=0 checkpoints_settled=7
            2026-12-14T08:00:00.120Z  INFO holon_runtime::host::startup_recovery: startup recovery candidates discovered startup_id=startup_abc recovered_queue=7 queue=7 tasks=0 timers=25 waits=25 executions=7 candidates=25 duplicates_removed=46
            2026-12-14T08:00:00.150Z  INFO holon::startup: startup phase startup_id=startup_abc agent_id="active-01" phase="activation" state="finished" outcome="ok" elapsed_ms=12 error_class=""
            2026-12-14T08:00:00.160Z  INFO holon::startup: startup phase startup_id=startup_abc agent_id="active-02" phase="activation" state="finished" outcome="ok" elapsed_ms=18 error_class=""
            2026-12-14T08:00:00.170Z  INFO holon_runtime::host::startup_recovery: startup agent recovery summary startup_id=startup_abc candidates=25 completed=25 skipped=0 quarantined=0 failed=0 pending=0 outcome="ok"
            2026-12-14T08:00:00.180Z  INFO holon::startup: startup phase startup_id=startup_abc phase="serve_startup" state="finished" outcome="ok" elapsed_ms=180 error_class=""
            """
        )
        parsed = run.parse_startup_logs(sample)
        self.assertTrue(parsed["startup_id_present"])
        self.assertEqual(parsed["top_level_ms"]["storage_prepare"], 14)
        self.assertEqual(parsed["top_level_ms"]["host_init"], 22)
        self.assertEqual(parsed["top_level_ms"]["durable_reconcile"], 80)
        self.assertEqual(parsed["durable_reconcile_subphases_ms"]["startup_checkpoint_settlement"], 40)
        self.assertEqual(parsed["durable_reconcile_subphases_ms"]["stale_wait_commit"], 10)
        # Forward-compatible #5316 subphase and extra counter preserved automatically.
        self.assertEqual(parsed["additional_phases_ms"]["storage_prepare.open_lock"], 6)
        self.assertEqual(parsed["phase_counters"]["durable_reconcile"]["checkpoints_settled"], 7)
        self.assertEqual(parsed["agent_activation"]["activation"]["count"], 2)
        self.assertEqual(parsed["agent_activation"]["activation"]["sum_ms"], 30)
        self.assertEqual(parsed["agent_activation"]["activation"]["max_ms"], 18)
        self.assertEqual(parsed["reconciliation_summary"]["interrupted_turns"], 7)
        self.assertEqual(parsed["agent_recovery_summary"]["completed"], 25)


class SummaryAndAnomalyTests(unittest.TestCase):
    def test_separates_medians_from_missing_timeout_error_and_isolated(self) -> None:
        rounds = [
            {
                "round": 1,
                "is_first_run": True,
                "status": "ok",
                "first_probeable_ms": 100.0,
                "healthy_ready_ms": 500.0,
                "peak_rss_kib": 102400,
                "peak_rss_mib": 100.0,
                "phases": {
                    "top_level_ms": {"storage_prepare": 10, "host_init": 20, "durable_reconcile": 50},
                    "durable_reconcile_subphases_ms": {"startup_checkpoint_settlement": 15},
                    "additional_phases_ms": {},
                    "agent_activation": {"activation": {"sum_ms": 40, "max_ms": 10}},
                    "phase_counters": {"durable_reconcile": {"candidates": 25}},
                },
            },
            {
                "round": 2,
                "is_first_run": False,
                "status": "ok",
                "first_probeable_ms": 80.0,
                "healthy_ready_ms": 300.0,
                "peak_rss_kib": 98304,
                "peak_rss_mib": 96.0,
                "phases": {
                    "top_level_ms": {"storage_prepare": 8, "host_init": 16, "durable_reconcile": 40},
                    "durable_reconcile_subphases_ms": {"startup_checkpoint_settlement": 12},
                    "additional_phases_ms": {},
                    "agent_activation": {"activation": {"sum_ms": 30, "max_ms": 8}},
                    "phase_counters": {"durable_reconcile": {"candidates": 25}},
                },
            },
            {
                "round": 3,
                "is_first_run": False,
                "status": "timeout",
                "error": "timed out after 10s",
            },
            {
                "round": 4,
                "is_first_run": False,
                "status": "isolated",
                "verification_failures": ["recovery quarantined=1 > 0"],
                "phases": {"agent_recovery_summary": {"quarantined": 1}},
            },
            {
                "round": 5,
                "is_first_run": False,
                "status": "error",
                "error": "exited early",
            },
        ]
        summary = run.summarize_binary_rounds(rounds, planned_rounds=6)
        self.assertEqual(summary["ok_rounds"], 2)
        self.assertEqual(summary["all_ok_median"]["healthy_ready_ms_median"], 400.0)
        self.assertEqual(summary["first_run"]["healthy_ready_ms"], 500.0)
        self.assertEqual(summary["repeated_ok_median"]["healthy_ready_ms_median"], 300.0)
        self.assertEqual(summary["anomalies"]["missing_rounds"], [6])
        self.assertEqual(len(summary["anomalies"]["timeouts"]), 1)
        self.assertEqual(len(summary["anomalies"]["isolated"]), 1)
        self.assertEqual(len(summary["anomalies"]["errors"]), 1)

    def test_markdown_report_distinguishes_pass_skipped_and_fail_idempotency(self) -> None:
        self.assertEqual(run.format_second_boot_idempotency({"ok": True}), "PASS")
        self.assertEqual(
            run.format_second_boot_idempotency(
                {"ok": False, "skipped_reason": "round 1 status was timeout"}
            ),
            "SKIPPED",
        )
        self.assertEqual(run.format_second_boot_idempotency(None), "SKIPPED")
        self.assertEqual(
            run.format_second_boot_idempotency({"ok": False, "failures": ["duplicate events"]}),
            "FAIL",
        )

        empty_summary = run.summarize_binary_rounds([], planned_rounds=3)
        row_counts = {
            "agent_identities_active": 25,
            "agent_identities_deleted": 0,
            "agent_identity_reservations_retired": 0,
            "agent_deletion_jobs_completed": 0,
            "turn_records_total": 100,
            "dispatch_memory_checkpoints_done": 100,
            "dispatch_memory_checkpoints_unfinished": 0,
            "timers_active": 25,
            "wait_conditions_active": 25,
            "db_size_bytes": 1024,
        }
        report = {
            "schema": run.SCHEMA_VERSION,
            "seed": 5317,
            "profile": "matrix",
            "rounds": 3,
            "environment": {
                "recorded_at_utc": "2026-12-14T00:00:00Z",
                "git_sha": "deadbeef",
                "git_dirty": False,
                "rustc_version": "rustc 1.91.1",
                "python_version": "3.9.12",
                "python_sqlite_version": "3.40.0",
                "os": "Linux",
                "machine": "x86_64",
                "cpu_count": 8,
                "disk_filesystem_type": "ext4",
                "cache_policy": {"os_page_cache": "unknown"},
            },
            "binaries": {
                "baseline": {
                    "profile_hint": "release",
                    "version": "holon 0.64.0",
                    "sha256": "0" * 64,
                    "size_bytes": 100,
                }
            },
            "cells": [
                {
                    "id": "cell-pass",
                    "fixture": {"validation": {"row_counts": row_counts}},
                    "binaries": {
                        "baseline": {
                            "summary": empty_summary,
                            "second_boot_idempotency": {"ok": True},
                        }
                    },
                },
                {
                    "id": "cell-skipped",
                    "fixture": {"validation": {"row_counts": row_counts}},
                    "binaries": {
                        "baseline": {
                            "summary": empty_summary,
                            "second_boot_idempotency": {
                                "ok": False,
                                "skipped_reason": "round 1 status was timeout",
                            },
                        }
                    },
                },
                {
                    "id": "cell-fail",
                    "fixture": {"validation": {"row_counts": row_counts}},
                    "binaries": {
                        "baseline": {
                            "summary": empty_summary,
                            "second_boot_idempotency": {
                                "ok": False,
                                "failures": ["second boot emitted 1 duplicate recovery events"],
                            },
                        }
                    },
                },
            ],
            "comparison": [],
        }
        md = run.render_markdown_report(report)
        self.assertIn("| `cell-pass` | `baseline` |", md)
        self.assertIn(" | PASS |\n", md)
        self.assertIn("| `cell-skipped` | `baseline` |", md)
        self.assertIn(" | SKIPPED |\n", md)
        self.assertIn("| `cell-fail` | `baseline` |", md)
        self.assertIn(" | FAIL |\n", md)
        self.assertFalse(md.endswith("\n\n"), "rendered markdown must not have a trailing blank line")


class AbnormalCleanupTests(unittest.TestCase):
    def _pid_alive(self, pid: int) -> bool:
        try:
            os.kill(pid, 0)
            return True
        except ProcessLookupError:
            return False

    def test_timeout_kills_process_group_without_leaking_service(self) -> None:
        with tempfile.TemporaryDirectory(prefix="holon-bench-cleanup-to-") as tmp:
            root = Path(tmp)
            pid_file = root / "child.pid"
            fake_bin = root / "fake-holon"
            # Fake binary that spawns a background child in the same process group and never serves ready.
            fake_bin.write_text(
                textwrap.dedent(
                    f"""\
                    #!/usr/bin/env python3
                    import os, subprocess, sys, time
                    sub = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
                    with open({str(pid_file)!r}, "w") as f:
                        f.write(f"{{os.getpid()}},{{sub.pid}}\\n")
                    time.sleep(120)
                    """
                ),
                encoding="utf-8",
            )
            fake_bin.chmod(0o755)
            run_home = root / "run_home"
            run_home.mkdir()
            fx.prepare_home_skeleton(run_home)

            tracker = fx.ProcessTracker()
            res = run.execute_single_boot(
                binary=fake_bin,
                run_home=run_home,
                timeout_secs=0.8,
                tracker=tracker,
                settle_after_ready=False,
            )
            self.assertEqual(res["status"], "timeout")
            self.assertTrue(pid_file.exists(), "fake daemon should have started before timeout")
            pids = [int(p) for p in pid_file.read_text(encoding="utf-8").strip().split(",")]
            time.sleep(0.2)
            for pid in pids:
                self.assertFalse(
                    self._pid_alive(pid),
                    f"process {pid} survived timeout cleanup!",
                )

    def test_sigterm_to_runner_cleans_up_child_and_temp_dir(self) -> None:
        with tempfile.TemporaryDirectory(prefix="holon-bench-cleanup-sig-") as tmp:
            root = Path(tmp)
            pid_file = root / "daemon.pid"
            temp_marker = root / "temp_path.txt"
            fake_bin = root / "fake-holon"
            fake_bin.write_text(
                textwrap.dedent(
                    f"""\
                    #!/usr/bin/env python3
                    import os, subprocess, sys, time
                    sub = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
                    with open({str(pid_file)!r}, "w") as f:
                        f.write(f"{{os.getpid()}},{{sub.pid}}\\n")
                    with open({str(temp_marker)!r}, "w") as f:
                        f.write(os.environ.get("HOLON_HOME", ""))
                    time.sleep(120)
                    """
                ),
                encoding="utf-8",
            )
            fake_bin.chmod(0o755)

            driver = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    textwrap.dedent(
                        f"""\
                        import pathlib, sys, tempfile, time
                        sys.path.insert(0, {str(SCRIPT_DIR)!r})
                        import fixture as fx
                        tracker = fx.ProcessTracker()
                        tracker.install_signal_handlers()
                        td = pathlib.Path(tempfile.mkdtemp(prefix="holon-sigterm-home-"))
                        tracker.register_temp_dir(td)
                        fx.prepare_home_skeleton(td)
                        fx.spawn_isolated_serve(
                            binary=pathlib.Path({str(fake_bin)!r}),
                            home=td,
                            listen_addr="127.0.0.1:0",
                            provider_url="http://127.0.0.1:1",
                            stdout_path=td / "s.out",
                            stderr_path=td / "s.err",
                            tracker=tracker,
                        )
                        time.sleep(60)
                        """
                    ),
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            deadline = time.monotonic() + 5.0
            while not pid_file.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            self.assertTrue(pid_file.exists(), "child daemon never wrote pid file")
            pids = [int(p) for p in pid_file.read_text(encoding="utf-8").strip().split(",")]
            tracked_home = Path(temp_marker.read_text(encoding="utf-8").strip())
            self.assertTrue(tracked_home.exists())

            driver.send_signal(signal.SIGTERM)
            rc = driver.wait(timeout=10.0)
            self.assertEqual(rc, 128 + signal.SIGTERM)
            time.sleep(0.2)
            for pid in pids:
                self.assertFalse(
                    self._pid_alive(pid),
                    f"process {pid} leaked after SIGTERM abnormal exit!",
                )
            self.assertFalse(
                tracked_home.exists(),
                f"temp dir {tracked_home} leaked after SIGTERM abnormal exit!",
            )


class CanonicalDigestTests(unittest.TestCase):
    def test_canonical_digest_sorts_nested_keys(self) -> None:
        a = {"b": 1, "a": {"z": True, "m": [2, 1]}}
        b = {"a": {"m": [2, 1], "z": True}, "b": 1}
        self.assertEqual(fx.canonical_command_digest(a), fx.canonical_command_digest(b))
        self.assertEqual(len(fx.canonical_command_digest(a)), 64)


class IsolationAndContractHardeningTests(unittest.TestCase):
    def _pid_alive(self, pid: int) -> bool:
        try:
            os.kill(pid, 0)
            return True
        except ProcessLookupError:
            return False

    def test_http_json_ignores_env_proxy_and_enforces_loopback(self) -> None:
        provider = fx.MockOpenAIProvider()
        old_http = os.environ.get("HTTP_PROXY")
        old_lower = os.environ.get("http_proxy")
        try:
            # Point environment proxy to a guaranteed-dead port; loopback requests must bypass it.
            dead_port = fx.free_loopback_port()
            os.environ["HTTP_PROXY"] = f"http://127.0.0.1:{dead_port}"
            os.environ["http_proxy"] = f"http://127.0.0.1:{dead_port}"
            st, body = fx.http_json(provider.base_url, "GET", "/models", bearer=False, timeout=3.0)
            self.assertEqual(st, 200)
            self.assertEqual(body["object"], "list")
            with self.assertRaises(ValueError):
                fx.http_json("http://example.com", "GET", "/health", bearer=False)
        finally:
            if old_http is None:
                os.environ.pop("HTTP_PROXY", None)
            else:
                os.environ["HTTP_PROXY"] = old_http
            if old_lower is None:
                os.environ.pop("http_proxy", None)
            else:
                os.environ["http_proxy"] = old_lower
            provider.close()

    def test_generate_fixture_refuses_existing_output_directory(self) -> None:
        with tempfile.TemporaryDirectory(prefix="holon-bench-existing-") as tmp:
            existing = Path(tmp) / "workspace"
            existing.mkdir()
            sentinel = existing / "keep.txt"
            sentinel.write_text("do not delete", encoding="utf-8")
            tracker = fx.ProcessTracker()
            with self.assertRaises(FileExistsError):
                fx.generate_fixture(
                    binary=Path("/nonexistent/holon"),
                    output_dir=existing,
                    active_agents=1,
                    deleted_identities=0,
                    interrupted_turns=0,
                    extra_history_turns=0,
                    seed=1,
                    tracker=tracker,
                )
            self.assertTrue(sentinel.exists())
            self.assertEqual(sentinel.read_text(encoding="utf-8"), "do not delete")

    def test_terminate_proc_escalates_for_surviving_pgroup_child_after_leader_exits(self) -> None:
        with tempfile.TemporaryDirectory(prefix="holon-bench-pgroup-") as tmp:
            pid_file = Path(tmp) / "child.pid"
            # Leader spawns a child that ignores SIGTERM and immediately exits itself.
            leader_code = textwrap.dedent(
                f"""\
                import os, signal, subprocess, sys
                child_code = "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(120)"
                child = subprocess.Popen([sys.executable, "-c", child_code])
                with open({str(pid_file)!r}, "w") as f:
                    f.write(str(child.pid))
                """
            )
            tracker = fx.ProcessTracker()
            proc = subprocess.Popen(
                [sys.executable, "-c", leader_code],
                start_new_session=True,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            tracker.register_proc(proc)
            deadline = time.monotonic() + 5.0
            while not pid_file.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertTrue(pid_file.exists())
            child_pid = int(pid_file.read_text(encoding="utf-8").strip())
            proc.wait(timeout=5.0)
            self.assertTrue(self._pid_alive(child_pid), "child should survive leader exit before cleanup")

            tracker.terminate_proc(proc, grace_secs=0.3, force_kill=False)
            tracker.unregister_proc(proc)
            time.sleep(0.1)
            self.assertFalse(
                self._pid_alive(child_pid),
                "child ignoring SIGTERM must be killed by PGID escalation even after leader exited",
            )

    def test_wait_until_healthy_ready_uses_prespawn_start_ns(self) -> None:
        import http.server

        class _ReadyHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, _fmt: str, *_args: object) -> None:
                return

            def do_GET(self) -> None:
                body = json.dumps({"ok": True, "healthy": True, "startup": {"phase": "ready"}}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        server = fx._ThreadingHTTPServer(("127.0.0.1", 0), _ReadyHandler)
        import threading

        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(5)"])
        try:
            prespawn_ns = time.monotonic_ns() - 500_000_000  # 500ms earlier
            res = fx.wait_until_healthy_ready(
                proc, f"http://127.0.0.1:{server.server_address[1]}", timeout_secs=5.0, start_ns=prespawn_ns
            )
            self.assertGreaterEqual(res["first_probeable_ms"], 450.0)
            self.assertGreaterEqual(res["healthy_ready_ms"], 450.0)
        finally:
            proc.kill()
            proc.wait()
            server.shutdown()
            server.server_close()

    def test_populate_history_updates_done_checkpoint_payload_and_message_sequence(self) -> None:
        import sqlite3

        conn = sqlite3.connect(":memory:")
        try:
            conn.executescript(
                """
                CREATE TABLE agent_identities (agent_id TEXT PRIMARY KEY, status TEXT, payload_json TEXT);
                CREATE TABLE messages (
                    evidence_id TEXT PRIMARY KEY, agent_id TEXT, turn_id TEXT, message_id TEXT,
                    message_seq INTEGER, task_id TEXT, work_item_id TEXT, created_at TEXT,
                    kind TEXT, content_ref TEXT, content_hash TEXT, preview TEXT, payload_json TEXT,
                    identity_incarnation INTEGER, input_evidence_revision INTEGER, input_evidence_birth_seq INTEGER
                );
                CREATE TABLE turn_records (
                    turn_id TEXT PRIMARY KEY, turn_index INTEGER, agent_id TEXT, run_id TEXT,
                    current_work_item_id TEXT, trigger_message_id TEXT, terminal_kind TEXT,
                    created_at TEXT, completed_at TEXT, payload_json TEXT, owner_kind TEXT,
                    owner_id TEXT, replay_source_turn_id TEXT, content_deleted_at TEXT,
                    identity_incarnation INTEGER, input_evidence_revision INTEGER, input_evidence_birth_seq INTEGER
                );
                CREATE TABLE dispatch_memory_checkpoints (
                    agent_id TEXT, identity_incarnation INTEGER, turn_id TEXT, source_message_id TEXT,
                    turn_index INTEGER, state TEXT, seed_digest TEXT, record_digest TEXT, payload_json TEXT
                );
                CREATE TABLE runtime_sequences (
                    domain TEXT, scope_key TEXT, last_value INTEGER, PRIMARY KEY (domain, scope_key)
                );
                """
            )
            conn.execute(
                "INSERT INTO agent_identities VALUES ('main', 'active', '{\"agent_id\":\"main\",\"incarnation\":2}')"
            )
            conn.execute(
                "INSERT INTO messages VALUES ('m1', 'main', 't1', 'm1', 1, NULL, NULL, '2026-12-14T00:00:00Z', "
                "'webhook_event', NULL, 'sha256:0', '{}', '{\"id\":\"m1\",\"kind\":\"webhook_event\"}', 2, 1, 1)"
            )
            conn.execute(
                "INSERT INTO turn_records VALUES ('t1', 1, 'main', 'r1', NULL, 'm1', 'completed', "
                "'2026-12-14T00:00:00Z', '2026-12-14T00:00:01Z', "
                "'{\"turn_id\":\"t1\",\"agent_id\":\"main\",\"turn_index\":1,\"terminal\":{\"kind\":\"completed\"}}', "
                "'agent_lifecycle', 'main', NULL, NULL, 2, 1, 2)"
            )
            tpl_seed = fx.canonical_command_digest(["seed", "main", 2, "t1", "m1", 1])
            tpl_done = {
                "state": "done",
                "completed": {
                    "key": {"agent_id": "main", "identity_incarnation": 2, "actual_dispatch_turn_id": "t1"},
                    "invocation": {"message_id": "m1", "turn_index": 1},
                    "seed_digest": tpl_seed,
                    "receipt_digest": fx.canonical_command_digest(["rcpt", "t1"]),
                    "committed_at": "2026-12-14T00:00:01Z",
                },
            }
            conn.execute(
                "INSERT INTO dispatch_memory_checkpoints VALUES (?, ?, ?, ?, ?, 'done', ?, ?, ?)",
                ("main", 2, "t1", "m1", 1, tpl_seed, fx.canonical_command_digest(tpl_done), json.dumps(tpl_done)),
            )
            conn.execute("INSERT INTO runtime_sequences VALUES ('message', 'agent:main', 1)")

            fx._populate_completed_history_sql(conn, ["main"], extra_history_turns=3, seed=5317)

            # Verify every synthetic Done checkpoint row matches columns and canonical record_digest.
            rows = conn.execute(
                "SELECT agent_id, identity_incarnation, turn_id, source_message_id, turn_index, "
                "       seed_digest, record_digest, payload_json "
                "FROM dispatch_memory_checkpoints WHERE turn_id != 't1'"
            ).fetchall()
            self.assertEqual(len(rows), 3)
            for agent_id, inc, turn_id, msg_id, turn_idx, seed_d, rec_d, payload_s in rows:
                payload = json.loads(payload_s)
                comp = payload["completed"]
                self.assertEqual(comp["key"], {"agent_id": agent_id, "identity_incarnation": inc, "actual_dispatch_turn_id": turn_id})
                self.assertEqual(comp["invocation"], {"message_id": msg_id, "turn_index": turn_idx})
                self.assertEqual(comp["seed_digest"], seed_d)
                self.assertEqual(fx.canonical_command_digest(payload), rec_d)

            # Verify runtime_sequences advanced under the real 'message' domain.
            seq_val = conn.execute(
                "SELECT last_value FROM runtime_sequences WHERE domain = 'message' AND scope_key = 'agent:main'"
            ).fetchone()[0]
            self.assertEqual(seq_val, 4)
        finally:
            conn.close()

    def test_post_ready_settle_raises_timeout_and_verify_uses_fixture_checkpoint_floor(self) -> None:
        provider = fx.MockOpenAIProvider()
        try:
            with self.assertRaises(TimeoutError):
                run._wait_post_ready_settle_http(
                    provider.base_url,
                    active_agents=1,
                    expected_replays=1,
                    provider=provider,
                    timeout_secs=0.25,
                )
        finally:
            provider.close()

        cell = {"active_agents": 25, "deleted_identities": 0, "interrupted_turns": 0, "extra_history_turns": 0}
        parsed = {
            "reconciliation_summary": {
                "interrupted_turns": 0,
                "invariant_violations": 0,
                "stale_waits_cancelled": 0,
                "queue_entries_changed": 0,
            },
            "agent_recovery_summary": {
                "outcome": "ok",
                "candidates": 25,
                "completed": 25,
                "failed": 0,
                "quarantined": 0,
            },
        }
        fixture_counts = {
            "dispatch_memory_checkpoints_done": 100,
            "turn_records_total": 100,
            "messages_total": 100,
        }
        damaged_db = {
            "agent_identities_active": 25,
            "agent_identities_deleted": 0,
            "agent_identity_reservations_retired": 0,
            "agent_deletion_jobs_completed": 0,
            "dispatch_memory_checkpoints_unfinished": 0,
            "dispatch_memory_checkpoints_done": 50,  # lost 50 historical checkpoints!
            "timers_active": 25,
            "work_items_open": 25,
            "wait_conditions_active": 25,
            "queue_entries_dequeued": 0,
            "queue_entries_queued": 0,
            "queue_entries_interrupted": 0,
            "turn_records_open": 0,
            "turn_records_total": 100,
            "messages_total": 100,
            "events_recovery": 0,
        }
        ok, failures, _ = run.verify_round_state(parsed, damaged_db, cell, fixture_row_counts=fixture_counts)
        self.assertFalse(ok)
        self.assertTrue(any("done checkpoints=50 < 100" in msg for msg in failures), failures)


if __name__ == "__main__":
    unittest.main()
