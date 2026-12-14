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


if __name__ == "__main__":
    unittest.main()
