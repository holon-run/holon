#!/usr/bin/env python3
"""Deterministic, isolated startup fixture generator and contract validator for #5317.

Creates an unconsumed HOLON_HOME template containing:
- fixed active obligated agents (active timer, open work item, active external wait,
  completed message/turn/dispatch_memory_checkpoint),
- 0 / N legally completed deleted historical identities (compliant with deletion
  lifecycle and retired identity reservation contracts),
- 0 / K genuinely interrupted turns pending startup checkpoint settlement
  (captured by holding loopback mock provider /responses requests and SIGKILLing
  the isolated setup daemon once checkpoints are persisted),
- optional unrelated completed historical turns and done dispatch_memory_checkpoints
  to separate historical volume from actual recovery volume.

Strictly isolated: temporary HOLON_HOME only, loopback only, local mock provider only.
"""

from __future__ import annotations

import atexit
from datetime import datetime, timedelta, timezone
import hashlib
import http.server
import json
import os
from pathlib import Path
import random
import shutil
import signal
import socket
import socketserver
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Dict, List, Optional, Sequence, Set, Tuple

BENCH_TOKEN = "startup-bench-isolated-token-not-operator"
DEFAULT_AGENT = "main"
BASE_EPOCH = datetime(2026, 12, 14, 0, 0, 0, tzinfo=timezone.utc)
_NO_PROXY_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))

STARTUP_RECOVERY_EVENT_KINDS = (
    "startup_interrupted_turn_recovered",
    "startup_external_side_effect_indeterminate",
    "startup_interrupted_execution_attempt_recovered",
    "startup_interrupted_attempt_finalized",
    "work_item_source_revision_reconciled",
    "operator_aborted_input_settled",
    "orphaned_queue_claim_recovered",
    "startup_historical_admission_settled",
    "startup_recovery_completed",
)


def canonical_command_digest(value: Any) -> str:
    """Match Rust holon_domain::input_mutation_receipt::canonical_command_digest."""
    encoded = json.dumps(
        value,
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def iso_ts(dt: datetime) -> str:
    return dt.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


class ProcessTracker:
    """Track spawned process groups and temp paths so abnormal exits leave no residue."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._procs: Dict[subprocess.Popen[Any], int] = {}
        self._temp_dirs: List[Path] = []
        self._installed = False

    def install_signal_handlers(self) -> None:
        if self._installed:
            return
        self._installed = True
        atexit.register(self.cleanup_all)

        def _handle(signum: int, _frame: Any) -> None:
            self.cleanup_all()
            # Re-raise default termination semantics with standard 128+signal exit code.
            os._exit(128 + signum)

        for sig in (signal.SIGINT, signal.SIGTERM):
            try:
                signal.signal(sig, _handle)
            except (ValueError, OSError):
                # Not main thread or unsupported signal.
                pass

    def register_proc(self, proc: subprocess.Popen[Any]) -> None:
        try:
            pgid = os.getpgid(proc.pid)
        except ProcessLookupError:
            pgid = proc.pid
        with self._lock:
            self._procs[proc] = pgid

    def unregister_proc(self, proc: subprocess.Popen[Any]) -> None:
        with self._lock:
            self._procs.pop(proc, None)

    def register_temp_dir(self, path: Path) -> None:
        with self._lock:
            self._temp_dirs.append(path)

    def unregister_temp_dir(self, path: Path) -> None:
        with self._lock:
            self._temp_dirs = [p for p in self._temp_dirs if p != path]

    @staticmethod
    def _pgid_alive(pgid: int) -> bool:
        try:
            os.killpg(pgid, 0)
            return True
        except ProcessLookupError:
            return False
        except PermissionError:
            return True

    def terminate_proc(
        self,
        proc: subprocess.Popen[Any],
        grace_secs: float = 5.0,
        force_kill: bool = False,
        pgid: Optional[int] = None,
    ) -> None:
        if pgid is None:
            with self._lock:
                pgid = self._procs.get(proc)
        if pgid is None:
            try:
                pgid = os.getpgid(proc.pid)
            except ProcessLookupError:
                pgid = proc.pid

        sig = signal.SIGKILL if force_kill else signal.SIGTERM
        try:
            os.killpg(pgid, sig)
        except ProcessLookupError:
            pass

        deadline = time.monotonic() + (1.0 if force_kill else grace_secs)
        while time.monotonic() < deadline:
            leader_done = proc.poll() is not None
            if leader_done and not self._pgid_alive(pgid):
                return
            time.sleep(0.05)

        if self._pgid_alive(pgid) or proc.poll() is None:
            try:
                os.killpg(pgid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            kill_deadline = time.monotonic() + 5.0
            while time.monotonic() < kill_deadline and self._pgid_alive(pgid):
                time.sleep(0.05)
        try:
            proc.wait(timeout=5.0)
        except subprocess.TimeoutExpired:
            pass

    def cleanup_all(self) -> None:
        with self._lock:
            procs = list(self._procs.items())
            temp_dirs = list(self._temp_dirs)
            self._procs.clear()
            self._temp_dirs.clear()
        for proc, pgid in procs:
            self.terminate_proc(proc, grace_secs=2.0, force_kill=False, pgid=pgid)
        for path in reversed(temp_dirs):
            shutil.rmtree(path, ignore_errors=True)


class _ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    request_queue_size = 256


class StartupTimeoutError(TimeoutError):
    """Timeout waiting for healthy+ready, preserving any earlier /health probe observations."""

    def __init__(
        self,
        message: str,
        *,
        first_probe: Optional[Dict[str, Any]] = None,
        reconciling_observations: int = 0,
    ) -> None:
        super().__init__(message)
        self.first_probe = first_probe
        self.reconciling_observations = reconciling_observations


class MockOpenAIProvider:
    """Loopback-only OpenAI Responses API mock supporting fast replies, WaitFor tool calls, and holds."""

    def __init__(self, response_stagger_secs: float = 0.0) -> None:
        self._lock = threading.Lock()
        self._reply_lock = threading.Lock()
        self._response_stagger_secs = response_stagger_secs
        self.hits = 0
        self.responses_completed = 0
        self.held_tags: Set[str] = set()
        self.held_seen: Set[str] = set()
        self._release_event = threading.Event()
        self._wait_for_agents: Dict[str, Tuple[str, str]] = {}  # marker -> (agent_id, timer_id)
        self._wait_for_called: Set[str] = set()
        self._server = _ThreadingHTTPServer(("127.0.0.1", 0), self._make_handler())
        self.port = int(self._server.server_address[1])
        self.base_url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    def set_wait_for_markers(self, markers: Dict[str, Tuple[str, str]]) -> None:
        with self._lock:
            self._wait_for_agents = dict(markers)
            self._wait_for_called.clear()

    def set_held_tags(self, tags: Sequence[str]) -> None:
        with self._lock:
            self.held_tags = set(tags)
            self.held_seen.clear()
            self._release_event.clear()

    def held_count(self) -> int:
        with self._lock:
            return len(self.held_seen)

    def release_holds(self) -> None:
        self._release_event.set()

    def close(self) -> None:
        self.release_holds()
        self._server.shutdown()
        self._server.server_close()

    def _make_handler(self) -> Any:
        provider = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, _format: str, *_args: Any) -> None:
                return

            def _send_json(self, status: int, payload: Dict[str, Any]) -> None:
                body = json.dumps(payload).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                try:
                    self.wfile.write(body)
                    self.wfile.flush()
                except BrokenPipeError:
                    pass

            def do_GET(self) -> None:
                if "models" in self.path:
                    with provider._lock:
                        provider.hits += 1
                    self._send_json(
                        200,
                        {
                            "object": "list",
                            "data": [
                                {
                                    "id": "gpt-5.4",
                                    "object": "model",
                                    "created": 0,
                                    "owned_by": "mock",
                                }
                            ],
                        },
                    )
                    return
                self._send_json(404, {"error": "not found"})

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length) if length > 0 else b"{}"
                text_body = raw.decode("utf-8", errors="replace")
                if not self.path.endswith("/responses"):
                    self._send_json(404, {"error": "not found"})
                    return
                with provider._lock:
                    provider.hits += 1
                    matched_hold = next(
                        (tag for tag in provider.held_tags if tag in text_body),
                        None,
                    )
                    if matched_hold is not None:
                        provider.held_seen.add(matched_hold)
                    matched_wait = None
                    for marker, target in provider._wait_for_agents.items():
                        if marker in text_body and marker not in provider._wait_for_called:
                            provider._wait_for_called.add(marker)
                            matched_wait = (marker, target[0], target[1])
                            break

                if matched_hold is not None:
                    # Hold until the setup driver SIGKILLs the daemon (or closes provider).
                    provider._release_event.wait(timeout=120.0)
                    self._send_json(200, _openai_text_payload("held-released"))
                    return

                if matched_wait is not None:
                    marker, agent_id, timer_id = matched_wait
                    call_id = f"call_wait_{hashlib.sha256(marker.encode()).hexdigest()[:12]}"
                    args = json.dumps(
                        {
                            "wake": "timer",
                            "resource": timer_id,
                            "reason": f"startup benchmark timer wait for {agent_id}",
                            "delivery": "silent",
                        }
                    )
                    self._send_json(
                        200,
                        {
                            "id": f"resp_wait_{call_id}",
                            "object": "response",
                            "created_at": 0,
                            "status": "completed",
                            "model": "gpt-5.4",
                            "output": [
                                {
                                    "type": "function_call",
                                    "id": f"fc_{call_id}",
                                    "call_id": call_id,
                                    "name": "WaitFor",
                                    "arguments": args,
                                    "status": "completed",
                                }
                            ],
                            "usage": {
                                "input_tokens": 1,
                                "output_tokens": 1,
                                "total_tokens": 2,
                            },
                        },
                    )
                    return

                if provider._response_stagger_secs > 0:
                    with provider._reply_lock:
                        time.sleep(provider._response_stagger_secs)
                        self._send_json(200, _openai_text_payload("startup-bench-ok"))
                        with provider._lock:
                            provider.responses_completed += 1
                else:
                    self._send_json(200, _openai_text_payload("startup-bench-ok"))
                    with provider._lock:
                        provider.responses_completed += 1

        return Handler


def _openai_text_payload(text: str) -> Dict[str, Any]:
    return {
        "id": "resp_startup_bench",
        "object": "response",
        "created_at": 0,
        "status": "completed",
        "model": "gpt-5.4",
        "output": [
            {
                "type": "message",
                "id": "msg_startup_bench",
                "role": "assistant",
                "status": "completed",
                "content": [{"type": "output_text", "text": text, "annotations": []}],
            }
        ],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2},
    }


def isolated_env(home: Path, provider_url: str, agent_id: str = DEFAULT_AGENT) -> Dict[str, str]:
    """Minimal isolated environment that never touches user HOME, real workspaces, or external providers."""
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "HOLON_HOME": str(home),
        "HOLON_WORKSPACE_DIR": str(home),
        "HOLON_SOCKET_PATH": str(home / "run" / "control.sock"),
        "HOLON_AGENT_ID": agent_id,
        "HOLON_DAEMON_START_TIMEOUT_SECS": "60",
        "HOLON_MODEL": "openai/gpt-5.4",
        "OPENAI_API_KEY": "startup-bench-isolated-key",
        "OPENAI_BASE_URL": provider_url,
        "RUST_LOG": "info",
    }


def prepare_home_skeleton(home: Path) -> None:
    (home / "ui").mkdir(parents=True, exist_ok=True)
    (home / "ui" / "index.html").write_text("startup-bench-ui", encoding="utf-8")
    (home / "control.token").write_text(BENCH_TOKEN, encoding="utf-8")
    (home / "config.json").write_text(
        json.dumps({"model": {"default": "openai/gpt-5.4"}}),
        encoding="utf-8",
    )


def spawn_isolated_serve(
    binary: Path,
    home: Path,
    listen_addr: str,
    provider_url: str,
    stdout_path: Path,
    stderr_path: Path,
    tracker: ProcessTracker,
) -> subprocess.Popen[Any]:
    stdout_f = stdout_path.open("wb")
    stderr_f = stderr_path.open("wb")
    try:
        proc = subprocess.Popen(
            [
                str(binary),
                "serve",
                "--listen",
                listen_addr,
                "--token-file",
                "control.token",
                "--web-dist",
                "ui",
                "--desktop-integration=false",
            ],
            cwd=str(home),
            env=isolated_env(home, provider_url),
            stdin=subprocess.DEVNULL,
            stdout=stdout_f,
            stderr=stderr_f,
            start_new_session=True,
        )
    finally:
        stdout_f.close()
        stderr_f.close()
    tracker.register_proc(proc)
    return proc


def http_json(
    base_url: str,
    method: str,
    path: str,
    payload: Optional[Dict[str, Any]] = None,
    bearer: bool = True,
    timeout: float = 10.0,
) -> Tuple[int, Any]:
    parsed_url = urllib.parse.urlparse(base_url)
    if parsed_url.scheme != "http" or parsed_url.hostname not in {"127.0.0.1", "localhost", "::1"}:
        raise ValueError(f"fixture HTTP requests must target loopback only, got: {base_url!r}")
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    headers = {"Accept": "application/json"}
    if data is not None:
        headers["Content-Type"] = "application/json"
    if bearer:
        headers["Authorization"] = f"Bearer {BENCH_TOKEN}"
    req = urllib.request.Request(f"{base_url}{path}", data=data, headers=headers, method=method)
    try:
        with _NO_PROXY_OPENER.open(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            return resp.status, json.loads(raw) if raw else None
    except urllib.error.HTTPError as err:
        raw = err.read().decode("utf-8", errors="replace")
        try:
            body = json.loads(raw) if raw else None
        except json.JSONDecodeError:
            body = raw
        return err.code, body


def is_healthy_and_ready(status: int, body: Any) -> bool:
    """Strict readiness gate matching tests/daemon_listen_first_startup.rs:
    HTTP 200 with healthy==true AND startup.phase=='ready'.
    A 200 response while reconciling or healthy==false is NOT ready.
    """
    if status != 200 or not isinstance(body, dict):
        return False
    startup = body.get("startup")
    return body.get("healthy") is True and isinstance(startup, dict) and startup.get("phase") == "ready"


def wait_until_healthy_ready(
    proc: subprocess.Popen[Any],
    base_url: str,
    timeout_secs: float,
    poll_interval: float = 0.02,
    start_ns: Optional[int] = None,
) -> Dict[str, Any]:
    origin_ns = time.monotonic_ns() if start_ns is None else start_ns
    deadline = time.monotonic() + timeout_secs
    first_probe: Optional[Dict[str, Any]] = None
    reconciling_observations = 0
    last_error: Optional[str] = None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"holon serve exited early with code {proc.returncode}")
        try:
            status, body = http_json(base_url, "GET", "/health", bearer=False, timeout=2.0)
            elapsed_ms = (time.monotonic_ns() - origin_ns) / 1_000_000.0
            if first_probe is None:
                phase = body.get("startup", {}).get("phase") if isinstance(body, dict) else None
                healthy = body.get("healthy") if isinstance(body, dict) else None
                first_probe = {
                    "elapsed_ms": round(elapsed_ms, 3),
                    "http_status": status,
                    "healthy": healthy,
                    "phase": phase,
                }
            if status == 200 and isinstance(body, dict):
                phase = body.get("startup", {}).get("phase")
                if phase == "reconciling" or body.get("healthy") is False:
                    reconciling_observations += 1
                if is_healthy_and_ready(status, body):
                    return {
                        "first_probeable_ms": first_probe["elapsed_ms"],
                        "first_probe": first_probe,
                        "healthy_ready_ms": round(elapsed_ms, 3),
                        "reconciling_observations": reconciling_observations,
                        "health_body": body,
                    }
        except Exception as exc:  # noqa: BLE001
            last_error = str(exc)
        time.sleep(poll_interval)
    raise StartupTimeoutError(
        f"daemon did not reach healthy+ready within {timeout_secs}s (last_error={last_error})",
        first_probe=first_probe,
        reconciling_observations=reconciling_observations,
    )


def restore_unconsumed_home(template_home: Path, dst_home: Path) -> None:
    """Copy pristine unconsumed HOLON_HOME into an isolated directory, skipping volatile sockets/logs."""
    if dst_home.exists():
        shutil.rmtree(dst_home)

    def _ignore(_src: str, names: List[str]) -> Set[str]:
        return {
            name
            for name in names
            if name in {"run", "serve.stdout", "serve.stderr"}
            or name.endswith(".sock")
            or name.endswith(".pid")
        }

    shutil.copytree(template_home, dst_home, ignore=_ignore)


def inspect_db_counts(db_path: Path) -> Dict[str, int]:
    """Read-only SQLite snapshot of startup-relevant tables and state counts."""
    uri = f"file:{db_path}?mode=ro"
    conn = sqlite3.connect(uri, uri=True, timeout=10.0)
    try:
        def q(sql: str) -> int:
            return int(conn.execute(sql).fetchone()[0])

        return {
            "agent_identities_total": q("SELECT COUNT(*) FROM agent_identities"),
            "agent_identities_active": q("SELECT COUNT(*) FROM agent_identities WHERE status = 'active'"),
            "agent_identities_deleted": q("SELECT COUNT(*) FROM agent_identities WHERE status = 'deleted'"),
            "agent_identities_deleting": q("SELECT COUNT(*) FROM agent_identities WHERE status = 'deleting'"),
            "agent_identity_reservations_active": q(
                "SELECT COUNT(*) FROM agent_identity_reservations WHERE reservation_state = 'active'"
            ),
            "agent_identity_reservations_retired": q(
                "SELECT COUNT(*) FROM agent_identity_reservations WHERE reservation_state = 'retired'"
            ),
            "agent_deletion_jobs_completed": q(
                "SELECT COUNT(*) FROM agent_deletion_jobs WHERE status = 'completed' AND phase = 'finalize'"
            ),
            "agent_deletion_jobs_incomplete": q(
                "SELECT COUNT(*) FROM agent_deletion_jobs WHERE status != 'completed' OR phase != 'finalize'"
            ),
            "messages_total": q("SELECT COUNT(*) FROM messages"),
            "queue_entries_total": q("SELECT COUNT(*) FROM queue_entries"),
            "queue_entries_queued": q("SELECT COUNT(*) FROM queue_entries WHERE status = 'queued'"),
            "queue_entries_dequeued": q("SELECT COUNT(*) FROM queue_entries WHERE status = 'dequeued'"),
            "queue_entries_interrupted": q("SELECT COUNT(*) FROM queue_entries WHERE status = 'interrupted'"),
            "queue_entries_processed": q("SELECT COUNT(*) FROM queue_entries WHERE status = 'processed'"),
            "turn_records_total": q("SELECT COUNT(*) FROM turn_records"),
            "turn_records_open": q(
                "SELECT COUNT(*) FROM turn_records WHERE json_extract(payload_json, '$.terminal') IS NULL"
            ),
            "dispatch_memory_checkpoints_total": q("SELECT COUNT(*) FROM dispatch_memory_checkpoints"),
            "dispatch_memory_checkpoints_done": q(
                "SELECT COUNT(*) FROM dispatch_memory_checkpoints WHERE state = 'done'"
            ),
            "dispatch_memory_checkpoints_unfinished": q(
                "SELECT COUNT(*) FROM dispatch_memory_checkpoints WHERE state != 'done'"
            ),
            "tasks_total": q("SELECT COUNT(*) FROM tasks"),
            "tasks_active": q("SELECT COUNT(*) FROM tasks WHERE status IN ('queued', 'running', 'cancelling')"),
            "timers_active": q("SELECT COUNT(*) FROM timers WHERE status IN ('active', 'scheduled', 'paused')"),
            "work_items_open": q("SELECT COUNT(*) FROM work_items WHERE state IN ('open', 'completing')"),
            "wait_conditions_active": q(
                "SELECT COUNT(*) FROM wait_conditions WHERE status IN ('active', 'triggered')"
            ),
            "execution_attempts_open": q(
                "SELECT COUNT(*) FROM execution_protocol_attempts WHERE lifecycle_state = 'open'"
            ),
            "events_total": q("SELECT COUNT(*) FROM audit_events"),
            "events_recovery": int(
                conn.execute(
                    "SELECT COUNT(*) FROM audit_events WHERE kind IN ("
                    + ",".join("?" for _ in STARTUP_RECOVERY_EVENT_KINDS)
                    + ")",
                    STARTUP_RECOVERY_EVENT_KINDS,
                ).fetchone()[0]
            ),
            "db_size_bytes": db_path.stat().st_size,
        }
    finally:
        conn.close()


def validate_fixture_contract(
    home: Path,
    binary: Path,
    expected_active: int,
    expected_deleted: int,
    expected_interrupted: int,
    expected_done_checkpoints_min: int,
) -> Dict[str, Any]:
    """Verify deletion lifecycle, identity reservation, obligation isolation, and validate-startup."""
    db_path = home / "state" / "runtime.sqlite"
    uri = f"file:{db_path}?mode=ro"
    conn = sqlite3.connect(uri, uri=True, timeout=10.0)
    try:
        def q(sql: str) -> int:
            return int(conn.execute(sql).fetchone()[0])

        checks: Dict[str, Any] = {}
        checks["active_identities_match"] = (
            q("SELECT COUNT(*) FROM agent_identities WHERE status = 'active'") == expected_active
        )
        checks["deleted_identities_match"] = (
            q(
                "SELECT COUNT(*) FROM agent_identities "
                "WHERE status = 'deleted' "
                "  AND json_extract(payload_json, '$.status') = 'deleted' "
                "  AND archived_at IS NOT NULL"
            )
            == expected_deleted
        )
        checks["deleted_retired_reservations_match"] = (
            q(
                "SELECT COUNT(*) FROM agent_identities i "
                "JOIN agent_identity_reservations r ON r.agent_id = i.agent_id "
                "WHERE i.status = 'deleted' "
                "  AND r.reservation_state = 'retired' "
                "  AND r.retired_at IS NOT NULL"
            )
            == expected_deleted
        )
        checks["deleted_completed_jobs_match"] = (
            q(
                "SELECT COUNT(*) FROM agent_identities i "
                "JOIN agent_deletion_jobs j ON j.agent_id = i.agent_id "
                "WHERE i.status = 'deleted' "
                "  AND j.status = 'completed' "
                "  AND j.phase = 'finalize' "
                "  AND j.completed_at IS NOT NULL "
                "  AND json_extract(j.payload_json, '$.residue_verified_at') IS NOT NULL"
            )
            == expected_deleted
        )
        checks["active_reservations_match"] = (
            q(
                "SELECT COUNT(*) FROM agent_identities i "
                "JOIN agent_identity_reservations r ON r.agent_id = i.agent_id "
                "WHERE i.status = 'active' AND r.reservation_state = 'active'"
            )
            == expected_active
        )
        deleted_obligations = (
            q(
                "SELECT COUNT(*) FROM queue_entries q JOIN agent_identities i ON i.agent_id = q.agent_id "
                "WHERE i.status = 'deleted' AND q.status IN ('queued', 'dequeued', 'interrupted', 'interjected')"
            )
            + q(
                "SELECT COUNT(*) FROM tasks t JOIN agent_identities i ON i.agent_id = t.owner_agent_id "
                "WHERE i.status = 'deleted' AND t.status IN ('queued', 'running', 'cancelling')"
            )
            + q(
                "SELECT COUNT(*) FROM timers t JOIN agent_identities i ON i.agent_id = t.agent_id "
                "WHERE i.status = 'deleted' AND t.status IN ('active', 'scheduled', 'paused')"
            )
            + q(
                "SELECT COUNT(*) FROM wait_conditions w JOIN agent_identities i ON i.agent_id = w.agent_id "
                "WHERE i.status = 'deleted' AND w.status IN ('active', 'triggered')"
            )
            + q(
                "SELECT COUNT(*) FROM dispatch_memory_checkpoints c JOIN agent_identities i ON i.agent_id = c.agent_id "
                "WHERE i.status = 'deleted' AND c.state != 'done'"
            )
        )
        checks["deleted_zero_obligations"] = deleted_obligations == 0
        checks["unfinished_checkpoints_match"] = (
            q("SELECT COUNT(*) FROM dispatch_memory_checkpoints WHERE state != 'done'")
            == expected_interrupted
        )
        checks["open_turns_match"] = (
            q("SELECT COUNT(*) FROM turn_records WHERE json_extract(payload_json, '$.terminal') IS NULL")
            == expected_interrupted
        )
        checks["dequeued_queue_match"] = (
            q("SELECT COUNT(*) FROM queue_entries WHERE status = 'dequeued'")
            == expected_interrupted
        )
        checks["done_checkpoints_sufficient"] = (
            q("SELECT COUNT(*) FROM dispatch_memory_checkpoints WHERE state = 'done'")
            >= expected_done_checkpoints_min
        )
        done_rows_valid = True
        for (
            c_agent,
            c_inc,
            c_turn,
            c_msg,
            c_turn_idx,
            c_seed_digest,
            c_record_digest,
            c_payload_json,
        ) in conn.execute(
            "SELECT agent_id, identity_incarnation, turn_id, source_message_id, turn_index, "
            "       seed_digest, record_digest, payload_json "
            "FROM dispatch_memory_checkpoints WHERE state = 'done'"
        ).fetchall():
            try:
                parsed_ckpt = json.loads(c_payload_json)
            except json.JSONDecodeError:
                done_rows_valid = False
                break
            comp = parsed_ckpt.get("completed") if isinstance(parsed_ckpt, dict) else None
            key = comp.get("key") if isinstance(comp, dict) else None
            inv = comp.get("invocation") if isinstance(comp, dict) else None
            if not (
                isinstance(parsed_ckpt, dict)
                and parsed_ckpt.get("state") == "done"
                and isinstance(key, dict)
                and isinstance(inv, dict)
                and key.get("agent_id") == c_agent
                and key.get("identity_incarnation") == c_inc
                and key.get("actual_dispatch_turn_id") == c_turn
                and inv.get("message_id") == c_msg
                and inv.get("turn_index") == c_turn_idx
                and comp.get("seed_digest") == c_seed_digest
                and canonical_command_digest(parsed_ckpt) == c_record_digest
            ):
                done_rows_valid = False
                break
        checks["done_checkpoints_payload_consistent"] = done_rows_valid
        checks["active_timers_match"] = (
            q("SELECT COUNT(*) FROM timers WHERE status = 'active'") == expected_active
        )
        checks["active_waits_match"] = (
            q("SELECT COUNT(*) FROM wait_conditions WHERE status = 'active'") == expected_active
        )
        checks["open_work_items_match"] = (
            q("SELECT COUNT(*) FROM work_items WHERE state = 'open'") == expected_active
        )
    finally:
        conn.close()

    # Run offline read-only `holon daemon validate-startup --json` on the pristine home.
    proc = subprocess.run(
        [str(binary), "daemon", "validate-startup", "--json"],
        cwd=str(home),
        env=isolated_env(home, "http://127.0.0.1:1"),
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    validate_ok = proc.returncode == 0
    validate_status = None
    if proc.stdout.strip():
        try:
            parsed = json.loads(proc.stdout)
            validate_status = parsed.get("status")
            validate_ok = validate_ok and validate_status == "ok"
        except json.JSONDecodeError:
            validate_ok = False
    checks["daemon_validate_startup_ok"] = validate_ok

    failed = [name for name, ok in checks.items() if not ok]
    if failed:
        raise AssertionError(
            f"fixture contract validation failed: {failed} "
            f"(validate_startup_rc={proc.returncode}, validate_status={validate_status}, "
            f"stderr={proc.stderr.strip()[:400]})"
        )
    return {
        "ok": True,
        "checks": checks,
        "validate_startup_status": validate_status,
        "row_counts": inspect_db_counts(db_path),
    }


def _populate_deleted_identities_sql(
    conn: sqlite3.Connection,
    template_agent_id: str,
    deleted_count: int,
    seed: int,
) -> None:
    """Clone one runtime-produced legally deleted identity into `deleted_count` deterministic rows.

    Removes the temporary template row first so exact cardinality equals `deleted_count`.
    """
    row_ident = conn.execute(
        "SELECT kind, visibility, ownership, profile_preset, status, "
        "       parent_agent_id, lineage_parent_agent_id, delegated_from_task_id, "
        "       created_at, updated_at, archived_at, payload_json "
        "FROM agent_identities WHERE agent_id = ?",
        (template_agent_id,),
    ).fetchone()
    row_res = conn.execute(
        "SELECT reservation_state, reserved_at, retired_at, source "
        "FROM agent_identity_reservations WHERE agent_id = ?",
        (template_agent_id,),
    ).fetchone()
    row_job = conn.execute(
        "SELECT deletion_id, status, phase, created_at, updated_at, completed_at, payload_json "
        "FROM agent_deletion_jobs WHERE agent_id = ?",
        (template_agent_id,),
    ).fetchone()
    if not (row_ident and row_res and row_job):
        raise RuntimeError(
            f"missing runtime-created deleted template rows for {template_agent_id}: "
            f"ident={bool(row_ident)}, res={bool(row_res)}, job={bool(row_job)}"
        )

    template_ident_payload = json.loads(row_ident[11])
    template_job_payload = json.loads(row_job[6])

    # Remove the single runtime-created template identity and its job/reservation so count is exact.
    conn.execute("DELETE FROM agent_deletion_jobs WHERE agent_id = ?", (template_agent_id,))
    conn.execute("DELETE FROM agent_identity_reservations WHERE agent_id = ?", (template_agent_id,))
    conn.execute("DELETE FROM agent_identities WHERE agent_id = ?", (template_agent_id,))
    conn.execute("DELETE FROM agent_states WHERE agent_id = ?", (template_agent_id,))

    if deleted_count <= 0:
        return

    rng = random.Random(seed ^ 0xDE1E7ED)
    ident_rows = []
    res_rows = []
    job_rows = []
    for idx in range(deleted_count):
        ts_offset = timedelta(seconds=idx + rng.randint(0, 3))
        created_ts = iso_ts(BASE_EPOCH - timedelta(days=30) + ts_offset)
        deleted_ts = iso_ts(BASE_EPOCH - timedelta(days=1) + ts_offset)
        agent_id = f"deleted-hist-{seed:04x}-{idx:05d}"
        deletion_id = f"del-hist-{seed:04x}-{idx:05d}"

        ident_payload = dict(template_ident_payload)
        ident_payload["agent_id"] = agent_id
        if "name" in ident_payload:
            ident_payload["name"] = None
        ident_payload["status"] = "deleted"
        ident_payload["created_at"] = created_ts
        ident_payload["updated_at"] = deleted_ts
        ident_payload["deleted_at"] = deleted_ts

        job_payload = dict(template_job_payload)
        job_payload["deletion_id"] = deletion_id
        job_payload["agent_id"] = agent_id
        job_payload["status"] = "completed"
        job_payload["phase"] = "finalize"
        job_payload["created_at"] = created_ts
        job_payload["updated_at"] = deleted_ts
        job_payload["completed_at"] = deleted_ts
        job_payload["residue_verified_at"] = deleted_ts

        ident_rows.append(
            (
                agent_id,
                row_ident[0],
                row_ident[1],
                row_ident[2],
                row_ident[3],
                "deleted",
                row_ident[5],
                row_ident[6],
                row_ident[7],
                created_ts,
                deleted_ts,
                deleted_ts,
                json.dumps(ident_payload, separators=(",", ":")),
            )
        )
        res_rows.append((agent_id, "retired", created_ts, deleted_ts, row_res[3]))
        job_rows.append(
            (
                deletion_id,
                agent_id,
                "completed",
                "finalize",
                created_ts,
                deleted_ts,
                deleted_ts,
                json.dumps(job_payload, separators=(",", ":")),
            )
        )

    conn.executemany(
        "INSERT INTO agent_identities ("
        "  agent_id, kind, visibility, ownership, profile_preset, status, "
        "  parent_agent_id, lineage_parent_agent_id, delegated_from_task_id, "
        "  created_at, updated_at, archived_at, payload_json"
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        ident_rows,
    )
    conn.executemany(
        "INSERT INTO agent_identity_reservations ("
        "  agent_id, reservation_state, reserved_at, retired_at, source"
        ") VALUES (?, ?, ?, ?, ?)",
        res_rows,
    )
    conn.executemany(
        "INSERT INTO agent_deletion_jobs ("
        "  deletion_id, agent_id, status, phase, created_at, updated_at, completed_at, payload_json"
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        job_rows,
    )


def _populate_completed_history_sql(
    conn: sqlite3.Connection,
    active_agents: Sequence[str],
    extra_history_turns: int,
    seed: int,
) -> None:
    """Append deterministic unrelated completed historical turns and done checkpoints across active agents."""
    if extra_history_turns <= 0 or not active_agents:
        return

    # Inspect one real completed turn + done checkpoint from an active agent as a schema-accurate template.
    template_turn_row = conn.execute(
        "SELECT turn_id, agent_id, turn_index, created_at, payload_json "
        "FROM turn_records "
        "WHERE json_extract(payload_json, '$.terminal.kind') = 'completed' "
        "ORDER BY created_at LIMIT 1"
    ).fetchone()
    template_ckpt_row = conn.execute(
        "SELECT agent_id, identity_incarnation, turn_id, source_message_id, turn_index, "
        "       state, seed_digest, record_digest, payload_json "
        "FROM dispatch_memory_checkpoints "
        "WHERE state = 'done' "
        "ORDER BY turn_index LIMIT 1"
    ).fetchone()
    if not template_turn_row or not template_ckpt_row:
        raise RuntimeError(
            "expected at least one completed turn and done dispatch_memory_checkpoint from setup"
        )

    # Verify our Python canonical_command_digest matches the runtime's record_digest on the real template!
    template_ckpt_payload = json.loads(template_ckpt_row[8])
    computed_template_digest = canonical_command_digest(template_ckpt_payload)
    if computed_template_digest != template_ckpt_row[7]:
        raise RuntimeError(
            "canonical_command_digest mismatch against runtime-written done checkpoint: "
            f"python={computed_template_digest} runtime={template_ckpt_row[7]}"
        )

    template_turn_payload = json.loads(template_turn_row[4])
    incarnation_by_agent: Dict[str, int] = {}
    for agent_id in active_agents:
        inc_row = conn.execute(
            "SELECT COALESCE(json_extract(payload_json, '$.incarnation'), 1) "
            "FROM agent_identities WHERE agent_id = ?",
            (agent_id,),
        ).fetchone()
        incarnation_by_agent[agent_id] = int(inc_row[0]) if inc_row and inc_row[0] else 1

    # Query table columns of messages & turn_records so we stay compatible with schema defaults.
    msg_cols = [r[1] for r in conn.execute("PRAGMA table_info(messages)").fetchall()]
    turn_cols = [r[1] for r in conn.execute("PRAGMA table_info(turn_records)").fetchall()]
    template_msg_row = conn.execute(
        "SELECT payload_json FROM messages WHERE kind = 'webhook_event' ORDER BY created_at LIMIT 1"
    ).fetchone() or conn.execute(
        "SELECT payload_json FROM messages ORDER BY created_at LIMIT 1"
    ).fetchone()
    if not template_msg_row:
        raise RuntimeError("expected at least one message row from setup")
    template_msg_payload = json.loads(template_msg_row[0])

    max_birth_row = conn.execute(
        "SELECT MAX(v) FROM ("
        "  SELECT COALESCE(MAX(input_evidence_birth_seq), 0) AS v FROM turn_records "
        "  UNION ALL "
        "  SELECT COALESCE(MAX(input_evidence_birth_seq), 0) AS v FROM messages"
        ")"
    ).fetchone()
    next_birth_seq = (int(max_birth_row[0]) if max_birth_row and max_birth_row[0] else 0) + 1

    max_seq_by_agent: Dict[str, int] = {}
    for agent_id in active_agents:
        row = conn.execute(
            "SELECT COALESCE(MAX(message_seq), 0) FROM messages WHERE agent_id = ?",
            (agent_id,),
        ).fetchone()
        max_seq_by_agent[agent_id] = int(row[0]) if row and row[0] else 0

    msg_rows: List[Tuple[Any, ...]] = []
    turn_rows: List[Tuple[Any, ...]] = []
    ckpt_rows: List[Tuple[Any, ...]] = []

    base_turn_offset = 1000
    for idx in range(extra_history_turns):
        agent_id = active_agents[idx % len(active_agents)]
        incarnation = incarnation_by_agent[agent_id]
        turn_index = base_turn_offset + (idx // len(active_agents)) + 1
        turn_id = f"turn-hist-{seed:04x}-{idx:06d}"
        run_id = f"run-hist-{seed:04x}-{idx:06d}"
        source_msg_id = f"msg-hist-{seed:04x}-{idx:06d}"
        max_seq_by_agent[agent_id] += 1
        msg_seq = max_seq_by_agent[agent_id]
        ts = iso_ts(BASE_EPOCH - timedelta(hours=48) + timedelta(seconds=idx))

        msg_birth_seq = next_birth_seq
        next_birth_seq += 1
        turn_birth_seq = next_birth_seq
        next_birth_seq += 1

        body_obj = {"type": "text", "text": f"historical completed turn {idx}"}
        body_preview = json.dumps(body_obj, separators=(",", ":"))
        content_hash = "sha256:" + hashlib.sha256(body_preview.encode("utf-8")).hexdigest()
        m_payload = json.loads(json.dumps(template_msg_payload))
        m_payload["id"] = source_msg_id
        m_payload["message_seq"] = msg_seq
        m_payload["turn_id"] = turn_id
        m_payload["agent_id"] = agent_id
        m_payload["created_at"] = ts
        m_payload["body"] = body_obj
        m_json = json.dumps(m_payload, separators=(",", ":"))

        msg_col_values: Dict[str, Any] = {
            "evidence_id": source_msg_id,
            "agent_id": agent_id,
            "turn_id": turn_id,
            "message_id": source_msg_id,
            "message_seq": msg_seq,
            "task_id": None,
            "work_item_id": None,
            "created_at": ts,
            "kind": m_payload.get("kind", "webhook_event"),
            "content_ref": None,
            "content_hash": content_hash,
            "preview": body_preview,
            "payload_json": m_json,
            "identity_incarnation": incarnation,
            "input_evidence_revision": 1,
            "input_evidence_birth_seq": msg_birth_seq,
        }
        msg_rows.append(tuple(msg_col_values.get(col) for col in msg_cols))

        t_payload = json.loads(json.dumps(template_turn_payload))
        t_payload["turn_id"] = turn_id
        t_payload["agent_id"] = agent_id
        t_payload["turn_index"] = turn_index
        t_payload["created_at"] = ts
        if "run_id" in t_payload and t_payload["run_id"] is not None:
            t_payload["run_id"] = run_id
        if "owner" in t_payload and isinstance(t_payload["owner"], dict):
            t_payload["owner"] = {"kind": "agent_lifecycle", "agent_id": agent_id}
        if "input_message_ids" in t_payload:
            t_payload["input_message_ids"] = [source_msg_id]
        # Clear any template-agent-specific evidence references so historical turns are self-contained.
        for ref_list_key in (
            "produced_brief_ids",
            "tool_execution_ids",
            "waiting_condition_ids",
            "delivery_summary_ids",
            "task_ids",
        ):
            if ref_list_key in t_payload:
                t_payload[ref_list_key] = []
        if isinstance(t_payload.get("trigger"), dict):
            t_payload["trigger"]["message_id"] = source_msg_id
        if isinstance(t_payload.get("terminal"), dict):
            t_payload["terminal"]["completed_at"] = ts
            t_payload["terminal"].pop("no_brief_reason", None)
        t_json = json.dumps(t_payload, separators=(",", ":"))

        # Populate turn_records columns dynamically while satisfying canonical CHECK constraints.
        col_values: Dict[str, Any] = {
            "turn_id": turn_id,
            "agent_id": agent_id,
            "turn_index": turn_index,
            "run_id": run_id,
            "current_work_item_id": None,
            "trigger_message_id": source_msg_id,
            "terminal_kind": "completed",
            "created_at": ts,
            "updated_at": ts,
            "completed_at": ts,
            "payload_json": t_json,
            "owner_kind": "agent_lifecycle",
            "owner_id": agent_id,
            "replay_source_turn_id": None,
            "content_deleted_at": None,
            "identity_incarnation": incarnation,
            "input_evidence_revision": 1,
            "input_evidence_birth_seq": turn_birth_seq,
        }
        turn_rows.append(tuple(col_values.get(col) for col in turn_cols))

        c_payload = json.loads(json.dumps(template_ckpt_payload))
        seed_digest = canonical_command_digest(
            ["synthetic_done_history_seed/v1", agent_id, incarnation, turn_id, source_msg_id, turn_index]
        )
        # Keep the exact Done schema written by the runtime, rewriting nested key,
        # invocation, seed_digest, receipt_digest, and committed_at so columns and
        # payload agree under load_dispatch_memory_in.
        if not (isinstance(c_payload, dict) and isinstance(c_payload.get("completed"), dict)):
            raise RuntimeError("template done checkpoint payload missing 'completed' object")
        completed_obj = c_payload["completed"]
        completed_obj["key"] = {
            "agent_id": agent_id,
            "identity_incarnation": incarnation,
            "actual_dispatch_turn_id": turn_id,
        }
        completed_obj["invocation"] = {
            "message_id": source_msg_id,
            "turn_index": turn_index,
        }
        completed_obj["seed_digest"] = seed_digest
        completed_obj["committed_at"] = ts
        completed_obj["receipt_digest"] = canonical_command_digest(
            ["synthetic_done_receipt/v1", agent_id, turn_id, source_msg_id]
        )
        record_digest = canonical_command_digest(c_payload)
        ckpt_rows.append(
            (
                agent_id,
                incarnation,
                turn_id,
                source_msg_id,
                turn_index,
                "done",
                seed_digest,
                record_digest,
                json.dumps(c_payload, separators=(",", ":")),
            )
        )

    msg_placeholders = ", ".join("?" for _ in msg_cols)
    conn.executemany(
        f"INSERT INTO messages ({', '.join(msg_cols)}) VALUES ({msg_placeholders})",
        msg_rows,
    )
    placeholders = ", ".join("?" for _ in turn_cols)
    cols_sql = ", ".join(turn_cols)
    conn.executemany(f"INSERT INTO turn_records ({cols_sql}) VALUES ({placeholders})", turn_rows)
    conn.executemany(
        "INSERT INTO dispatch_memory_checkpoints ("
        "  agent_id, identity_incarnation, turn_id, source_message_id, turn_index, "
        "  state, seed_digest, record_digest, payload_json"
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        ckpt_rows,
    )
    # Keep runtime_sequences aligned with MESSAGE_SEQUENCE_DOMAIN ('message') and input_evidence.
    seq_table = conn.execute(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'runtime_sequences'"
    ).fetchone()
    if seq_table:
        for agent_id, max_seq in max_seq_by_agent.items():
            conn.execute(
                "INSERT INTO runtime_sequences (domain, scope_key, last_value) "
                "VALUES ('message', ?, ?) "
                "ON CONFLICT(domain, scope_key) DO UPDATE SET "
                "  last_value = MAX(runtime_sequences.last_value, excluded.last_value)",
                (f"agent:{agent_id}", max_seq),
            )
        conn.execute(
            "UPDATE runtime_sequences SET last_value = MAX(last_value, ?) "
            "WHERE domain LIKE '%input_evidence%'",
            (next_birth_seq - 1,),
        )


def generate_fixture(
    binary: Path,
    output_dir: Path,
    *,
    active_agents: int,
    deleted_identities: int,
    interrupted_turns: int,
    extra_history_turns: int,
    seed: int,
    tracker: ProcessTracker,
    timeout_secs: float = 120.0,
) -> Dict[str, Any]:
    """Generate one deterministic, unconsumed HOLON_HOME fixture and validate its contracts."""
    if active_agents < 1:
        raise ValueError("active_agents must be >= 1")
    if interrupted_turns < 0 or interrupted_turns > active_agents:
        raise ValueError("interrupted_turns must satisfy 0 <= interrupted_turns <= active_agents")
    if deleted_identities < 0 or extra_history_turns < 0:
        raise ValueError("deleted_identities and extra_history_turns must be >= 0")

    if output_dir.exists():
        raise FileExistsError(
            f"refusing to overwrite existing output destination: {output_dir}"
        )
    output_dir.mkdir(parents=True, exist_ok=False)
    prepare_home_skeleton(output_dir)

    active_ids = [DEFAULT_AGENT] + [f"active-{idx:02d}" for idx in range(1, active_agents)]
    deleted_template_id = f"deleted-template-{seed:04x}"

    provider = MockOpenAIProvider()
    proc: Optional[subprocess.Popen[Any]] = None
    try:
        port = free_loopback_port()
        listen_addr = f"127.0.0.1:{port}"
        base_url = f"http://{listen_addr}"
        spawn_ns = time.monotonic_ns()
        proc = spawn_isolated_serve(
            binary=binary,
            home=output_dir,
            listen_addr=listen_addr,
            provider_url=provider.base_url,
            stdout_path=output_dir / "setup.stdout",
            stderr_path=output_dir / "setup.stderr",
            tracker=tracker,
        )
        wait_until_healthy_ready(proc, base_url, timeout_secs=timeout_secs, start_ns=spawn_ns)

        # 1. Create active agents and the single deleted-identity template sequentially
        #    so background bootstraps never contend or drop initial turns.
        db_path = output_dir / "state" / "runtime.sqlite"
        all_to_create = list(active_ids) + [deleted_template_id]
        batch_size = 1
        created_so_far = 0
        for start in range(0, len(all_to_create), batch_size):
            batch = all_to_create[start : start + batch_size]
            for agent_id in batch:
                st, body = http_json(base_url, "POST", f"/api/control/agents/{agent_id}/create", {})
                if st >= 300:
                    raise RuntimeError(f"create agent {agent_id} failed: {st} {body}")
            created_so_far += len(batch)
            batch_deadline = time.monotonic() + timeout_secs
            while True:
                if proc.poll() is not None:
                    raise RuntimeError(f"setup daemon exited during bootstrap ({proc.returncode})")
                counts = inspect_db_counts(db_path)
                if (
                    counts["agent_identities_active"] == created_so_far
                    and counts["dispatch_memory_checkpoints_done"] >= created_so_far
                    and counts["dispatch_memory_checkpoints_unfinished"] == 0
                    and counts["turn_records_open"] == 0
                    and counts["queue_entries_queued"] == 0
                    and counts["queue_entries_dequeued"] == 0
                ):
                    break
                if time.monotonic() >= batch_deadline:
                    raise TimeoutError(
                        f"agent bootstrap batch ({created_so_far}/{len(all_to_create)}) "
                        f"did not settle within {timeout_secs}s: counts={counts}"
                    )
                time.sleep(0.05)

        # 2. Delete the template identity through the real deletion coordinator, and create
        #    open work items + 24h future timers + timer-backed WaitFor waits in bounded batches.
        st, body = http_json(
            base_url, "DELETE", f"/api/control/agents/{deleted_template_id}", {}
        )
        if st >= 300:
            raise RuntimeError(f"delete template agent failed: {st} {body}")

        waits_expected = 0
        for start in range(0, len(active_ids), batch_size):
            batch = active_ids[start : start + batch_size]
            wait_markers: Dict[str, Tuple[str, str]] = {}
            for agent_id in batch:
                st, body = http_json(
                    base_url,
                    "POST",
                    f"/api/control/agents/{agent_id}/work-items",
                    {"objective": f"startup benchmark work item for {agent_id} (seed={seed})"},
                )
                if st >= 300:
                    raise RuntimeError(f"create work item for {agent_id} failed: {st} {body}")
                st, body = http_json(
                    base_url,
                    "POST",
                    f"/api/control/agents/{agent_id}/timers",
                    {
                        "instruction": f"startup benchmark obligated timer for {agent_id}",
                        "duration_ms": 86_400_000,
                    },
                )
                if st >= 300 or not isinstance(body, dict) or not body.get("id"):
                    raise RuntimeError(f"create timer for {agent_id} failed: {st} {body}")
                timer_id = str(body["id"])
                wait_markers[f"BENCH_SETUP_WAIT_{seed:04x}_{agent_id}"] = (agent_id, timer_id)

            provider.set_wait_for_markers(wait_markers)
            for marker, (agent_id, _timer_id) in wait_markers.items():
                st, body = http_json(
                    base_url,
                    "POST",
                    f"/api/agents/{agent_id}/enqueue",
                    {"text": f"{marker}: register timer wait"},
                )
                if st >= 300:
                    raise RuntimeError(f"enqueue setup prompt for {agent_id} failed: {st} {body}")

            waits_expected += len(batch)
            batch_deadline = time.monotonic() + timeout_secs
            while True:
                if proc.poll() is not None:
                    raise RuntimeError(f"setup daemon exited during wait setup ({proc.returncode})")
                counts = inspect_db_counts(db_path)
                if (
                    counts["wait_conditions_active"] >= waits_expected
                    and counts["dispatch_memory_checkpoints_unfinished"] == 0
                    and counts["turn_records_open"] == 0
                    and counts["queue_entries_queued"] == 0
                    and counts["queue_entries_dequeued"] == 0
                ):
                    break
                if time.monotonic() >= batch_deadline:
                    raise TimeoutError(
                        f"wait setup batch ({waits_expected}/{active_agents}) "
                        f"did not settle within {timeout_secs}s: counts={counts}"
                    )
                time.sleep(0.05)

        # Wait until template deletion finishes and all setup turns are settled.
        setup_deadline = time.monotonic() + timeout_secs
        while True:
            if proc.poll() is not None:
                raise RuntimeError(f"setup daemon exited unexpectedly ({proc.returncode})")
            st, del_body = http_json(
                base_url,
                "GET",
                f"/api/control/agents/{deleted_template_id}/delete-status",
            )
            del_done = (
                st == 200
                and isinstance(del_body, dict)
                and isinstance(del_body.get("job"), dict)
                and del_body["job"].get("status") == "completed"
                and del_body["job"].get("phase") == "finalize"
            )
            counts = inspect_db_counts(db_path)
            turns_settled = (
                counts["wait_conditions_active"] >= active_agents
                and counts["dispatch_memory_checkpoints_done"] >= active_agents
                and counts["dispatch_memory_checkpoints_unfinished"] == 0
                and counts["turn_records_open"] == 0
                and counts["queue_entries_queued"] == 0
                and counts["queue_entries_dequeued"] == 0
            )
            if del_done and turns_settled:
                break
            if time.monotonic() >= setup_deadline:
                raise TimeoutError(
                    f"setup did not settle within {timeout_secs}s: del_done={del_done}, counts={counts}"
                )
            time.sleep(0.1)

        # 4. If interrupted_turns > 0, hold K real in-flight turns and SIGKILL to capture genuine crash state.
        if interrupted_turns > 0:
            interrupted_agents = active_ids[:interrupted_turns]
            hold_tags = [f"BENCH_HOLD_INTERRUPT_{seed:04x}_{aid}" for aid in interrupted_agents]
            provider.set_held_tags(hold_tags)
            for agent_id, tag in zip(interrupted_agents, hold_tags):
                st, body = http_json(
                    base_url,
                    "POST",
                    f"/api/agents/{agent_id}/enqueue",
                    {"text": f"{tag}: hold turn for startup checkpoint recovery"},
                )
                if st >= 300:
                    raise RuntimeError(f"enqueue held turn for {agent_id} failed: {st} {body}")

            hold_deadline = time.monotonic() + timeout_secs
            while True:
                if proc.poll() is not None:
                    raise RuntimeError(f"setup daemon exited while holding turns ({proc.returncode})")
                counts = inspect_db_counts(db_path)
                if (
                    provider.held_count() == interrupted_turns
                    and counts["dispatch_memory_checkpoints_unfinished"] == interrupted_turns
                    and counts["turn_records_open"] == interrupted_turns
                    and counts["queue_entries_dequeued"] == interrupted_turns
                ):
                    break
                if time.monotonic() >= hold_deadline:
                    raise TimeoutError(
                        f"held interrupted turns did not materialize within {timeout_secs}s: "
                        f"provider_held={provider.held_count()}/{interrupted_turns}, counts={counts}"
                    )
                time.sleep(0.05)

            # Force-kill the daemon process group to freeze the genuine interrupted crash state.
            tracker.terminate_proc(proc, force_kill=True)
            tracker.unregister_proc(proc)
            proc = None
        else:
            # Clean shutdown when 0 interrupted turns are requested.
            tracker.terminate_proc(proc, grace_secs=10.0, force_kill=False)
            tracker.unregister_proc(proc)
            proc = None
    finally:
        if proc is not None:
            tracker.terminate_proc(proc, force_kill=True)
            tracker.unregister_proc(proc)
        provider.close()

    # Remove volatile runtime files from the pristine template.
    shutil.rmtree(output_dir / "run", ignore_errors=True)
    for log_name in ("setup.stdout", "setup.stderr", "serve.stdout", "serve.stderr"):
        log_path = output_dir / log_name
        if log_path.exists():
            log_path.unlink()

    # 5. Deterministically populate deleted historical identities & unrelated completed history in SQLite.
    db_path = output_dir / "state" / "runtime.sqlite"
    conn = sqlite3.connect(str(db_path), timeout=30.0)
    try:
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        with conn:
            _populate_deleted_identities_sql(conn, deleted_template_id, deleted_identities, seed)
            _populate_completed_history_sql(conn, active_ids, extra_history_turns, seed)
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    finally:
        conn.close()

    # 6. Validate all fixture contracts (deletion, retired reservations, obligations, validate-startup).
    validation = validate_fixture_contract(
        home=output_dir,
        binary=binary,
        expected_active=active_agents,
        expected_deleted=deleted_identities,
        expected_interrupted=interrupted_turns,
        expected_done_checkpoints_min=active_agents + extra_history_turns,
    )
    return {
        "seed": seed,
        "parameters": {
            "active_agents": active_agents,
            "deleted_identities": deleted_identities,
            "interrupted_turns": interrupted_turns,
            "extra_history_turns": extra_history_turns,
        },
        "validation": validation,
    }


def main(argv: Optional[Sequence[str]] = None) -> int:
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="Path to holon executable")
    parser.add_argument("--output", type=Path, required=True, help="Destination directory for unconsumed fixture")
    parser.add_argument("--active-agents", type=int, default=25)
    parser.add_argument("--deleted-identities", type=int, default=0)
    parser.add_argument("--interrupted-turns", type=int, default=0)
    parser.add_argument("--extra-history-turns", type=int, default=0)
    parser.add_argument("--seed", type=int, default=5317)
    parser.add_argument("--timeout", type=float, default=120.0)
    args = parser.parse_args(argv)

    tracker = ProcessTracker()
    tracker.install_signal_handlers()
    manifest = generate_fixture(
        binary=args.binary.resolve(),
        output_dir=args.output.resolve(),
        active_agents=args.active_agents,
        deleted_identities=args.deleted_identities,
        interrupted_turns=args.interrupted_turns,
        extra_history_turns=args.extra_history_turns,
        seed=args.seed,
        tracker=tracker,
        timeout_secs=args.timeout,
    )
    print(json.dumps(manifest, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
