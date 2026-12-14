#!/usr/bin/env python3
"""Isolated release startup readiness benchmark and two-binary comparison runner (#5317).

One command runs the exact same unconsumed fixtures against a baseline binary and an
optional candidate binary, collecting:
- spawn -> first probeable /health latency (ms),
- spawn -> HTTP 200 with healthy=true and startup.phase=ready latency (ms)
  (HTTP 200 while reconciling is never counted as ready),
- per-phase startup breakdown (storage_prepare, host_init, durable_reconcile and
  subphases, agent activation, plus forward-compatible capture of any newly added
  holon::startup phases/counters such as #5316),
- peak RSS (VmHWM in KiB / MiB),
- post-boot queue/task/wait/checkpoint/recovery count verification,
- separate second-boot idempotency verification,
- raw per-round JSON, medians (first-run vs repeated-run distinguished), and separate
  anomaly buckets (missing_rounds, timeouts, errors, isolated).

Strict isolation: temporary HOLON_HOME only, loopback only, local mock provider only,
never drops host-wide caches, kills process groups on timeout or abnormal exit.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any, Dict, List, Optional, Sequence, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import fixture as fx  # noqa: E402

SCHEMA_VERSION = "holon.startup-readiness.v1"

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
KV_RE = re.compile(r'([A-Za-z_][A-Za-z0-9_.]*)=("(?:[^"\\]|\\.)*"|\S+)')

# Canonical #5317 comparison matrix.
MATRIX_CELLS: List[Dict[str, Any]] = [
    {
        "id": "active25-del0-int0-hist0",
        "description": "25 active obligated agents, 0 deleted identities, 0 interrupted turns, 0 extra history",
        "active_agents": 25,
        "deleted_identities": 0,
        "interrupted_turns": 0,
        "extra_history_turns": 0,
    },
    {
        "id": "active25-del1000-int0-hist0",
        "description": "25 active obligated agents, 1,000 deleted identities, 0 interrupted turns, 0 extra history",
        "active_agents": 25,
        "deleted_identities": 1000,
        "interrupted_turns": 0,
        "extra_history_turns": 0,
    },
    {
        "id": "active25-del10000-int0-hist0",
        "description": "25 active obligated agents, 10,000 deleted identities, 0 interrupted turns, 0 extra history",
        "active_agents": 25,
        "deleted_identities": 10000,
        "interrupted_turns": 0,
        "extra_history_turns": 0,
    },
    {
        "id": "active25-del1000-int7-hist0",
        "description": "25 active obligated agents, 1,000 deleted identities, 7 interrupted turns pending checkpoint settlement",
        "active_agents": 25,
        "deleted_identities": 1000,
        "interrupted_turns": 7,
        "extra_history_turns": 0,
    },
    {
        "id": "active25-del1000-int0-hist2500",
        "description": "25 active obligated agents, 1,000 deleted identities, 0 interrupted turns, 2,500 completed historical turns & done checkpoints",
        "active_agents": 25,
        "deleted_identities": 1000,
        "interrupted_turns": 0,
        "extra_history_turns": 2500,
    },
]

# Fast small-sample profile for quick local verification / smoke checks.
SMALL_CELLS: List[Dict[str, Any]] = [
    {
        "id": "active4-del0-int0-hist0",
        "description": "small control: 4 active, 0 deleted, 0 interrupted, 0 extra history",
        "active_agents": 4,
        "deleted_identities": 0,
        "interrupted_turns": 0,
        "extra_history_turns": 0,
    },
    {
        "id": "active4-del50-int0-hist0",
        "description": "small deleted-identity growth: 4 active, 50 deleted, 0 interrupted, 0 extra history",
        "active_agents": 4,
        "deleted_identities": 50,
        "interrupted_turns": 0,
        "extra_history_turns": 0,
    },
    {
        "id": "active4-del50-int2-hist0",
        "description": "small interrupted-turn growth: 4 active, 50 deleted, 2 interrupted, 0 extra history",
        "active_agents": 4,
        "deleted_identities": 50,
        "interrupted_turns": 2,
        "extra_history_turns": 0,
    },
    {
        "id": "active4-del50-int0-hist100",
        "description": "small completed-history growth: 4 active, 50 deleted, 0 interrupted, 100 extra completed turns & done checkpoints",
        "active_agents": 4,
        "deleted_identities": 50,
        "interrupted_turns": 0,
        "extra_history_turns": 100,
    },
]

PER_AGENT_PHASES = {
    "activation",
    "bootstrap_wait",
    "candidate_inspection",
    "storage_constructor",
    "runtime.bootstrap",
    "runtime.bootstrap.tasks",
    "runtime.bootstrap.timers",
}

DURABLE_RECONCILE_SUBPHASES = (
    "control_obligations",
    "startup_scope_selection",
    "startup_recovery_tx",
    "startup_checkpoint_settlement",
    "stale_wait_scan",
    "stale_wait_commit",
    "task_stop_sweep",
)


def _parse_kv(line: str) -> Dict[str, Any]:
    clean = ANSI_RE.sub("", line)
    parsed: Dict[str, Any] = {}
    for key, raw_val in KV_RE.findall(clean):
        if raw_val.startswith('"') and raw_val.endswith('"'):
            try:
                val: Any = json.loads(raw_val)
            except json.JSONDecodeError:
                val = raw_val[1:-1]
        elif raw_val == "true":
            val = True
        elif raw_val == "false":
            val = False
        else:
            try:
                val = int(raw_val)
            except ValueError:
                val = raw_val
        parsed[key] = val
    return parsed


def parse_startup_logs(log_text: str) -> Dict[str, Any]:
    """Parse holon::startup and startup_recovery structured logs.

    Compatible with current logs and forward-compatible with newly added #5316
    subphases and counters: every finished phase and every counters record is
    preserved generically in `phases_ms` and `phase_counters`.
    """
    startup_id: Optional[str] = None
    phases_ms: Dict[str, Any] = {}
    phase_outcomes: Dict[str, str] = {}
    phase_counters: Dict[str, Dict[str, Any]] = {}
    per_agent_samples: Dict[str, List[int]] = {}
    reconciliation_summary: Optional[Dict[str, Any]] = None
    candidates_discovered: Optional[Dict[str, Any]] = None
    agent_recovery_summary: Optional[Dict[str, Any]] = None
    extra_startup_events: List[Dict[str, Any]] = []

    for raw_line in log_text.splitlines():
        line = ANSI_RE.sub("", raw_line)
        if not line.strip():
            continue
        kv = _parse_kv(line)
        if not kv:
            continue
        if startup_id is None and isinstance(kv.get("startup_id"), str):
            startup_id = kv["startup_id"]

        if "startup phase counters" in line and kv.get("state") == "counters":
            phase = str(kv.get("phase", ""))
            if phase:
                counters = {
                    k: v
                    for k, v in kv.items()
                    if k not in {"startup_id", "agent_id", "generation", "phase", "state"}
                }
                phase_counters[phase] = counters
            continue

        if "holon::startup" in line and "startup phase" in line and kv.get("state") == "finished":
            phase = str(kv.get("phase", ""))
            elapsed = kv.get("elapsed_ms")
            outcome = str(kv.get("outcome", ""))
            if not phase or not isinstance(elapsed, int):
                continue
            if phase in PER_AGENT_PHASES or kv.get("agent_id") is not None:
                per_agent_samples.setdefault(phase, []).append(elapsed)
            else:
                # If a phase fires more than once (e.g. future sub-steps), preserve latest
                # scalar and also accumulate list if repeated.
                if phase not in phases_ms:
                    phases_ms[phase] = elapsed
                else:
                    prev = phases_ms[phase]
                    if isinstance(prev, list):
                        prev.append(elapsed)
                    else:
                        phases_ms[phase] = [prev, elapsed]
                phase_outcomes[phase] = outcome
            continue

        if "startup durable reconciliation completed" in line:
            reconciliation_summary = {
                k: v for k, v in kv.items() if k not in {"startup_id"}
            }
            continue

        if "startup recovery candidates discovered" in line:
            candidates_discovered = {
                k: v for k, v in kv.items() if k not in {"startup_id"}
            }
            continue

        if "startup agent recovery summary" in line:
            agent_recovery_summary = {
                k: v for k, v in kv.items() if k not in {"startup_id"}
            }
            continue

        # Capture any future #5316 holon::startup info events without exposing sensitive fields.
        if "holon::startup" in line and kv.get("state") not in {"started", "finished", "counters"}:
            sanitized = {
                k: v
                for k, v in kv.items()
                if k not in {"startup_id", "agent_id"} and isinstance(v, (int, float, bool, str))
            }
            if sanitized:
                extra_startup_events.append(sanitized)

    def _scalar_ms(name: str) -> Optional[int]:
        val = phases_ms.get(name)
        if isinstance(val, int):
            return val
        if isinstance(val, list) and val:
            return int(sum(val))
        return None

    agent_activation_summary: Dict[str, Any] = {}
    for phase_name, samples in sorted(per_agent_samples.items()):
        agent_activation_summary[phase_name] = {
            "count": len(samples),
            "sum_ms": sum(samples),
            "median_ms": round(float(statistics.median(samples)), 3),
            "max_ms": max(samples),
        }

    durable_subphases = {
        sub: _scalar_ms(sub)
        for sub in DURABLE_RECONCILE_SUBPHASES
        if _scalar_ms(sub) is not None
    }
    # Include any newly added subphases under storage_prepare / host_init / checkpoint (#5316).
    known_top = {
        "serve_startup",
        "storage_prepare",
        "host_init",
        "durable_reconcile",
        "agent_list_publication",
        "candidate_discovery",
        "agent_recovery",
        "bootstrap_sweep",
        "default_activation",
        "bind",
        "bind_loopback",
        "bind_unix",
        "router",
        "serving_ready",
    } | set(DURABLE_RECONCILE_SUBPHASES)
    additional_phases = {
        name: phases_ms[name] for name in sorted(phases_ms) if name not in known_top
    }

    return {
        "startup_id_present": startup_id is not None,
        "top_level_ms": {
            "serve_startup": _scalar_ms("serve_startup"),
            "storage_prepare": _scalar_ms("storage_prepare"),
            "host_init": _scalar_ms("host_init"),
            "bind": _scalar_ms("bind"),
            "bind_unix": _scalar_ms("bind_unix"),
            "router": _scalar_ms("router"),
            "agent_recovery": _scalar_ms("agent_recovery"),
            "durable_reconcile": _scalar_ms("durable_reconcile"),
            "agent_list_publication": _scalar_ms("agent_list_publication"),
            "candidate_discovery": _scalar_ms("candidate_discovery"),
            "bootstrap_sweep": _scalar_ms("bootstrap_sweep"),
            "default_activation": _scalar_ms("default_activation"),
            "serving_ready": _scalar_ms("serving_ready"),
        },
        "durable_reconcile_subphases_ms": durable_subphases,
        "additional_phases_ms": additional_phases,
        "phase_outcomes": phase_outcomes,
        "phase_counters": phase_counters,
        "agent_activation": agent_activation_summary,
        "reconciliation_summary": reconciliation_summary,
        "candidates_discovered": candidates_discovered,
        "agent_recovery_summary": agent_recovery_summary,
        "extra_startup_events": extra_startup_events,
    }


def read_peak_rss_kib(pid: int) -> Optional[int]:
    """Read Linux /proc/<pid>/status VmHWM (peak RSS in KiB), falling back to VmRSS."""
    status_path = Path(f"/proc/{pid}/status")
    try:
        text = status_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    hwm: Optional[int] = None
    rss: Optional[int] = None
    for line in text.splitlines():
        if line.startswith("VmHWM:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                hwm = int(parts[1])
        elif line.startswith("VmRSS:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                rss = int(parts[1])
    return hwm if hwm is not None else rss


def file_sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def probe_binary_metadata(binary: Path) -> Dict[str, Any]:
    version_out = None
    try:
        res = subprocess.run(
            [str(binary), "--version"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if res.returncode == 0:
            version_out = res.stdout.strip()
    except OSError:
        pass
    # Detect whether binary likely lives under target/debug vs target/release without exposing personal dirs.
    parts = [p.lower() for p in binary.parts]
    profile_hint = "release" if "release" in parts else ("debug" if "debug" in parts else "unknown")
    return {
        "name": binary.name,
        "sha256": file_sha256(binary),
        "size_bytes": binary.stat().st_size,
        "version": version_out,
        "profile_hint": profile_hint,
    }


def collect_environment_metadata(repo_root: Path, temp_root: Path) -> Dict[str, Any]:
    git_sha = None
    git_dirty = None
    try:
        sha = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=str(repo_root),
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        if sha.returncode == 0:
            git_sha = sha.stdout.strip()
        st = subprocess.run(
            ["git", "status", "--porcelain"],
            cwd=str(repo_root),
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        if st.returncode == 0:
            git_dirty = bool(st.stdout.strip())
    except OSError:
        pass

    rustc_ver = None
    try:
        r = subprocess.run(["rustc", "--version"], capture_output=True, text=True, timeout=5, check=False)
        if r.returncode == 0:
            rustc_ver = r.stdout.strip()
    except OSError:
        pass

    disk_fs = "unknown"
    try:
        df = subprocess.run(
            ["df", "-T", str(temp_root)],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        lines = [ln.strip() for ln in df.stdout.splitlines() if ln.strip()]
        if len(lines) >= 2:
            cols = lines[1].split()
            if len(cols) >= 2:
                disk_fs = cols[1]
    except OSError:
        pass

    return {
        "recorded_at_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "git_sha": git_sha,
        "git_dirty": git_dirty,
        "rustc_version": rustc_ver,
        "python_version": platform.python_version(),
        "python_sqlite_version": sqlite3.sqlite_version,
        "os": platform.system(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count(),
        "disk_filesystem_type": disk_fs,
        "cache_policy": {
            "os_page_cache": "unknown (not dropped; host-wide cache clearing is forbidden)",
            "first_vs_repeated_separated": True,
            "fixture_restoration": "fresh independent copy from unconsumed template per measured round",
        },
        "isolation": {
            "temp_holon_home_only": True,
            "loopback_only": True,
            "local_mock_provider_only": True,
            "desktop_integration_disabled": True,
            "real_workspace_or_channels_touched": False,
        },
    }


def _wait_post_ready_settle_http(
    base_url: str,
    active_agents: int,
    expected_replays: int = 0,
    provider: Optional[fx.MockOpenAIProvider] = None,
    timeout_secs: float = 30.0,
) -> None:
    """After healthy+ready, wait via HTTP (never opening SQLite live) for post-ready replays to finish."""
    agent_ids = [fx.DEFAULT_AGENT] + [f"active-{idx:02d}" for idx in range(1, active_agents)]
    # Brief grace window so startup_dispatch.release() can begin replaying interrupted prompts.
    time.sleep(0.2)
    deadline = time.monotonic() + timeout_secs
    stable_idle_polls = 0
    while time.monotonic() < deadline:
        if provider is not None and expected_replays > 0 and provider.responses_completed < expected_replays:
            stable_idle_polls = 0
            time.sleep(0.1)
            continue
        all_idle = True
        for agent_id in agent_ids:
            try:
                # Idle judgment only needs status/pending/current_run_id,
                # which the default compact read carries (#5336).
                st, body = fx.http_json(
                    base_url,
                    "GET",
                    f"/api/agents/{agent_id}/status",
                    bearer=True,
                    timeout=5.0,
                )
                if st != 200 or not isinstance(body, dict):
                    all_idle = False
                    break
                agent_state = body.get("agent") if isinstance(body.get("agent"), dict) else body
                status = agent_state.get("status")
                pending = int(agent_state.get("pending") or 0)
                if (
                    status == "awake_running"
                    or pending > 0
                    or agent_state.get("current_run_id") is not None
                ):
                    all_idle = False
                    break
            except Exception:  # noqa: BLE001
                all_idle = False
                break
        if all_idle:
            stable_idle_polls += 1
            if stable_idle_polls >= 2:
                return
        else:
            stable_idle_polls = 0
        time.sleep(0.1)
    completed_replays = provider.responses_completed if provider is not None else None
    raise TimeoutError(
        f"post-ready settlement did not finish within {timeout_secs}s "
        f"(completed_replays={completed_replays}, expected_replays={expected_replays})"
    )


def verify_round_state(
    parsed_logs: Dict[str, Any],
    db_counts: Dict[str, int],
    cell: Dict[str, Any],
    fixture_row_counts: Optional[Dict[str, int]] = None,
) -> Tuple[bool, List[str], bool]:
    """Verify recovery counts and persisted state; returns (ok, failures, has_isolated_agents)."""
    failures: List[str] = []
    expected_active = int(cell["active_agents"])
    expected_deleted = int(cell["deleted_identities"])
    expected_interrupted = int(cell["interrupted_turns"])
    if isinstance(fixture_row_counts, dict) and "dispatch_memory_checkpoints_done" in fixture_row_counts:
        fixture_done = int(fixture_row_counts["dispatch_memory_checkpoints_done"])
        expected_done_min = fixture_done + expected_interrupted
    else:
        expected_done_min = expected_active + int(cell["extra_history_turns"]) + expected_interrupted

    reconcile = parsed_logs.get("reconciliation_summary")
    if not isinstance(reconcile, dict):
        failures.append("missing 'startup durable reconciliation completed' log entry")
    else:
        if reconcile.get("interrupted_turns") != expected_interrupted:
            failures.append(
                f"interrupted_turns={reconcile.get('interrupted_turns')} != expected {expected_interrupted}"
            )
        if reconcile.get("invariant_violations") != 0:
            failures.append(f"invariant_violations={reconcile.get('invariant_violations')} != 0")
        if reconcile.get("stale_waits_cancelled") != 0:
            failures.append(f"stale_waits_cancelled={reconcile.get('stale_waits_cancelled')} != 0")
        if expected_interrupted > 0 and int(reconcile.get("queue_entries_changed", 0)) < expected_interrupted:
            failures.append(
                f"queue_entries_changed={reconcile.get('queue_entries_changed')} < {expected_interrupted}"
            )
        if expected_interrupted == 0 and reconcile.get("queue_entries_changed") != 0:
            failures.append(
                f"queue_entries_changed={reconcile.get('queue_entries_changed')} != 0"
            )

    recovery_summary = parsed_logs.get("agent_recovery_summary")
    has_isolated = False
    if not isinstance(recovery_summary, dict):
        failures.append("missing 'startup agent recovery summary' log entry")
    else:
        if recovery_summary.get("outcome") != "ok":
            failures.append(f"agent recovery outcome={recovery_summary.get('outcome')!r} != 'ok'")
        if recovery_summary.get("candidates") != expected_active:
            failures.append(
                f"recovery candidates={recovery_summary.get('candidates')} != expected {expected_active}"
            )
        if recovery_summary.get("completed") != expected_active:
            failures.append(
                f"recovery completed={recovery_summary.get('completed')} != expected {expected_active}"
            )
        if int(recovery_summary.get("failed", 0)) != 0:
            failures.append(f"recovery failed={recovery_summary.get('failed')} != 0")
        if int(recovery_summary.get("quarantined", 0)) > 0:
            has_isolated = True
            failures.append(f"recovery quarantined={recovery_summary.get('quarantined')} > 0")

    # Persisted SQLite counts after recovery & clean shutdown.
    if db_counts["agent_identities_active"] != expected_active:
        failures.append(f"db active identities={db_counts['agent_identities_active']} != {expected_active}")
    if db_counts["agent_identities_deleted"] != expected_deleted:
        failures.append(f"db deleted identities={db_counts['agent_identities_deleted']} != {expected_deleted}")
    if db_counts["agent_identity_reservations_retired"] != expected_deleted:
        failures.append(
            f"db retired reservations={db_counts['agent_identity_reservations_retired']} != {expected_deleted}"
        )
    if db_counts["agent_deletion_jobs_completed"] != expected_deleted:
        failures.append(
            f"db completed deletion jobs={db_counts['agent_deletion_jobs_completed']} != {expected_deleted}"
        )
    if db_counts["dispatch_memory_checkpoints_unfinished"] != 0:
        failures.append(
            f"db unfinished checkpoints={db_counts['dispatch_memory_checkpoints_unfinished']} != 0"
        )
    if db_counts["dispatch_memory_checkpoints_done"] < expected_done_min:
        failures.append(
            f"db done checkpoints={db_counts['dispatch_memory_checkpoints_done']} < {expected_done_min}"
        )
    if db_counts["timers_active"] != expected_active:
        failures.append(f"db active timers={db_counts['timers_active']} != {expected_active}")
    if db_counts["work_items_open"] != expected_active:
        failures.append(f"db open work items={db_counts['work_items_open']} != {expected_active}")
    if db_counts["wait_conditions_active"] != expected_active:
        failures.append(f"db active waits={db_counts['wait_conditions_active']} != {expected_active}")
    if db_counts["queue_entries_dequeued"] != 0:
        failures.append(f"db dequeued queue entries={db_counts['queue_entries_dequeued']} != 0")
    if db_counts["queue_entries_queued"] != 0:
        failures.append(f"db queued queue entries={db_counts['queue_entries_queued']} != 0")
    if db_counts["queue_entries_interrupted"] != 0:
        failures.append(f"db interrupted queue entries={db_counts['queue_entries_interrupted']} != 0")
    if db_counts["turn_records_open"] != 0:
        failures.append(f"db open turns={db_counts['turn_records_open']} != 0")
    if expected_interrupted > 0 and db_counts["events_recovery"] < expected_interrupted:
        failures.append(
            f"db recovery audit events={db_counts['events_recovery']} < {expected_interrupted}"
        )
    if isinstance(fixture_row_counts, dict):
        if db_counts["turn_records_total"] < int(fixture_row_counts["turn_records_total"]):
            failures.append(
                f"db turn_records_total={db_counts['turn_records_total']} < fixture "
                f"{fixture_row_counts['turn_records_total']}"
            )
        if db_counts["messages_total"] < int(fixture_row_counts["messages_total"]):
            failures.append(
                f"db messages_total={db_counts['messages_total']} < fixture "
                f"{fixture_row_counts['messages_total']}"
            )

    return (len(failures) == 0, failures, has_isolated)


def execute_single_boot(
    *,
    binary: Path,
    run_home: Path,
    timeout_secs: float,
    tracker: fx.ProcessTracker,
    settle_after_ready: bool,
    active_agents: int = 1,
    expected_replays: int = 0,
    response_stagger_secs: float = 0.0,
) -> Dict[str, Any]:
    """Boot one isolated holon serve instance, measure probeable/ready/RSS, parse logs, and shut down."""
    provider = fx.MockOpenAIProvider(response_stagger_secs=response_stagger_secs)
    proc: Optional[subprocess.Popen[Any]] = None
    stdout_path = run_home / "serve.stdout"
    stderr_path = run_home / "serve.stderr"
    peak_rss_kib: Optional[int] = None
    try:
        port = fx.free_loopback_port()
        listen_addr = f"127.0.0.1:{port}"
        base_url = f"http://{listen_addr}"
        spawn_ns = time.monotonic_ns()
        proc = fx.spawn_isolated_serve(
            binary=binary,
            home=run_home,
            listen_addr=listen_addr,
            provider_url=provider.base_url,
            stdout_path=stdout_path,
            stderr_path=stderr_path,
            tracker=tracker,
        )
        timing = fx.wait_until_healthy_ready(
            proc, base_url, timeout_secs=timeout_secs, start_ns=spawn_ns
        )
        peak_rss_kib = read_peak_rss_kib(proc.pid)

        db_path = run_home / "state" / "runtime.sqlite"
        if settle_after_ready:
            _wait_post_ready_settle_http(
                base_url,
                active_agents=active_agents,
                expected_replays=expected_replays,
                provider=provider,
                timeout_secs=min(30.0, timeout_secs),
            )
            rss_after = read_peak_rss_kib(proc.pid)
            if rss_after is not None and (peak_rss_kib is None or rss_after > peak_rss_kib):
                peak_rss_kib = rss_after

        tracker.terminate_proc(proc, grace_secs=10.0, force_kill=False)
        tracker.unregister_proc(proc)
        proc = None

        stderr_text = stderr_path.read_text(encoding="utf-8", errors="replace") if stderr_path.exists() else ""
        parsed = parse_startup_logs(stderr_text)
        db_counts = fx.inspect_db_counts(db_path)
        return {
            "status": "ok",
            "first_probeable_ms": timing["first_probeable_ms"],
            "first_probe": timing["first_probe"],
            "healthy_ready_ms": timing["healthy_ready_ms"],
            "reconciling_observations": timing["reconciling_observations"],
            "peak_rss_kib": peak_rss_kib,
            "peak_rss_mib": round(peak_rss_kib / 1024.0, 2) if peak_rss_kib is not None else None,
            "phases": parsed,
            "db_counts": db_counts,
            "provider_hits": provider.hits,
        }
    except TimeoutError as exc:
        if proc is not None:
            peak_rss_kib = read_peak_rss_kib(proc.pid)
            tracker.terminate_proc(proc, force_kill=True)
            tracker.unregister_proc(proc)
            proc = None
        stderr_text = stderr_path.read_text(encoding="utf-8", errors="replace") if stderr_path.exists() else ""
        first_probe = getattr(exc, "first_probe", None)
        return {
            "status": "timeout",
            "error": str(exc),
            "first_probeable_ms": first_probe["elapsed_ms"] if isinstance(first_probe, dict) else None,
            "first_probe": first_probe,
            "reconciling_observations": getattr(exc, "reconciling_observations", 0),
            "peak_rss_kib": peak_rss_kib,
            "peak_rss_mib": round(peak_rss_kib / 1024.0, 2) if peak_rss_kib is not None else None,
            "phases": parse_startup_logs(stderr_text),
        }
    except Exception as exc:  # noqa: BLE001
        if proc is not None:
            peak_rss_kib = read_peak_rss_kib(proc.pid)
            tracker.terminate_proc(proc, force_kill=True)
            tracker.unregister_proc(proc)
            proc = None
        stderr_text = stderr_path.read_text(encoding="utf-8", errors="replace") if stderr_path.exists() else ""
        return {
            "status": "error",
            "error": str(exc),
            "peak_rss_kib": peak_rss_kib,
            "phases": parse_startup_logs(stderr_text),
        }
    finally:
        if proc is not None:
            tracker.terminate_proc(proc, force_kill=True)
            tracker.unregister_proc(proc)
        provider.close()


def run_second_boot_idempotency(
    *,
    binary: Path,
    settled_home: Path,
    cell: Dict[str, Any],
    timeout_secs: float,
    tracker: fx.ProcessTracker,
) -> Dict[str, Any]:
    """Boot the same settled home a second time and prove zero duplicate recovery events or mutations."""
    db_path = settled_home / "state" / "runtime.sqlite"
    before = fx.inspect_db_counts(db_path)
    # Remove volatile logs/run socket from boot 1 before boot 2.
    shutil.rmtree(settled_home / "run", ignore_errors=True)
    for name in ("serve.stdout", "serve.stderr"):
        p = settled_home / name
        if p.exists():
            p.unlink()

    boot2 = execute_single_boot(
        binary=binary,
        run_home=settled_home,
        timeout_secs=timeout_secs,
        tracker=tracker,
        settle_after_ready=False,
    )
    if boot2["status"] != "ok":
        return {
            "ok": False,
            "status": boot2["status"],
            "error": boot2.get("error"),
        }

    after = boot2["db_counts"]
    reconcile = boot2["phases"].get("reconciliation_summary") or {}
    recovery = boot2["phases"].get("agent_recovery_summary") or {}
    failures: List[str] = []

    for field in (
        "interrupted_turns",
        "queue_entries_changed",
        "interrupted_execution_attempts",
        "stale_waits_cancelled",
        "invariant_violations",
    ):
        if reconcile.get(field) != 0:
            failures.append(f"second boot reconcile {field}={reconcile.get(field)} != 0")

    if recovery.get("outcome") != "ok":
        failures.append(f"second boot recovery outcome={recovery.get('outcome')!r} != 'ok'")
    if recovery.get("completed") != int(cell["active_agents"]):
        failures.append(
            f"second boot recovery completed={recovery.get('completed')} != {cell['active_agents']}"
        )
    if int(recovery.get("failed", 0)) != 0 or int(recovery.get("quarantined", 0)) != 0:
        failures.append(
            f"second boot recovery failed={recovery.get('failed')} quarantined={recovery.get('quarantined')}"
        )

    recovery_event_delta = after["events_recovery"] - before["events_recovery"]
    if recovery_event_delta != 0:
        failures.append(f"second boot emitted {recovery_event_delta} duplicate recovery events")

    for stable_key in (
        "agent_identities_active",
        "agent_identities_deleted",
        "agent_identity_reservations_retired",
        "agent_deletion_jobs_completed",
        "dispatch_memory_checkpoints_unfinished",
        "dispatch_memory_checkpoints_done",
        "timers_active",
        "work_items_open",
        "wait_conditions_active",
        "queue_entries_dequeued",
    ):
        if after[stable_key] != before[stable_key]:
            failures.append(
                f"second boot changed {stable_key}: before={before[stable_key]} after={after[stable_key]}"
            )

    return {
        "ok": len(failures) == 0,
        "failures": failures,
        "first_probeable_ms": boot2["first_probeable_ms"],
        "healthy_ready_ms": boot2["healthy_ready_ms"],
        "peak_rss_kib": boot2["peak_rss_kib"],
        "reconciliation_summary": reconcile,
        "agent_recovery_summary": recovery,
        "recovery_event_delta": recovery_event_delta,
        "events_total_delta": after["events_total"] - before["events_total"],
    }


def _median_or_none(values: Sequence[Optional[float]]) -> Optional[float]:
    nums = [float(v) for v in values if isinstance(v, (int, float))]
    if not nums:
        return None
    return round(float(statistics.median(nums)), 3)


def summarize_binary_rounds(
    rounds: Sequence[Dict[str, Any]],
    planned_rounds: int,
) -> Dict[str, Any]:
    """Compute medians over valid rounds and list missing/timeout/error/isolated rounds separately."""
    ok_rounds = [r for r in rounds if r.get("status") == "ok"]
    repeated_ok = [r for r in ok_rounds if not r.get("is_first_run")]
    first_ok = next((r for r in ok_rounds if r.get("is_first_run")), None)

    timeouts = [r for r in rounds if r.get("status") == "timeout"]
    isolated = [r for r in rounds if r.get("status") == "isolated"]
    errors = [r for r in rounds if r.get("status") not in {"ok", "timeout", "isolated"}]
    observed_indices = {int(r["round"]) for r in rounds if "round" in r}
    missing_indices = [idx for idx in range(1, planned_rounds + 1) if idx not in observed_indices]

    def _collect_summary(subset: Sequence[Dict[str, Any]]) -> Dict[str, Any]:
        top_keys = [
            "serve_startup",
            "storage_prepare",
            "host_init",
            "durable_reconcile",
            "agent_list_publication",
            "candidate_discovery",
            "agent_recovery",
            "default_activation",
            "serving_ready",
        ]
        top_medians = {
            k: _median_or_none([r.get("phases", {}).get("top_level_ms", {}).get(k) for r in subset])
            for k in top_keys
        }
        sub_keys = sorted(
            {
                sub
                for r in subset
                for sub in (r.get("phases", {}).get("durable_reconcile_subphases_ms") or {}).keys()
            }
        )
        sub_medians = {
            k: _median_or_none(
                [r.get("phases", {}).get("durable_reconcile_subphases_ms", {}).get(k) for r in subset]
            )
            for k in sub_keys
        }
        add_keys = sorted(
            {
                sub
                for r in subset
                for sub in (r.get("phases", {}).get("additional_phases_ms") or {}).keys()
            }
        )
        additional_medians = {}
        for k in add_keys:
            vals = []
            for r in subset:
                v = r.get("phases", {}).get("additional_phases_ms", {}).get(k)
                if isinstance(v, list):
                    vals.append(sum(v))
                elif isinstance(v, (int, float)):
                    vals.append(v)
            additional_medians[k] = _median_or_none(vals)

        act_keys = sorted(
            {
                k
                for r in subset
                for k in (r.get("phases", {}).get("agent_activation") or {}).keys()
            }
        )
        activation_medians = {
            k: {
                "sum_ms_median": _median_or_none(
                    [r.get("phases", {}).get("agent_activation", {}).get(k, {}).get("sum_ms") for r in subset]
                ),
                "max_ms_median": _median_or_none(
                    [r.get("phases", {}).get("agent_activation", {}).get(k, {}).get("max_ms") for r in subset]
                ),
            }
            for k in act_keys
        }
        dr_counters = [
            (r.get("phases", {}).get("phase_counters") or {}).get("durable_reconcile") or {}
            for r in subset
        ]
        counter_keys = sorted({k for c in dr_counters for k in c.keys()})
        dr_counter_medians = {
            k: _median_or_none([c.get(k) for c in dr_counters]) for k in counter_keys
        }

        return {
            "sample_count": len(subset),
            "first_probeable_ms_median": _median_or_none([r.get("first_probeable_ms") for r in subset]),
            "healthy_ready_ms_median": _median_or_none([r.get("healthy_ready_ms") for r in subset]),
            "peak_rss_kib_median": _median_or_none([r.get("peak_rss_kib") for r in subset]),
            "peak_rss_mib_median": _median_or_none([r.get("peak_rss_mib") for r in subset]),
            "top_level_ms_median": top_medians,
            "durable_reconcile_subphases_ms_median": sub_medians,
            "additional_phases_ms_median": additional_medians,
            "agent_activation_median": activation_medians,
            "durable_reconcile_counters_median": dr_counter_medians,
        }

    return {
        "planned_rounds": planned_rounds,
        "ok_rounds": len(ok_rounds),
        "all_ok_median": _collect_summary(ok_rounds),
        "first_run": {
            "present": first_ok is not None,
            "first_probeable_ms": first_ok.get("first_probeable_ms") if first_ok else None,
            "healthy_ready_ms": first_ok.get("healthy_ready_ms") if first_ok else None,
            "peak_rss_kib": first_ok.get("peak_rss_kib") if first_ok else None,
        },
        "repeated_ok_median": _collect_summary(repeated_ok),
        "anomalies": {
            "missing_rounds": missing_indices,
            "timeouts": [
                {"round": r.get("round"), "error": r.get("error")} for r in timeouts
            ],
            "errors": [
                {
                    "round": r.get("round"),
                    "error": r.get("error"),
                    "verification_failures": r.get("verification_failures"),
                }
                for r in errors
            ],
            "isolated": [
                {
                    "round": r.get("round"),
                    "verification_failures": r.get("verification_failures"),
                    "agent_recovery_summary": r.get("phases", {}).get("agent_recovery_summary"),
                }
                for r in isolated
            ],
        },
    }


def build_comparison(cells_report: Sequence[Dict[str, Any]]) -> List[Dict[str, Any]]:
    rows: List[Dict[str, Any]] = []
    for cell in cells_report:
        bins = cell.get("binaries") or {}
        if "baseline" not in bins or "candidate" not in bins:
            continue
        b_med = bins["baseline"]["summary"]["all_ok_median"]
        c_med = bins["candidate"]["summary"]["all_ok_median"]

        def _delta(b_val: Optional[float], c_val: Optional[float]) -> Dict[str, Any]:
            if b_val is None or c_val is None:
                return {"baseline": b_val, "candidate": c_val, "delta": None, "ratio": None}
            return {
                "baseline": b_val,
                "candidate": c_val,
                "delta": round(c_val - b_val, 3),
                "ratio": round(c_val / b_val, 4) if b_val > 0 else None,
            }

        rows.append(
            {
                "cell_id": cell["id"],
                "first_probeable_ms": _delta(
                    b_med["first_probeable_ms_median"], c_med["first_probeable_ms_median"]
                ),
                "healthy_ready_ms": _delta(
                    b_med["healthy_ready_ms_median"], c_med["healthy_ready_ms_median"]
                ),
                "storage_prepare_ms": _delta(
                    b_med["top_level_ms_median"].get("storage_prepare"),
                    c_med["top_level_ms_median"].get("storage_prepare"),
                ),
                "host_init_ms": _delta(
                    b_med["top_level_ms_median"].get("host_init"),
                    c_med["top_level_ms_median"].get("host_init"),
                ),
                "durable_reconcile_ms": _delta(
                    b_med["top_level_ms_median"].get("durable_reconcile"),
                    c_med["top_level_ms_median"].get("durable_reconcile"),
                ),
                "checkpoint_settlement_ms": _delta(
                    b_med["durable_reconcile_subphases_ms_median"].get(
                        "startup_checkpoint_settlement"
                    ),
                    c_med["durable_reconcile_subphases_ms_median"].get(
                        "startup_checkpoint_settlement"
                    ),
                ),
                "stale_wait_commit_ms": _delta(
                    b_med["durable_reconcile_subphases_ms_median"].get("stale_wait_commit"),
                    c_med["durable_reconcile_subphases_ms_median"].get("stale_wait_commit"),
                ),
                "peak_rss_mib": _delta(b_med["peak_rss_mib_median"], c_med["peak_rss_mib_median"]),
            }
        )
    return rows


def format_second_boot_idempotency(idemp: Optional[Dict[str, Any]]) -> str:
    """Classify second-boot idempotency outcome as PASS, SKIPPED (not executed), or FAIL."""
    if not isinstance(idemp, dict) or not idemp:
        return "SKIPPED"
    if idemp.get("ok") is True:
        return "PASS"
    if idemp.get("skipped_reason"):
        return "SKIPPED"
    return "FAIL"


def render_markdown_report(report: Dict[str, Any]) -> str:
    env = report["environment"]
    lines = [
        "# Holon Startup Readiness Baseline / Comparison Report",
        "",
        f"- Schema: `{report['schema']}`",
        f"- Recorded at (UTC): `{env['recorded_at_utc']}`",
        f"- Git SHA: `{env.get('git_sha')}` (dirty: `{env.get('git_dirty')}`)",
        f"- Rustc: `{env.get('rustc_version')}`",
        f"- Python / SQLite: `{env.get('python_version')}` / `{env.get('python_sqlite_version')}`",
        f"- Host: `{env.get('os')}` `{env.get('machine')}` ({env.get('cpu_count')} CPUs), FS: `{env.get('disk_filesystem_type')}`",
        f"- Seed: `{report['seed']}`, Profile: `{report['profile']}`, Rounds per binary: `{report['rounds']}`",
        f"- Cache policy: `{env['cache_policy']['os_page_cache']}` (first vs repeated runs reported separately)",
        f"- Isolation: isolated temp `HOLON_HOME`, loopback-only, local mock provider, no host-wide cache drop",
        "",
        "## Binaries",
        "",
        "| Label | Profile Hint | Version | SHA-256 (prefix) | Size (bytes) |",
        "|---|---|---|---|---:|",
    ]
    for label, meta in report["binaries"].items():
        lines.append(
            f"| `{label}` | `{meta.get('profile_hint')}` | `{meta.get('version')}` "
            f"| `{str(meta.get('sha256', ''))[:16]}` | {meta.get('size_bytes')} |"
        )
    lines.append("")
    lines.append("## Per-Cell Medians (ms, Parent and Child Phases Listed Separately)")
    lines.append("")
    lines.append(
        "| Cell | Binary | OK/Plan | First Probe (ms) | Healthy+Ready (ms) | storage_prepare | host_init "
        "| durable_reconcile | checkpoint_settle | stale_wait_commit | activation sum/max | Peak RSS (MiB) | 2nd Boot Idemp |"
    )
    lines.append("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|")

    def _fmt(val: Any) -> str:
        return "-" if val is None else str(val)

    for cell in report["cells"]:
        for label, bdata in cell["binaries"].items():
            s = bdata["summary"]
            m = s["all_ok_median"]
            top = m["top_level_ms_median"]
            sub = m["durable_reconcile_subphases_ms_median"]
            act = m["agent_activation_median"].get("activation") or {}
            act_str = (
                f"{_fmt(act.get('sum_ms_median'))}/{_fmt(act.get('max_ms_median'))}"
                if act
                else "-"
            )
            idemp_str = format_second_boot_idempotency(bdata.get("second_boot_idempotency"))
            lines.append(
                f"| `{cell['id']}` | `{label}` | {s['ok_rounds']}/{s['planned_rounds']} "
                f"| {_fmt(m['first_probeable_ms_median'])} | {_fmt(m['healthy_ready_ms_median'])} "
                f"| {_fmt(top.get('storage_prepare'))} | {_fmt(top.get('host_init'))} "
                f"| {_fmt(top.get('durable_reconcile'))} "
                f"| {_fmt(sub.get('startup_checkpoint_settlement'))} "
                f"| {_fmt(sub.get('stale_wait_commit'))} "
                f"| {act_str} | {_fmt(m['peak_rss_mib_median'])} | {idemp_str} |"
            )

    lines.append("")
    lines.append("## First Run vs Repeated Runs (Healthy+Ready ms)")
    lines.append("")
    lines.append("| Cell | Binary | First Run (ms) | Repeated Median (ms) | Anomalies (miss/to/err/iso) |")
    lines.append("|---|---|---:|---:|---|")
    for cell in report["cells"]:
        for label, bdata in cell["binaries"].items():
            s = bdata["summary"]
            an = s["anomalies"]
            an_str = (
                f"{len(an['missing_rounds'])}/{len(an['timeouts'])}/"
                f"{len(an['errors'])}/{len(an['isolated'])}"
            )
            lines.append(
                f"| `{cell['id']}` | `{label}` | {_fmt(s['first_run'].get('healthy_ready_ms'))} "
                f"| {_fmt(s['repeated_ok_median'].get('healthy_ready_ms_median'))} | `{an_str}` |"
            )

    if report.get("comparison"):
        lines.append("")
        lines.append("## Baseline vs Candidate Comparison (Medians)")
        lines.append("")
        lines.append(
            "| Cell | Ready Base (ms) | Ready Cand (ms) | Delta (ms) | Ratio | Durable Reconcile Base->Cand | Peak RSS Base->Cand (MiB) |"
        )
        lines.append("|---|---:|---:|---:|---:|---|---|")
        for row in report["comparison"]:
            hr = row["healthy_ready_ms"]
            dr = row["durable_reconcile_ms"]
            rss = row["peak_rss_mib"]
            lines.append(
                f"| `{row['cell_id']}` | {_fmt(hr['baseline'])} | {_fmt(hr['candidate'])} "
                f"| {_fmt(hr['delta'])} | {_fmt(hr['ratio'])} "
                f"| {_fmt(dr['baseline'])} -> {_fmt(dr['candidate'])} "
                f"| {_fmt(rss['baseline'])} -> {_fmt(rss['candidate'])} |"
            )

    lines.append("")
    lines.append("## Fixture Row Counts")
    lines.append("")
    lines.append(
        "| Cell | Active | Deleted | Retired Res | Del Jobs | Turns | Done Ckpts | Unfin Ckpts | Timers | Waits | DB Size (KiB) |"
    )
    lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for cell in report["cells"]:
        rc = cell["fixture"]["validation"]["row_counts"]
        lines.append(
            f"| `{cell['id']}` | {rc['agent_identities_active']} | {rc['agent_identities_deleted']} "
            f"| {rc['agent_identity_reservations_retired']} | {rc['agent_deletion_jobs_completed']} "
            f"| {rc['turn_records_total']} | {rc['dispatch_memory_checkpoints_done']} "
            f"| {rc['dispatch_memory_checkpoints_unfinished']} | {rc['timers_active']} "
            f"| {rc['wait_conditions_active']} | {round(rc['db_size_bytes'] / 1024.0, 1)} |"
        )
    lines.append("")
    return "\n".join(lines)


def select_cells(profile: str, cell_filter: Optional[str]) -> List[Dict[str, Any]]:
    catalog = MATRIX_CELLS if profile == "matrix" else SMALL_CELLS
    if not cell_filter:
        return [dict(c) for c in catalog]
    wanted = [item.strip() for item in cell_filter.split(",") if item.strip()]
    by_id = {c["id"]: c for c in MATRIX_CELLS + SMALL_CELLS}
    selected = []
    for cid in wanted:
        if cid not in by_id:
            raise ValueError(f"unknown cell id {cid!r}; available: {sorted(by_id)}")
        selected.append(dict(by_id[cid]))
    return selected


def run_benchmark(args: argparse.Namespace) -> Tuple[Dict[str, Any], bool]:
    baseline_bin = args.baseline_bin.resolve()
    if not baseline_bin.is_file():
        raise FileNotFoundError(f"baseline binary not found: {baseline_bin}")
    binaries: Dict[str, Path] = {"baseline": baseline_bin}
    if args.candidate_bin is not None:
        candidate_bin = args.candidate_bin.resolve()
        if not candidate_bin.is_file():
            raise FileNotFoundError(f"candidate binary not found: {candidate_bin}")
        binaries["candidate"] = candidate_bin

    if args.rounds < 3 and not args.allow_fewer_rounds:
        raise ValueError("--rounds must be >= 3 for baseline/comparison reporting (pass --allow-fewer-rounds only for tests)")

    cells = select_cells(args.profile, args.cells)
    output_dir = args.output.resolve()
    output_dir.mkdir(parents=True, exist_ok=True)

    tracker = fx.ProcessTracker()
    tracker.install_signal_handlers()

    repo_root = SCRIPT_DIR.parent.parent
    work_root = Path(tempfile.mkdtemp(prefix="holon-startup-bench-"))
    tracker.register_temp_dir(work_root)

    try:
        env_meta = collect_environment_metadata(repo_root, work_root)
        binary_meta = {label: probe_binary_metadata(path) for label, path in binaries.items()}

        cells_report: List[Dict[str, Any]] = []
        overall_ok = True

        for cell in cells:
            cell_id = cell["id"]
            template_dir = work_root / f"template-{cell_id}"
            print(f"[startup-bench] generating unconsumed fixture for {cell_id}...", file=sys.stderr, flush=True)
            fixture_manifest = fx.generate_fixture(
                binary=baseline_bin,
                output_dir=template_dir,
                active_agents=int(cell["active_agents"]),
                deleted_identities=int(cell["deleted_identities"]),
                interrupted_turns=int(cell["interrupted_turns"]),
                extra_history_turns=int(cell["extra_history_turns"]),
                seed=args.seed,
                tracker=tracker,
                timeout_secs=args.setup_timeout,
            )

            rounds_by_label: Dict[str, List[Dict[str, Any]]] = {label: [] for label in binaries}
            idemp_by_label: Dict[str, Dict[str, Any]] = {}

            # Paired round execution: alternate order across rounds when comparing two binaries.
            labels = list(binaries.keys())
            for round_idx in range(1, args.rounds + 1):
                order = labels if (round_idx % 2 == 1 or len(labels) == 1) else list(reversed(labels))
                for label in order:
                    bin_path = binaries[label]
                    run_home = work_root / f"run-{cell_id}-{label}-r{round_idx}"
                    tracker.register_temp_dir(run_home)
                    try:
                        fx.restore_unconsumed_home(template_dir, run_home)
                        print(
                            f"[startup-bench] cell={cell_id} binary={label} round={round_idx}/{args.rounds}",
                            file=sys.stderr,
                            flush=True,
                        )
                        result = execute_single_boot(
                            binary=bin_path,
                            run_home=run_home,
                            timeout_secs=args.round_timeout,
                            tracker=tracker,
                            settle_after_ready=(int(cell["interrupted_turns"]) > 0),
                            active_agents=int(cell["active_agents"]),
                            expected_replays=int(cell["interrupted_turns"]),
                            response_stagger_secs=(0.15 if int(cell["interrupted_turns"]) > 0 else 0.0),
                        )
                        result["round"] = round_idx
                        result["is_first_run"] = round_idx == 1
                        result["execution_order_index"] = order.index(label) + 1

                        if result["status"] == "ok":
                            ok, failures, has_isolated = verify_round_state(
                                result["phases"],
                                result["db_counts"],
                                cell,
                                fixture_row_counts=fixture_manifest["validation"]["row_counts"],
                            )
                            result["verification_ok"] = ok
                            result["verification_failures"] = failures
                            if not ok:
                                result["status"] = "isolated" if has_isolated else "error"
                                overall_ok = False
                        else:
                            result["verification_ok"] = False
                            result["verification_failures"] = []
                            overall_ok = False

                        rounds_by_label[label].append(result)

                        # Run dedicated second-boot idempotency check once per (cell, binary) on settled round 1.
                        if round_idx == 1:
                            if result["status"] == "ok":
                                print(
                                    f"[startup-bench] cell={cell_id} binary={label} second-boot idempotency check...",
                                    file=sys.stderr,
                                    flush=True,
                                )
                                idemp = run_second_boot_idempotency(
                                    binary=bin_path,
                                    settled_home=run_home,
                                    cell=cell,
                                    timeout_secs=args.round_timeout,
                                    tracker=tracker,
                                )
                            else:
                                idemp = {
                                    "ok": False,
                                    "skipped_reason": f"round 1 status was {result['status']}",
                                }
                            idemp_by_label[label] = idemp
                            if not idemp.get("ok"):
                                overall_ok = False
                    finally:
                        shutil.rmtree(run_home, ignore_errors=True)
                        tracker.unregister_temp_dir(run_home)

            shutil.rmtree(template_dir, ignore_errors=True)

            cell_binaries: Dict[str, Any] = {}
            for label in binaries:
                summary = summarize_binary_rounds(rounds_by_label[label], args.rounds)
                an = summary["anomalies"]
                if (
                    an["missing_rounds"]
                    or an["timeouts"]
                    or an["errors"]
                    or an["isolated"]
                ):
                    overall_ok = False
                cell_binaries[label] = {
                    "rounds": rounds_by_label[label],
                    "summary": summary,
                    "second_boot_idempotency": idemp_by_label.get(label),
                }

            cells_report.append(
                {
                    "id": cell_id,
                    "description": cell["description"],
                    "parameters": {
                        "active_agents": cell["active_agents"],
                        "deleted_identities": cell["deleted_identities"],
                        "interrupted_turns": cell["interrupted_turns"],
                        "extra_history_turns": cell["extra_history_turns"],
                    },
                    "fixture": fixture_manifest,
                    "binaries": cell_binaries,
                }
            )

        report: Dict[str, Any] = {
            "schema": SCHEMA_VERSION,
            "seed": args.seed,
            "profile": args.profile,
            "rounds": args.rounds,
            "build_args": args.build_args,
            "environment": env_meta,
            "binaries": binary_meta,
            "cells": cells_report,
            "comparison": build_comparison(cells_report),
            "overall_ok": overall_ok,
        }
        (output_dir / "report.json").write_text(
            json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        (output_dir / "report.md").write_text(render_markdown_report(report), encoding="utf-8")
        return report, overall_ok
    finally:
        tracker.cleanup_all()


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-bin", type=Path, required=True, help="Baseline holon release binary")
    parser.add_argument("--candidate-bin", type=Path, default=None, help="Optional candidate holon release binary")
    parser.add_argument("--profile", choices=("matrix", "small"), default="matrix")
    parser.add_argument(
        "--cells",
        type=str,
        default=None,
        help="Optional comma-separated subset of cell IDs to run on demand",
    )
    parser.add_argument("--rounds", type=int, default=3, help="Measured rounds per binary per cell (default: 3)")
    parser.add_argument("--seed", type=int, default=5317, help="Deterministic fixture seed")
    parser.add_argument("--round-timeout", type=float, default=180.0, help="Per-round readiness timeout (seconds)")
    parser.add_argument("--setup-timeout", type=float, default=180.0, help="Per-cell fixture setup timeout (seconds)")
    parser.add_argument(
        "--build-args",
        type=str,
        default="cargo build --release --bin holon",
        help="Documented build parameters recorded into report metadata",
    )
    parser.add_argument("--output", type=Path, required=True, help="Output directory for report.json and report.md")
    parser.add_argument(
        "--allow-fewer-rounds",
        action="store_true",
        help="Allow --rounds < 3 (for runner unit tests only)",
    )
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    report, overall_ok = run_benchmark(args)
    print(
        json.dumps(
            {
                "schema": report["schema"],
                "overall_ok": overall_ok,
                "cells": len(report["cells"]),
                "output_json": str((args.output.resolve() / "report.json")),
                "output_md": str((args.output.resolve() / "report.md")),
            },
            indent=2,
        )
    )
    return 0 if overall_ok else 1


if __name__ == "__main__":
    sys.exit(main())
