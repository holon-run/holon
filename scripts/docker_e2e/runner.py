#!/usr/bin/env python3
"""Release Docker E2E against a real LLM and the public Holon HTTP API.

Host-ownership contract (issue #4832): the image's default user is uid 10001,
but every container that writes into a host bind mount (the acceptance
workspace, the evidence tree) must run as the invoking host uid/gid so the
written files belong to the runner user and the host daemon can delete them
later. Named volumes seeded from the image are chowned to the host user by a
one-shot root container before any non-root container uses them. Container
evidence only lives in run-scoped directories under the per-case evidence
tree; new container entry points must keep both rules.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import http.client
import json
import os
import re
import secrets
import shlex
import shutil
import sqlite3
import stat
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable
from xml.etree import ElementTree

from .turn_protocol import agent_attribution, agent_binding, rfc3339_seconds, turn_settlement


ROOT = Path(__file__).resolve().parents[2]
DEFAULT_MANIFEST = ROOT / "tests/e2e/docker/manifest.json"
OPENAI_STUB_ROOT = ROOT / "tests/e2e/docker/openai_stub"
OPENAI_STUB_IMAGE = "holon-openai-responses-stub:local"
UPGRADE_SNAPSHOT_READER = ROOT / "scripts/docker_e2e/upgrade_snapshot.py"
DEFAULT_MODEL = "deepseek/deepseek-v4-flash"
OFFLINE_MODEL_CREDENTIAL_ENV = "DEEPSEEK_API_KEY"
OFFLINE_MODEL_CREDENTIAL = "docker-e2e-offline-provider-unused"
EVIDENCE_SCHEMA_VERSION = 1
SCHEDULER_ACCEPTANCE_REPORT_SCHEMA_VERSION = 1
SCHEDULER_COVERAGE_REPORT_SCHEMA_VERSION = 1
SCHEDULER_LIVE_CANARY_REPORT_SCHEMA_VERSION = 1
SCHEDULER_ENGINES = ("canonical",)
TERMINAL_STATUSES = {"awake_idle", "asleep", "awaiting_task"}
# Mirror of crates/holon-tools/src/tool/names.rs (`HIDDEN_FROM_MODEL_TOOLS` and
# `SHELL_HIDDEN_MODEL_TOOLS`). Kept synchronized by tests/test_docker_e2e_runner.py
# so live manifest drift is caught in main CI before release E2E runs.
HIDDEN_FROM_MODEL_TOOLS = frozenset(
    {
        "ListModelProviders",
        "ListProviderModels",
        "ListSubagentCleanup",
        "ListWebFetchProviders",
        "ListWebSearchProviders",
        "Sleep",
        "TaskList",
        "UseWorkspace",
    }
)
SHELL_HIDDEN_MODEL_TOOLS = frozenset(
    {
        # Timer (5)
        "CreateTimer",
        "ListTimers",
        "GetTimer",
        "EditTimerContent",
        "CancelTimer",
        # Workspace & Worktree (6)
        "GetWorkspaceState",
        "AttachWorkspace",
        "DetachWorkspace",
        "SwitchWorkspace",
        "CreateWorktree",
        "RemoveWorktree",
        # Agent introspection & low-frequency identity lifecycle (4)
        "GetAgent",
        "ListSubagents",
        "CreateAgent",
        "DeleteAgent",
        # Task control, self-follow-up and WorkItem reads (#5641, #5651)
        "ListTasks",
        "TaskStatus",
        "TaskInput",
        "TaskStop",
        "Enqueue",
        "ListWorkItems",
        "GetWorkItem",
    }
)
LIVE_SHELL_UNEXPOSED_MODEL_TOOLS = HIDDEN_FROM_MODEL_TOOLS | SHELL_HIDDEN_MODEL_TOOLS
_ENV_ASSIGNMENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=.*$")
_SHELL_SEPARATOR_CHARS = frozenset(";&|\n")
RUNTIME_DB_COPY_TIMEOUT_SECONDS = 120
DOCKER_CONTROL_TIMEOUT_SECONDS = 30
# Volume chown fixup budget (issue #5916): ``chown -R`` walks every inode on
# a populated volume and can outrun the 30s control budget on a cold runner.
# Only this fixup gets the longer budget plus one bounded retry; every other
# docker control step keeps the 30s default.
CHOWN_VOLUME_TIMEOUT_SECONDS = 120
CHOWN_VOLUME_RETRY_MAX_ATTEMPTS = 2
DOCKER_CIRCUIT_BREAKER_THRESHOLD = 2


def host_uid_gid() -> tuple[int, int]:
    """Return the invoking user's uid/gid for container user pinning."""
    return os.getuid(), os.getgid()


def host_user_args() -> list[str]:
    """``docker run`` args pinning the container to the host uid/gid (L1)."""
    uid, gid = host_uid_gid()
    return ["--user", f"{uid}:{gid}"]


def host_user_spec() -> str:
    uid, gid = host_uid_gid()
    return f"{uid}:{gid}"

CONTEXT_EVENT_LIMIT = 300
CONTEXT_BRIEF_LIMIT = 10
CONTEXT_TRANSCRIPT_LIMIT = 20
# Bounded tolerance for scheduler-spawn-agent-supervision (issue #4577):
# TaskStatus may fail transiently with retryable runtime_db_busy while the
# runtime publishes a child observer during a read. Keep tolerance tight and
# visible; exceeding either cap still fails the scenario.
SPAWN_STORAGE_BUSY_TOLERANCE_MAX_EVENTS = 2
SPAWN_STORAGE_BUSY_TOLERANCE_MAX_WINDOW_SECONDS = 60.0
# Bounded retry for the same case (issue #4577): tolerance alone leaves a
# required tool without any successful event, so the scenario retries once when
# the only gap is tolerated retryable storage busy. The retried attempt must
# still produce real success events; both caps bound the extra cost, and
# exceeding either cap fails the case with both attempts' evidence.
SPAWN_STORAGE_BUSY_RETRY_MAX_ATTEMPTS = 2
SPAWN_STORAGE_BUSY_RETRY_MAX_WINDOW_SECONDS = 1800.0


class DockerCircuitBreakerOpen(RuntimeError):
    pass


class StartupGateClosed(Exception):
    """A startup state probe reached the listen-first router."""


BOOTSTRAP_DEFERRED_TERMINAL_KINDS = frozenset(
    {"deferred_to_fallback", "provider_failed_needs_recovery"}
)


class BootstrapProviderFailure(RuntimeError):
    """Raised when the default bootstrap turn parks on an unrecoverable provider failure."""

    def __init__(
        self, message: str, *, failure_kind: str = "provider_bootstrap_parked"
    ) -> None:
        super().__init__(message)
        self.failure_kind = failure_kind


def _is_bootstrap_message_id(message_id: Any, agent_id: str) -> bool:
    if not isinstance(message_id, str) or not message_id:
        return False
    prefix = f"agent_bootstrap_message:{agent_id}"
    return message_id == prefix or message_id.startswith(f"{prefix}:")


def _same_commit_recovery_enqueued(
    chronological_events: list[dict[str, Any]],
    terminal_index: int,
    *,
    turn_id: str,
    terminal_kind: str,
    agent_id: str,
) -> tuple[int, str] | None:
    """Locate the ``recovery_enqueued`` event committed for ``turn_id``.

    ``runtime.rs`` pushes ``turn_terminal``, ``turn_record``, and
    ``recovery_enqueued`` consecutively in one ``TransitionCommit``. Match
    either an explicit ``source_turn_id`` on ``recovery_enqueued`` or that
    exact consecutive triple (with consecutive ``event_seq`` when present).
    """
    terminal_event = chronological_events[terminal_index]
    term_seq = terminal_event.get("event_seq")

    # Prefer explicit source_turn_id if emitted by a newer runtime.
    for idx in range(terminal_index + 1, len(chronological_events)):
        event = chronological_events[idx]
        if event.get("type") != "recovery_enqueued":
            continue
        payload = event.get("payload") or {}
        if payload.get("source_turn_id") != turn_id:
            continue
        if payload.get("agent_id") not in (None, agent_id):
            continue
        if payload.get("source_terminal_kind") not in (None, terminal_kind):
            continue
        message_id = payload.get("message_id")
        if isinstance(message_id, str) and message_id:
            return idx, message_id

    if terminal_index + 2 >= len(chronological_events):
        return None
    record_event = chronological_events[terminal_index + 1]
    recovery_event = chronological_events[terminal_index + 2]
    if (
        record_event.get("type") != "turn_record"
        or (record_event.get("payload") or {}).get("turn_id") != turn_id
    ):
        return None
    if recovery_event.get("type") != "recovery_enqueued":
        return None
    if isinstance(term_seq, int):
        if (
            record_event.get("event_seq") != term_seq + 1
            or recovery_event.get("event_seq") != term_seq + 2
        ):
            return None
    rec_payload = recovery_event.get("payload") or {}
    if rec_payload.get("agent_id") not in (None, agent_id):
        return None
    if rec_payload.get("source_terminal_kind") != terminal_kind:
        return None
    if rec_payload.get("source_turn_id") not in (None, turn_id):
        return None
    message_id = rec_payload.get("message_id")
    if not isinstance(message_id, str) or not message_id:
        return None
    return terminal_index + 2, message_id


def _format_bootstrap_state_summary(state: dict[str, Any] | None) -> str:
    if not isinstance(state, dict):
        return ""
    agent = (state.get("agent") or {}).get("agent")
    session = state.get("session")
    if not isinstance(agent, dict):
        return ""
    pending = (
        session.get("pending_count")
        if isinstance(session, dict) and "pending_count" in session
        else agent.get("pending")
    )
    parts = [
        f"status={agent.get('status')}",
        f"turn_index={agent.get('turn_index')}",
        f"pending={pending}",
    ]
    if agent.get("current_run_id") is not None:
        parts.append(f"current_run_id={agent.get('current_run_id')}")
    last_turn = agent.get("last_turn_terminal") or (
        session.get("last_turn") if isinstance(session, dict) else None
    )
    if isinstance(last_turn, dict):
        if last_turn.get("kind"):
            parts.append(f"last_turn_kind={last_turn['kind']}")
        msg = last_turn.get("last_assistant_message")
        if isinstance(msg, str) and msg.strip():
            compact = " ".join(msg.split())
            if len(compact) > 300:
                compact = compact[:297] + "..."
            parts.append(f"detail={compact}")
    return ", ".join(parts)


def run(
    args: list[str],
    *,
    check: bool = True,
    capture: bool = True,
    env: dict[str, str] | None = None,
    timeout: float | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        args,
        check=check,
        text=True,
        capture_output=capture,
        env=env,
        timeout=timeout,
    )


def _docker_failure_detail(error: Exception) -> str:
    """Compact per-attempt failure detail for docker fixup retries."""
    if isinstance(error, subprocess.TimeoutExpired):
        return f"timed out after {error.timeout}s"
    if isinstance(error, subprocess.CalledProcessError):
        output = ((error.stdout or "") + (error.stderr or "")).strip()
        return f"exit {error.returncode}" + (f": {output}" if output else "")
    return f"{type(error).__name__}: {error}"


def remove_evidence_tree(path: Path, image: str) -> None:
    try:
        shutil.rmtree(path)
        return
    except PermissionError as error:
        repair = run(
            [
                "docker",
                "run",
                "--rm",
                "--user",
                "0:0",
                "--volume",
                f"{path.parent.resolve()}:/evidence",
                "--entrypoint",
                "sh",
                image,
                "-c",
                'chmod -R a+rwX -- "/evidence/$1"',
                "sh",
                path.name,
            ],
            check=False,
            timeout=DOCKER_CONTROL_TIMEOUT_SECONDS,
        )
        if repair.returncode != 0:
            detail = (repair.stdout + repair.stderr).strip()
            raise RuntimeError(
                f"failed to repair Docker-owned evidence permissions for {path}"
                + (f": {detail}" if detail else "")
            ) from error
    shutil.rmtree(path)


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(redact_evidence(value), indent=2, ensure_ascii=False) + "\n"
    )


class StorageBusyTolerance:
    """Bounded tolerance for retryable runtime_db_busy tool failures.

    A tolerated failure is a `tool_execution_failed` event whose payload
    carries `error_kind` "runtime_db_busy" with `tool_error.retryable` true
    and `tool_error.domain` "storage". The tolerated count and the span from
    the first to the last tolerated failure are both capped; exceeding either
    cap, or any non-qualifying failure, still fails the assertion.
    """

    def __init__(self, max_events: int, max_window_seconds: float) -> None:
        self.max_events = max_events
        self.max_window_seconds = max_window_seconds


def event_ts_seconds(event: dict[str, Any]) -> float:
    ts = event.get("ts")
    require(
        isinstance(ts, str) and bool(ts.strip()),
        f"event envelope is missing ts for tolerance accounting: {event.get('id')}",
    )
    return rfc3339_seconds(ts).timestamp()


def is_retryable_storage_busy_failure(event: dict[str, Any]) -> bool:
    payload = event.get("payload") or {}
    tool_error = payload.get("tool_error") or {}
    return (
        payload.get("error_kind") == "runtime_db_busy"
        and tool_error.get("retryable") is True
        and tool_error.get("domain") == "storage"
    )


def partition_storage_busy_failures(
    label: str,
    failures: list[dict[str, Any]],
    tolerance: StorageBusyTolerance,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Split failures into intolerable events and visible tolerated records.

    Raises AssertionError when no tolerated event can absorb a failure or a
    tolerance cap is exceeded, so the caller can keep its strict `require`.
    """
    busy_indexes = [
        index
        for index, event in enumerate(failures)
        if is_retryable_storage_busy_failure(event)
    ]
    if not busy_indexes:
        return list(failures), []
    busy = [failures[index] for index in busy_indexes]
    if len(busy) > tolerance.max_events:
        raise AssertionError(
            f"{label}: retryable storage busy tool failures exceeded the "
            f"tolerated count cap ({len(busy)} > {tolerance.max_events}): "
            f"{failures}"
        )
    timestamps = [event_ts_seconds(event) for event in busy]
    window = max(timestamps) - min(timestamps)
    if window > tolerance.max_window_seconds:
        raise AssertionError(
            f"{label}: retryable storage busy tool failures exceeded the "
            f"tolerated window cap ({window:.1f}s > "
            f"{tolerance.max_window_seconds:.1f}s): {failures}"
        )
    records = [
        {
            "event_seq": event.get("event_seq"),
            "ts": event.get("ts"),
            "turn_id": event["payload"].get("turn_id"),
            "tool_name": event["payload"].get("tool_name"),
            "error_kind": event["payload"].get("error_kind"),
            "message": event["payload"].get("tool_error", {}).get("message"),
            "operation": (event["payload"].get("tool_error", {}).get("details") or {})
            .get("operation"),
        }
        for event in busy
    ]
    busy_set = set(busy_indexes)
    intolerable = [
        event for index, event in enumerate(failures) if index not in busy_set
    ]
    return intolerable, records


def tolerated_storage_busy_evidence(
    tolerance: StorageBusyTolerance,
    records: list[dict[str, Any]],
) -> dict[str, Any]:
    window = 0.0
    timestamps = [record["ts"] for record in records if record.get("ts")]
    if len(timestamps) > 1:
        parsed = [rfc3339_seconds(ts) for ts in timestamps]
        window = (max(parsed) - min(parsed)).total_seconds()
    return {
        "tolerance": {
            "max_events": tolerance.max_events,
            "max_window_seconds": tolerance.max_window_seconds,
        },
        "tolerated_count": len(records),
        "window_seconds": round(window, 3),
        "tolerated": records,
    }


class RetryableStorageBusyCoverage(Exception):
    """Required tools are missing only because of tolerated storage busy.

    Raised from tool assertions so a scenario can retry within its caps instead
    of failing on a transient publication read. A required tool that is missing
    for any other reason keeps its strict assertion.
    """

    def __init__(
        self,
        label: str,
        missing: list[str],
        records: list[dict[str, Any]],
    ) -> None:
        self.label = label
        self.missing = missing
        self.records = records
        super().__init__(
            f"{label}: required tools {missing} have no successful event and "
            f"only tolerated retryable storage busy was observed: {records}"
        )


def storage_busy_retry_attempt(
    attempt: int,
    error: RetryableStorageBusyCoverage | None = None,
) -> dict[str, Any]:
    """Describe one retry attempt for the durable retry evidence record."""
    record: dict[str, Any] = {
        "attempt": attempt,
        "outcome": "pass" if error is None else "retryable-storage-busy",
    }
    if error is not None:
        record["label"] = error.label
        record["missing_required_tools"] = error.missing
        record["tolerated_storage_busy"] = error.records
    return record


def archive_attempt_evidence(evidence: Path, attempt: int) -> Path:
    """Move one attempt's evidence under ``attempt-<n>`` before a retry.

    A bounded retry must keep both attempts visible, so the retried attempt
    starts with an empty evidence directory while the previous attempt's files
    stay preserved in a stable subdirectory. Only directory entries are moved,
    which also works for root-owned container output.
    """
    archived = evidence / f"attempt-{attempt}"
    require(
        not archived.exists(),
        f"attempt {attempt} evidence is already archived at {archived}",
    )
    archived.mkdir(parents=True)
    for child in sorted(evidence.iterdir()):
        if child == archived:
            continue
        child.rename(archived / child.name)
    return archived


def run_case_with_storage_busy_retry(
    harness: "CaseHarness",
    label: str,
    attempt: Callable[[], None],
    *,
    max_attempts: int,
    max_window_seconds: float,
) -> None:
    """Run a case attempt with bounded retry for tolerated storage busy.

    The retry only happens when the attempt reports that its required tools are
    missing solely because of tolerated retryable storage busy. Both caps are
    enforced and at least one retry is only taken while both still have room, so
    a persistent busy stays a visible failure instead of a silent pass.
    """
    require(max_attempts >= 1, "storage busy retry needs at least one attempt")
    require(
        max_window_seconds > 0,
        "storage busy retry window must be positive",
    )
    started = time.monotonic()
    attempts: list[dict[str, Any]] = []
    for attempt_number in range(1, max_attempts + 1):
        try:
            attempt()
        except RetryableStorageBusyCoverage as error:
            attempts.append(storage_busy_retry_attempt(attempt_number, error))
            elapsed = time.monotonic() - started
            if attempt_number >= max_attempts:
                exhausted_reason = (
                    f"attempts exhausted ({attempt_number} >= {max_attempts})"
                )
            elif elapsed >= max_window_seconds:
                exhausted_reason = (
                    f"retry window exhausted ({elapsed:.1f}s >= "
                    f"{max_window_seconds:.1f}s)"
                )
            else:
                exhausted_reason = ""
            if exhausted_reason:
                write_json(
                    harness.evidence / f"{label}-storage-busy-retry.json",
                    {
                        "label": label,
                        "outcome": "failed",
                        "reason": exhausted_reason,
                        "max_attempts": max_attempts,
                        "max_window_seconds": max_window_seconds,
                        "attempts": attempts,
                    },
                )
                raise AssertionError(
                    f"{label}: required tools stayed unavailable after bounded "
                    f"storage busy retry ({exhausted_reason}); attempts: "
                    f"{json.dumps(attempts, ensure_ascii=False)}"
                ) from error
            print(
                f"RETRY {label}: attempt {attempt_number} missed required tools "
                f"{error.missing} with tolerated retryable storage busy only; "
                f"retrying as attempt {attempt_number + 1}/{max_attempts}"
            )
            harness.reset_for_retry(attempt_number + 1)
            continue
        attempts.append(storage_busy_retry_attempt(attempt_number))
        if attempt_number > 1:
            write_json(
                harness.evidence / f"{label}-storage-busy-retry.json",
                {
                    "label": label,
                    "outcome": "passed",
                    "max_attempts": max_attempts,
                    "max_window_seconds": max_window_seconds,
                    "attempts": attempts,
                },
            )
        return


CALLBACK_CAPABILITY_PATTERN = re.compile(
    r"(/api/callbacks/(?:wake|enqueue)/)[A-Za-z0-9_-]+"
)
CALLBACK_CAPABILITY_SCAN_PATTERN = re.compile(
    r"/api/callbacks/(?:wake|enqueue)/(?!<redacted>)[A-Za-z0-9_-]+"
)
BEARER_SECRET_PATTERN = re.compile(
    r"(?:Authorization:\s*Bearer\s+|\"authorization\"\s*:\s*\"Bearer\s+)"
    r"(?!<token>)[A-Za-z0-9._~+/=-]{8,}",
    re.IGNORECASE,
)


def redact_evidence(value: Any, secrets_to_redact: list[str] | None = None) -> Any:
    if isinstance(value, dict):
        return {
            key: redact_evidence(item, secrets_to_redact)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [redact_evidence(item, secrets_to_redact) for item in value]
    if isinstance(value, str):
        for secret in secrets_to_redact or []:
            if len(secret) >= 8:
                value = value.replace(secret, "<redacted>")
        return CALLBACK_CAPABILITY_PATTERN.sub(r"\1<redacted>", value)
    return value


DAEMON_FATAL_LOG_PATTERN = re.compile(
    r"has overflowed its stack|fatal runtime error:|panicked at|stack backtrace:|SIGABRT|SIGSEGV|Segmentation fault|Aborted",
    re.IGNORECASE,
)


def _latest_container_log(evidence: Path) -> Path | None:
    logs: list[tuple[int, Path]] = []
    for path in evidence.glob("container-*.log"):
        match = re.fullmatch(r"container-(\d+)\.log", path.name)
        if match:
            logs.append((int(match.group(1)), path))
    if not logs:
        return None
    logs.sort(key=lambda item: item[0])
    return logs[-1][1]


def collect_daemon_failure_diagnostics(
    evidence: Path,
    *,
    container_state: dict[str, Any] | None = None,
    request_error: dict[str, Any] | None = None,
    secrets_to_redact: list[str] | None = None,
) -> dict[str, Any]:
    """Correlate failing HTTP request stage, container exit state, and daemon stderr."""
    log_path = _latest_container_log(evidence)
    fatal_lines: list[str] = []
    log_tail: list[str] = []
    if log_path is not None and log_path.is_file():
        lines = [
            line.rstrip()
            for line in log_path.read_text(errors="replace").splitlines()
            if line.strip()
        ]
        log_tail = lines[-10:]
        fatal_lines = [
            line for line in lines if DAEMON_FATAL_LOG_PATTERN.search(line)
        ][-10:]

    diagnostics: dict[str, Any] = {
        "request_error": request_error,
        "container_state": container_state,
        "container_log": log_path.name if log_path is not None else None,
        "fatal_lines": fatal_lines,
        "log_tail": log_tail,
    }
    diagnostics = redact_evidence(diagnostics, secrets_to_redact)

    parts: list[str] = []
    redacted_req = diagnostics.get("request_error")
    if isinstance(redacted_req, dict) and redacted_req.get("method") and redacted_req.get("path"):
        parts.append(f"request={redacted_req['method']} {redacted_req['path']}")
    redacted_state = diagnostics.get("container_state")
    if isinstance(redacted_state, dict):
        state_bits = [f"status={redacted_state.get('status')}"]
        if redacted_state.get("exit_code") is not None:
            state_bits.append(f"exit_code={redacted_state.get('exit_code')}")
        if redacted_state.get("oom_killed") is not None:
            state_bits.append(
                f"oom_killed={str(bool(redacted_state.get('oom_killed'))).lower()}"
            )
        parts.append("container=" + " ".join(state_bits))
    redacted_fatal = diagnostics.get("fatal_lines") or []
    redacted_tail = diagnostics.get("log_tail") or []
    exited_nonzero = isinstance(redacted_state, dict) and (
        redacted_state.get("running") is False
        or (redacted_state.get("exit_code") not in (None, 0))
    )
    if redacted_fatal:
        parts.append("daemon_fatal=" + " | ".join(redacted_fatal[-4:]))
    elif (exited_nonzero or redacted_req) and redacted_tail:
        parts.append("daemon_log_tail=" + " | ".join(redacted_tail[-3:]))

    diagnostics["summary"] = "; ".join(parts)
    return diagnostics


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def first_env(*names: str, default: str = "") -> str:
    for name in names:
        value = os.environ.get(name, "").strip()
        if value:
            return value
    return default


def provider_file_paths(
    env_file: Path | None,
    config_file: Path | None,
) -> tuple[Path | None, Path | None]:
    env_file_value = env_file or first_env(
        "HOLON_E2E_PROVIDER_ENV_FILE",
        "HOLON_E2E_DOCKER_ENV_FILE",
        "HOLON_LIVE_DOCKER_ENV_FILE",
    )
    config_file_value = config_file or first_env(
        "HOLON_E2E_PROVIDER_CONFIG_FILE",
        "HOLON_E2E_CONFIG_FILE",
    )
    return (
        Path(env_file_value).resolve() if env_file_value else None,
        Path(config_file_value).resolve() if config_file_value else None,
    )


def env_flag(*names: str) -> bool:
    return first_env(*names).lower() in {"1", "true", "yes", "on"}


def inferred_credential_env(model: str) -> str | None:
    provider = model.split("/", 1)[0].split("@", 1)[0]
    return {
        "openai": "OPENAI_API_KEY",
        "anthropic": "ANTHROPIC_AUTH_TOKEN",
        "deepseek": "DEEPSEEK_API_KEY",
        "deepseek-anthropic": "DEEPSEEK_API_KEY",
        "xai": "XAI_API_KEY",
    }.get(provider)


def normalize_model_route(model: str) -> str:
    if "/" not in model:
        return model
    provider, name = model.split("/", 1)
    if "@" not in provider:
        provider = f"{provider}@default"
    return f"{provider}/{name}"


def model_route_provider(model: str) -> str:
    return model.split("/", 1)[0]


def canonical_model_route_entry(entry: dict[str, Any]) -> str | None:
    family = str(entry.get("provider_family") or "")
    endpoint = str(entry.get("endpoint") or "")
    model_ref = str((entry.get("policy") or {}).get("model_ref") or "")
    model = model_ref.split("/", 1)[-1] if "/" in model_ref else ""
    if not (family and endpoint and model):
        return None
    return f"{family}@{endpoint}/{model}"


def require_runtime_model_route(
    harness: "CaseHarness",
    label: str,
    runtime_route: str,
    models_payload: dict[str, Any],
) -> None:
    """Require the runtime route to serve the requested model route.

    The runtime canonicalizes provider and model aliases while loading the
    configured route (``dashscope-token-plan/qwen-3.7`` becomes
    ``dashscope@token-plan/qwen3.7-max``), so literal equality only holds for
    requests that already use canonical routes. When the strings differ, the
    runtime route is accepted only when the runtime's own model catalog
    confirms the resolution: an availability entry for the requested provider
    that reconstructs to the served route and reports it as available.
    """
    requested = normalize_model_route(harness.model)
    served = normalize_model_route(str(runtime_route))
    if served == requested:
        return
    requested_provider = model_route_provider(harness.model)
    confirmations = []
    for entry in models_payload.get("model_availability") or []:
        canonical = canonical_model_route_entry(entry)
        if canonical is None or normalize_model_route(canonical) != served:
            continue
        entry_providers = {
            str(entry.get("route_provider") or ""),
            model_route_provider(canonical),
        }
        if requested_provider not in entry_providers:
            continue
        confirmations.append(entry)
    require(
        confirmations,
        f"{label} model route mismatch: runtime served {runtime_route!r} for "
        f"requested {harness.model!r}; the runtime model catalog did not "
        "confirm the canonical resolution",
    )
    unavailable = [
        str(entry.get("unavailable_reason"))
        for entry in confirmations
        if entry.get("available") is not True
    ]
    require(
        not unavailable,
        f"{label} model route is not available: {unavailable}",
    )


def load_runtime_config(path: Path | None) -> dict[str, Any]:
    if path is None:
        return {}
    require(path.is_file(), f"config file does not exist: {path}")
    value = json.loads(path.read_text())
    require(isinstance(value, dict), "config file must contain a JSON object")
    return value


def merged_runtime_config(
    config: dict[str, Any],
    model: str,
    model_runtime_override: dict[str, int] | None,
) -> dict[str, Any]:
    merged = copy.deepcopy(config)
    if model_runtime_override:
        models = merged.setdefault("models", {})
        require(isinstance(models, dict), "config models must be a JSON object")
        catalog = models.setdefault("catalog", {})
        require(
            isinstance(catalog, dict), "config models.catalog must be a JSON object"
        )
        catalog[model] = dict(model_runtime_override)
    return merged


def provider_base_url_env(model: str) -> str:
    route = model.split("/", 1)[0]
    provider, separator, endpoint = route.partition("@")
    if provider == "anthropic":
        return "ANTHROPIC_BASE_URL"
    endpoint_overrides = {
        ("volcengine", "plan"): "HOLON_VOLCENGINE_AGENT_BASE_URL",
    }
    if separator and endpoint != "default":
        override = endpoint_overrides.get((provider, endpoint))
        require(
            override is not None,
            f"provider failure retry does not know the base URL environment for {route}",
        )
        return override
    fragment = "".join(
        character.upper() if character.isalnum() else "_" for character in provider
    )
    return f"HOLON_{fragment}_BASE_URL"


class CaseHarness:
    def __init__(
        self,
        *,
        case_id: str,
        image: str,
        model: str,
        model_fallbacks: list[str] | None = None,
        disable_provider_fallback: bool = True,
        requires_model: bool = True,
        credential_envs: list[str],
        env_file: Path | None,
        runtime_env: dict[str, str],
        evidence_root: Path,
        timeout_seconds: int,
        keep: bool,
        runtime_config: dict[str, Any] | None = None,
        provider_mode: str = "live",
        stub_scenario: str | None = None,
        model_runtime_override: dict[str, int] | None = None,
        tool_assertion_mode: str = "strict",
        resource_names: dict[str, str] | None = None,
        control_token: str | None = None,
        previous_image: str | None = None,
        credential_delivery: str = "env",
        bootstrap_agent_id: str | None = None,
    ) -> None:
        suffix = secrets.token_hex(4)
        self.case_id = case_id
        self.image = image
        self.model = model if requires_model else DEFAULT_MODEL
        self.model_fallbacks = list(model_fallbacks or []) if requires_model else []
        self.disable_provider_fallback = (
            disable_provider_fallback if requires_model else True
        )
        self.credential_envs = credential_envs if requires_model else []
        self.env_file = env_file if requires_model else None
        self.runtime_config = copy.deepcopy(runtime_config or {})
        self.runtime_env = dict(runtime_env)
        if not requires_model:
            self.runtime_env.setdefault(
                OFFLINE_MODEL_CREDENTIAL_ENV,
                OFFLINE_MODEL_CREDENTIAL,
            )
        self.evidence = evidence_root / case_id
        if self.evidence.exists():
            remove_evidence_tree(self.evidence, self.image)
        self.timeout_seconds = timeout_seconds
        self.keep = keep
        self.provider_mode = provider_mode
        self.stub_scenario = stub_scenario
        self.stub_provider_base_url: str | None = None
        self.model_runtime_override = dict(model_runtime_override or {})
        self._model_runtime_override_seeded = False
        self.tool_assertion_mode = tool_assertion_mode
        self.credential_delivery = credential_delivery
        self.previous_image = previous_image
        self.bootstrap_agent_id = bootstrap_agent_id
        names = resource_names or {}
        self.volume = names.get("volume", f"holon-live-{case_id}-{suffix}")
        self.network = names.get("network", f"holon-live-{case_id}-{suffix}")
        self.container = names.get("container", f"holon-live-{case_id}-{suffix}")
        self.stub_container = names.get(
            "stub_container", f"holon-openai-stub-{case_id}-{suffix}"
        )
        self.token = control_token or secrets.token_urlsafe(24)
        self.base_url = ""
        self.agent_id = ""
        workspace_parent = names.get("workspace_parent")
        self.workspace_parent = (
            Path(workspace_parent) if workspace_parent else self.evidence / "workspace"
        )
        self.log_index = 0
        self.last_request_error: dict[str, Any] | None = None
        self._docker_health = {
            "lock": threading.Lock(),
            "consecutive_failures": 0,
            "open": False,
            "last_error": None,
        }
        self._checkpoint_state = {
            "lock": threading.Lock(),
            "claimed": set(),
        }
        self._prompt_scopes: dict[str, dict[str, Any]] = {}
        self._tolerated_storage_busy: dict[str, list[dict[str, Any]]] = {}
        self.evidence.mkdir(parents=True, exist_ok=True)

    def docker(self, *args: str, **kwargs: Any) -> subprocess.CompletedProcess[str]:
        with self._docker_health["lock"]:
            if self._docker_health["open"]:
                raise DockerCircuitBreakerOpen(
                    "Docker circuit breaker is open after consecutive control-plane failures"
                )
        if "timeout" not in kwargs and args:
            bounded = args[0] in {
                "cp",
                "inspect",
                "kill",
                "logs",
                "network",
                "port",
                "ps",
                "rm",
                "stats",
                "version",
                "volume",
            } or (args[0] == "run" and "--detach" in args)
            if bounded:
                kwargs["timeout"] = DOCKER_CONTROL_TIMEOUT_SECONDS
        try:
            result = run(["docker", *args], **kwargs)
        except (
            subprocess.CalledProcessError,
            subprocess.TimeoutExpired,
            OSError,
        ) as error:
            with self._docker_health["lock"]:
                self._docker_health["consecutive_failures"] += 1
                self._docker_health["last_error"] = f"{type(error).__name__}: {error}"
                if (
                    self._docker_health["consecutive_failures"]
                    >= DOCKER_CIRCUIT_BREAKER_THRESHOLD
                ):
                    self._docker_health["open"] = True
            raise
        with self._docker_health["lock"]:
            self._docker_health["consecutive_failures"] = 0
            self._docker_health["last_error"] = None
        return result

    def check_docker_health(self, label: str) -> dict[str, Any]:
        try:
            result = self.docker(
                "version",
                "--format",
                "{{json .Server}}",
                timeout=10,
            )
            server = json.loads(result.stdout)
            health = {
                "status": "healthy",
                "checked_at": utc_now(),
                "server_version": server.get("Version"),
                "os": server.get("Os"),
                "arch": server.get("Arch"),
            }
        except Exception as error:
            health = {
                "status": "failed",
                "checked_at": utc_now(),
                "error": f"{type(error).__name__}: {error}",
            }
            write_json(self.evidence / f"{label}-docker-health.json", health)
            raise
        write_json(self.evidence / f"{label}-docker-health.json", health)
        return health

    def inspect_container_state(self, label: str) -> dict[str, Any] | None:
        """Record the Holon daemon container exit status and health for failure triage."""
        result = self.docker(
            "inspect",
            "--format",
            "{{json .State}}",
            self.container,
            check=False,
        )
        if result.returncode != 0 or not result.stdout.strip():
            return None
        try:
            raw_state = json.loads(result.stdout)
        except json.JSONDecodeError:
            return None
        state = {
            "captured_at": utc_now(),
            "container": self.container,
            "status": raw_state.get("Status"),
            "running": raw_state.get("Running"),
            "exit_code": raw_state.get("ExitCode"),
            "oom_killed": raw_state.get("OOMKilled"),
            "error": raw_state.get("Error") or "",
            "finished_at": raw_state.get("FinishedAt") or "",
        }
        write_json(self.evidence / f"{label}-container-state.json", state)
        return state

    def claim_checkpoint(self, name: str) -> bool:
        with self._checkpoint_state["lock"]:
            if name in self._checkpoint_state["claimed"]:
                return False
            self._checkpoint_state["claimed"].add(name)
            return True

    def resource_telemetry(self, label: str) -> dict[str, Any]:
        disk = os.statvfs(self.evidence)
        host_rss_kb = 0
        for line in Path("/proc/self/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                host_rss_kb = int(line.split()[1])
                break
        telemetry: dict[str, Any] = {
            "captured_at": utc_now(),
            "host": {
                "runner_rss_kb": host_rss_kb,
                "runner_fd_count": len(list(Path("/proc/self/fd").iterdir())),
                "evidence_bytes": sum(
                    path.stat().st_size
                    for path in self.evidence.rglob("*")
                    if path.is_file()
                ),
                "filesystem_free_bytes": disk.f_bavail * disk.f_frsize,
            },
        }
        stats = self.docker(
            "stats",
            "--no-stream",
            "--format",
            "{{json .}}",
            self.container,
            check=False,
        )
        if stats.returncode == 0 and stats.stdout.strip():
            telemetry["docker_stats"] = json.loads(stats.stdout)
        process = self.docker(
            "exec",
            self.container,
            "bash",
            "-lc",
            "set -euo pipefail; "
            "rss_kb=$(awk '/^VmRSS:/{print $2}' /proc/1/status); "
            "fd_count=$(find /proc/1/fd -maxdepth 1 -type l | wc -l); "
            'printf \'{"rss_kb":%s,"fd_count":%s,"state_files":[\' '
            '"${rss_kb:-0}" "$fd_count"; '
            "first=1; for path in /var/lib/holon/state/runtime.sqlite*; do "
            '[ -e "$path" ] || continue; '
            'size=$(stat -c %s "$path"); '
            'name=$(basename "$path"); '
            "[ $first -eq 1 ] || printf ','; first=0; "
            'printf \'{"name":"%s","bytes":%s}\' "$name" "$size"; '
            "done; printf ']}'",
            check=False,
            timeout=15,
        )
        if process.returncode == 0 and process.stdout.strip():
            telemetry["container_process"] = json.loads(process.stdout)
        else:
            telemetry["container_process_error"] = (
                process.stdout + process.stderr
            ).strip()
        write_json(self.evidence / f"{label}-telemetry.json", telemetry)
        return telemetry

    def chown_volume_to_host(self, volume: str | None = None) -> None:
        """Re-own a fresh named volume (seeded uid 10001) to the host user.

        L1: daemon and debug containers run as the host uid, so the volume
        root must belong to that uid before any non-root container writes.
        A one-shot root container performs the chown, mirroring the root
        repair precedent in ``remove_evidence_tree()``.

        Issue #5916: ``chown -R`` walks a populated volume inode by inode and
        can outrun the 30s control budget on a cold runner, so the fixup gets
        its own longer budget plus one bounded retry. An exhausted retry
        still fails the case with both attempts' errors preserved.
        """
        target_volume = volume or self.volume
        errors: list[BaseException] = []
        for attempt in range(1, CHOWN_VOLUME_RETRY_MAX_ATTEMPTS + 1):
            try:
                self.docker(
                    "run",
                    "--rm",
                    "--user",
                    "0:0",
                    "--volume",
                    f"{target_volume}:/var/lib/holon",
                    "--entrypoint",
                    "sh",
                    self.image,
                    "-c",
                    f"chown -R {host_user_spec()} /var/lib/holon",
                    timeout=CHOWN_VOLUME_TIMEOUT_SECONDS,
                )
                return
            except (
                subprocess.CalledProcessError,
                subprocess.TimeoutExpired,
                OSError,
            ) as error:
                errors.append(error)
                if attempt < CHOWN_VOLUME_RETRY_MAX_ATTEMPTS:
                    print(
                        f"RETRY {self.case_id}: volume chown fixup attempt "
                        f"{attempt} failed "
                        f"({_docker_failure_detail(error)}), retrying",
                        file=sys.stderr,
                    )
        # Both fixup attempts count toward the control-plane circuit breaker
        # (threshold 2), so an exhausted retry leaves it open and would make
        # the case's ``finally`` cleanup crash instead of recording the
        # failure. Clear the counts this fixup itself added and fail through
        # the normal case path.
        with self._docker_health["lock"]:
            self._docker_health["consecutive_failures"] = 0
            self._docker_health["open"] = False
            self._docker_health["last_error"] = None
        raise RuntimeError(
            f"volume chown fixup failed for {target_volume} after "
            f"{CHOWN_VOLUME_RETRY_MAX_ATTEMPTS} attempts: "
            + "; ".join(
                f"attempt {index}: {_docker_failure_detail(error)}"
                for index, error in enumerate(errors, start=1)
            )
        ) from errors[-1]

    def audit_bind_mount_ownership(self) -> list[str]:
        """L2: bind-mount trees must hold only host-uid entries after a case."""
        uid, _ = host_uid_gid()
        offenders: list[str] = []
        for tree in (self.evidence, self.workspace_parent):
            if not tree.exists():
                continue
            result = run(
                ["find", str(tree), "!", "-uid", str(uid)],
                check=False,
                timeout=DOCKER_CONTROL_TIMEOUT_SECONDS,
            )
            if result.stdout.strip():
                offenders.extend(result.stdout.strip().splitlines())
        return offenders

    def offline_debug(
        self, label: str, *args: str, expect_success: bool = True
    ) -> dict[str, Any]:
        self.docker("volume", "create", self.volume)
        self.chown_volume_to_host()
        command = [
            "run",
            "--rm",
            *host_user_args(),
            "--volume",
            f"{self.volume}:/var/lib/holon",
            "--volume",
            f"{self.evidence}:/acceptance-evidence:ro",
        ]
        for name, value in sorted(self.runtime_env.items()):
            command.extend(["--env", f"{name}={value}"])
        command.extend([self.image, "debug", *args, "--json"])
        result = self.docker(*command, check=False)
        (self.evidence / f"{label}-stdout.json").write_text(result.stdout)
        (self.evidence / f"{label}-stderr.log").write_text(result.stderr)
        if not expect_success:
            require(
                result.returncode != 0,
                f"offline debug command unexpectedly succeeded for {label}",
            )
            return {
                "returncode": result.returncode,
                "stderr": result.stderr.strip(),
            }
        require(
            result.returncode == 0,
            f"offline debug command failed for {label}: {result.stderr.strip()}",
        )
        value = json.loads(result.stdout)
        write_json(self.evidence / f"{label}.json", value)
        return value

    def seed_scheduler_restart_fixture(
        self,
        label: str,
        *,
        agent: str,
        checkpoint: str,
        stage: str = "prepare",
        objective: str,
    ) -> dict[str, Any]:
        return self.offline_debug(
            label,
            "scheduler-restart-fixture",
            "--agent",
            agent,
            "--checkpoint",
            checkpoint,
            "--stage",
            stage,
            "--objective",
            objective,
        )

    def seed_scheduler_recovery_fixture(
        self,
        label: str,
        *,
        agent: str,
        objective: str,
    ) -> dict[str, Any]:
        return self.offline_debug(
            label,
            "scheduler-recovery-fixture",
            "--agent",
            agent,
            "--objective",
            objective,
        )

    def initialize_workspace(self) -> None:
        self.workspace_parent.mkdir(parents=True, exist_ok=True)
        self.workspace_parent.chmod(0o777)
        self.docker(
            "run",
            "--rm",
            # L1: the git-init fixture writes the host bind mount, so it runs
            # as the host uid/gid instead of the image's uid 10001.
            *host_user_args(),
            "--volume",
            f"{self.workspace_parent}:/acceptance",
            "--entrypoint",
            "bash",
            self.image,
            "-lc",
            "set -euo pipefail; "
            "mkdir -p /acceptance/repo; cd /acceptance/repo; "
            "git init -b main; "
            "git config user.email holon-live@example.invalid; "
            "git config user.name 'Holon Live Acceptance'; "
            "printf 'holon live acceptance\\n' > README.md; "
            "git add README.md; git commit -m 'acceptance fixture'",
        )

    def ensure_stub_provider(self) -> None:
        """Run the deterministic provider stub for a stub-provider case.

        A missing stub container is launched fresh, which is what gives a
        bounded retry a new transcript. An existing stub is reused only while
        it still runs, because a stub process cannot replay a consumed
        transcript.
        """
        require(
            bool(self.stub_scenario), "stub provider mode requires stub_scenario"
        )
        stub_state = self.docker(
            "inspect",
            "--format",
            "{{.State.Running}}",
            self.stub_container,
            check=False,
        )
        if stub_state.returncode != 0:
            self.docker(
                "run",
                "--detach",
                "--name",
                self.stub_container,
                # L1: the stub writes transcript files into the host-mounted
                # evidence tree, so it runs as the host uid/gid.
                *host_user_args(),
                "--network",
                self.network,
                "--network-alias",
                "provider-stub",
                "--volume",
                f"{self.evidence}:/data",
                OPENAI_STUB_IMAGE,
                "--scenario",
                self.stub_scenario,
            )
        else:
            require(
                stub_state.stdout.strip() == "true",
                "deterministic provider stub stopped during case restart",
            )
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            ready = self.docker(
                "exec",
                self.stub_container,
                "python",
                "-c",
                "import urllib.request;"
                "urllib.request.urlopen('http://127.0.0.1:8080/healthz')",
                check=False,
            )
            if ready.returncode == 0:
                break
            time.sleep(0.2)
        else:
            raise TimeoutError("deterministic provider stub did not become ready")
        self.model = "openai/gpt-5.4"
        self.runtime_env["HOLON_OPENAI_BASE_URL"] = (
            self.stub_provider_base_url or "http://provider-stub:8080/v1"
        )
        self.runtime_env["OPENAI_API_KEY"] = "deterministic-test-key"

    def start(self, *, wait_idle: bool = True) -> None:
        self.docker("volume", "create", self.volume)
        self.chown_volume_to_host()
        if self.docker("network", "inspect", self.network, check=False).returncode != 0:
            self.docker("network", "create", self.network)
        if self.provider_mode == "stub":
            self.ensure_stub_provider()
        if (
            self.runtime_config or self.model_runtime_override
        ) and not self._model_runtime_override_seeded:
            config = merged_runtime_config(
                self.runtime_config,
                self.model,
                self.model_runtime_override,
            )
            self.docker(
                "run",
                "--rm",
                # L1: writes config.json into the (chowned) volume as the
                # host user so the daemon can rewrite it later.
                *host_user_args(),
                "--volume",
                f"{self.volume}:/var/lib/holon",
                "--entrypoint",
                "bash",
                self.image,
                "-lc",
                "set -euo pipefail; umask 077; "
                "printf '%s' \"$1\" > /var/lib/holon/config.json",
                "bash",
                json.dumps(config, separators=(",", ":")),
            )
            self._model_runtime_override_seeded = True
        args = [
            "run",
            "--detach",
            # L1: the daemon writes the host bind mount at /acceptance and
            # the named volume; run it as the host uid/gid so the host daemon
            # can later delete agents created by e2e without sudo.
            *host_user_args(),
            "--name",
            self.container,
            "--network",
            self.network,
            "--env",
            f"HOLON_CONTROL_TOKEN={self.token}",
            "--env",
            f"HOLON_MODEL={self.model}",
            "--env",
            "HOLON_DISABLE_PROVIDER_FALLBACK="
            + str(self.disable_provider_fallback).lower(),
            "--publish",
            "127.0.0.1::7878",
            "--volume",
            f"{self.volume}:/var/lib/holon",
            "--volume",
            f"{self.workspace_parent}:/acceptance",
        ]
        if self.model_fallbacks:
            args.extend(
                [
                    "--env",
                    "HOLON_MODEL_FALLBACKS="
                    + json.dumps(self.model_fallbacks, separators=(",", ":")),
                ]
            )
        deliver_credentials = self.credential_delivery == "env"
        if deliver_credentials:
            for name in self.credential_envs:
                args.extend(["--env", name])
        for name, value in sorted(self.runtime_env.items()):
            args.extend(["--env", f"{name}={value}"])
        if deliver_credentials and self.env_file is not None:
            args.extend(["--env-file", str(self.env_file)])
        args.append(self.image)
        self.docker(*args)

        port = ""
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and not port:
            result = self.docker("port", self.container, "7878/tcp", check=False)
            if result.returncode == 0:
                lines = result.stdout.strip().splitlines()
                if lines:
                    port = lines[0].rsplit(":", 1)[-1]
            if not port:
                state = self.docker(
                    "inspect",
                    "--format",
                    "{{.State.Running}}",
                    self.container,
                    check=False,
                )
                if state.returncode == 0 and state.stdout.strip() == "false":
                    logs = self.docker("logs", self.container, check=False)
                    detail = (logs.stdout + logs.stderr).strip()
                    raise AssertionError(
                        "Holon container exited before publishing its port"
                        + (f": {detail}" if detail else "")
                    )
                time.sleep(0.25)
        require(bool(port), "failed to resolve the container's published port")
        self.base_url = f"http://127.0.0.1:{port}"
        self.wait_readiness()
        self.wait_startup_gate()
        self.ensure_bootstrap_agent()
        if wait_idle:
            self.wait_agent_idle()

    def stop(self) -> None:
        shutdown_error = ""
        if self.base_url:
            try:
                self.request("POST", "/api/control/runtime/shutdown", {})
            except Exception as error:
                shutdown_error = str(error)

        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            state = self.docker(
                "inspect",
                "--format",
                "{{.State.Running}}",
                self.container,
                check=False,
            )
            if state.returncode != 0 or state.stdout.strip() == "false":
                break
            time.sleep(0.25)

        state = self.docker(
            "inspect",
            "--format",
            "{{.State.Running}}",
            self.container,
            check=False,
        )
        require(
            state.returncode != 0 or state.stdout.strip() == "false",
            "Holon container did not stop after the graceful shutdown request"
            + (f": {shutdown_error}" if shutdown_error else ""),
        )
        self.capture_logs()
        self.docker("rm", "-f", self.container, check=False)
        self.base_url = ""

    def reset_for_retry(self, attempt: int) -> None:
        """Tear down a failed attempt and prepare a clean retry attempt.

        Evidence from the previous attempt is archived under ``attempt-<n>`` so
        a bounded retry keeps both attempts visible instead of overwriting the
        first one. Runtime resources are removed so the retried attempt starts
        from a fresh daemon, volume, and workspace.
        """
        try:
            self.capture_logs()
        except Exception:
            pass
        self.docker("rm", "-f", self.container, check=False)
        self.base_url = ""
        if self.provider_mode == "stub":
            # A stub process keeps one monotonic transcript phase, so reusing an
            # exhausted stub would answer the retried attempt with 409 instead
            # of letting the scenario run again. Remove it before archiving so
            # it cannot write further evidence into the archived attempt;
            # ``start()`` launches a fresh stub when the name is gone.
            self.docker("rm", "-f", self.stub_container, check=False)
        archive_attempt_evidence(self.evidence, attempt - 1)
        require(
            not self.workspace_parent.exists(),
            f"retry workspace was not isolated: {self.workspace_parent}",
        )
        self.docker("volume", "rm", self.volume, check=False)
        self.docker("network", "rm", self.network, check=False)
        self.agent_id = ""
        self._prompt_scopes = {}
        self._tolerated_storage_busy = {}
        self.log_index = 0
        self._model_runtime_override_seeded = False

    def restart(self, *, wait_idle: bool = True) -> None:
        self.stop()
        self.start(wait_idle=wait_idle)

    def crash(self) -> None:
        # Kill the container directly with SIGKILL.  This avoids the
        # SIGSTOP/SIGKILL race where the daemon could detect child-process
        # death and record a terminal TaskResult before being stopped.
        crash = self.docker(
            "kill",
            "--signal",
            "KILL",
            self.container,
            check=False,
            timeout=DOCKER_CONTROL_TIMEOUT_SECONDS,
        )
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            state = self.docker(
                "inspect",
                "--format",
                "{{.State.Running}}",
                self.container,
                check=False,
            )
            if state.returncode != 0 or state.stdout.strip() == "false":
                break
            time.sleep(0.25)
        require(
            state.returncode != 0 or state.stdout.strip() == "false",
            "Holon container did not stop after Docker SIGKILL: "
            + (crash.stderr or crash.stdout).strip(),
        )
        self.capture_logs()
        self.docker("rm", "-f", self.container, check=False)
        # Clean up stale daemon state files (socket, pid, metadata) left
        # behind by SIGKILL.  Without this, the replacement container's
        # PID 1 matches the dead daemon's recorded PID, causing probe_runtime
        # to falsely report "runtime is already running".
        self.docker(
            "run",
            "--rm",
            # Root one-shot maintenance container: the volume is host-owned
            # after the L1 chown, so removing stale daemon state needs root.
            "--user",
            "0:0",
            "--volume",
            f"{self.volume}:/var/lib/holon",
            "--entrypoint",
            "bash",
            self.image,
            "-c",
            "rm -rf /var/lib/holon/run",
            check=False,
        )
        self.base_url = ""

    def crash_restart(self, *, wait_idle: bool = True) -> None:
        self.crash()
        self.start(wait_idle=wait_idle)

    def restart_with_image(self, image: str, *, wait_idle: bool = True) -> None:
        self.stop()
        self.image = image
        self.start(wait_idle=wait_idle)

    def reset_callback(self, label: str) -> dict[str, Any]:
        value = self.request(
            "POST",
            self.agent_path("reset-callback", control=True),
        )
        write_json(self.evidence / f"{label}.json", value)
        return value

    def fire_callback(
        self, label: str, trigger_url: str, body: dict[str, Any]
    ) -> dict[str, Any]:
        path = urllib.parse.urlparse(trigger_url).path
        require(path.startswith("/api/callbacks/wake/"), "unexpected callback path")
        value = self.request(
            "POST",
            path,
            body,
            expected_status=202,
            authenticated=False,
        )
        write_json(self.evidence / f"{label}.json", value)
        return value

    def cleanup(self) -> dict[str, Any]:
        if self.keep:
            print(
                f"Keeping container resources for {self.case_id}: "
                f"container={self.container} volume={self.volume} network={self.network}",
                file=sys.stderr,
            )
            return {"status": "retained", "errors": []}
        errors: list[str] = []
        self.docker("rm", "-f", self.container, check=False)
        if self.provider_mode == "stub":
            self.docker("rm", "-f", self.stub_container, check=False)
        self.docker("volume", "rm", self.volume, check=False)
        self.docker("network", "rm", self.network, check=False)
        residuals = [
            (
                "container",
                self.container,
                self.docker("inspect", self.container, check=False),
            ),
            (
                "volume",
                self.volume,
                self.docker("volume", "inspect", self.volume, check=False),
            ),
            (
                "network",
                self.network,
                self.docker("network", "inspect", self.network, check=False),
            ),
        ]
        if self.provider_mode == "stub":
            residuals.append(
                (
                    "container",
                    self.stub_container,
                    self.docker("inspect", self.stub_container, check=False),
                )
            )
        for kind, name, result in residuals:
            if result.returncode == 0:
                errors.append(f"{kind} still exists after cleanup: {name}")
        # L2: ownership audit runs on both normal and interrupted endings
        # because ``cleanup()`` is invoked from a ``finally`` block; any
        # non-host-uid entry in a bind-mount tree fails the case so the run
        # cannot silently leave files the host daemon cannot delete.
        ownership_offenders = self.audit_bind_mount_ownership()
        if ownership_offenders:
            shown = "; ".join(ownership_offenders[:20])
            if len(ownership_offenders) > 20:
                shown += f"; (+{len(ownership_offenders) - 20} more)"
            errors.append(
                "bind mount ownership audit found non-host-uid entries: " + shown
            )
        return {"status": "fail" if errors else "completed", "errors": errors}

    def assert_stub_complete(self) -> None:
        if self.provider_mode != "stub":
            return
        result = self.docker(
            "exec",
            self.stub_container,
            "python",
            "-c",
            "import json,urllib.request;"
            "print(json.dumps(json.load(urllib.request.urlopen('http://127.0.0.1:8080/status'))))",
        )
        status = json.loads(result.stdout)
        write_json(self.evidence / "stub-status.json", status)
        require(
            status.get("complete") is True,
            f"stub transcript was not fully consumed: {status}",
        )
        require(
            status.get("extra_requests") == 0,
            f"stub received requests after transcript exhaustion: {status}",
        )

    def capture_logs(self) -> None:
        result = self.docker("logs", self.container, check=False)
        self.log_index += 1
        path = self.evidence / f"container-{self.log_index}.log"
        path.write_text(redact_evidence(result.stdout + result.stderr))

    def request(
        self,
        method: str,
        path: str,
        body: Any | None = None,
        *,
        expected_status: int | tuple[int, ...] = 200,
        authenticated: bool = True,
        startup_probe_deadline: float | None = None,
    ) -> Any:
        data = None
        headers = {"Accept": "application/json"}
        if authenticated:
            headers["Authorization"] = f"Bearer {self.token}"
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        retry_deadline = time.monotonic() + min(self.timeout_seconds, 30)
        if startup_probe_deadline is not None:
            retry_deadline = min(retry_deadline, startup_probe_deadline)
        while True:
            timeout = 30
            if startup_probe_deadline is not None:
                timeout = min(30, startup_probe_deadline - time.monotonic())
                if timeout <= 0:
                    raise TimeoutError("startup state probe deadline expired")
            request = urllib.request.Request(
                f"{self.base_url}{path}",
                data=data,
                headers=headers,
                method=method,
            )
            try:
                with urllib.request.urlopen(request, timeout=timeout) as response:
                    status = response.status
                    payload = response.read()
                    response_headers = response.headers
                self.last_request_error = None
            except urllib.error.HTTPError as error:
                status = error.code
                payload = error.read()
                response_headers = error.headers
                self.last_request_error = None
            except (urllib.error.URLError, http.client.HTTPException, OSError) as error:
                self.last_request_error = {
                    "recorded_at": utc_now(),
                    "method": method,
                    "path": path,
                    "error_type": type(error).__name__,
                    "error": str(error),
                }
                try:
                    self.check_docker_health("request-failure")
                except Exception:
                    pass
                try:
                    self.inspect_container_state("request-failure")
                except Exception:
                    pass
                raise
            if status not in (429, 503) or time.monotonic() >= retry_deadline:
                break
            try:
                error_body = json.loads(payload)
            except json.JSONDecodeError:
                break
            retryable_projection = (
                status == 429 and error_body.get("code") == "projection_busy"
            )
            retryable_observer = (
                method == "GET"
                and status == 503
                and error_body.get("code")
                in (
                    "runtime_db_busy",
                    "projection_stale_unhandled",
                    "agent_reconciliation_pending",
                )
            )
            if error_body.get("retryable") is not True or not (
                retryable_projection or retryable_observer
            ):
                break
            retry_after = response_headers.get("Retry-After", "1")
            try:
                retry_delay = max(0.05, float(retry_after))
            except ValueError:
                retry_delay = 1.0
            time.sleep(min(retry_delay, max(0.0, retry_deadline - time.monotonic())))
            if (
                startup_probe_deadline is not None
                and time.monotonic() >= startup_probe_deadline
            ):
                break
        expected_statuses = (
            (expected_status,) if isinstance(expected_status, int) else expected_status
        )
        if status not in expected_statuses:
            detail = payload.decode(errors="replace")
            if startup_probe_deadline is not None and method == "GET" and status == 503:
                try:
                    error_body = json.loads(detail)
                except json.JSONDecodeError:
                    error_body = None
                if (
                    isinstance(error_body, dict)
                    and error_body.get("code") == "service_unavailable"
                    and error_body.get("error")
                    == "daemon startup is in progress; business routes become available once startup completes"
                ):
                    raise StartupGateClosed(detail)
            raise AssertionError(
                f"{method} {path} returned {status}, expected {expected_statuses}: {detail}"
            )
        if not payload.strip():
            return None
        return json.loads(payload)

    def agent_path(self, suffix: str, *, control: bool = False) -> str:
        require(bool(self.agent_id), "default agent id is unavailable")
        agent_id = urllib.parse.quote(self.agent_id, safe="")
        prefix = "/api/control/agents" if control else "/api/agents"
        return f"{prefix}/{agent_id}/{suffix}"

    def ensure_bootstrap_agent(self) -> None:
        if not self.bootstrap_agent_id:
            return
        agent_id = urllib.parse.quote(self.bootstrap_agent_id, safe="")
        self.agent_id = self.bootstrap_agent_id
        state_path = f"/api/agents/{agent_id}/state"
        try:
            self.request("GET", state_path)
            self.agent_id = self.bootstrap_agent_id
            return
        except AssertionError as error:
            if f"GET {state_path} returned 404" not in str(error):
                raise
        self.request(
            "POST", f"/api/control/agents/{agent_id}/create", {}, expected_status=(200, 202)
        )
        deadline = time.monotonic() + min(self.timeout_seconds, 30)
        while True:
            try:
                self.request("GET", state_path)
                break
            except AssertionError as error:
                if f"GET {state_path} returned 404" not in str(error):
                    raise
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.25)
        self.wait_default_bootstrap_turn_settled()

    def _bootstrap_parked_provider_failure(
        self, state: dict[str, Any], *, remaining_seconds: float
    ) -> dict[str, Any] | None:
        agent = state["agent"]["agent"]
        session = state.get("session") or {}
        last_turn = agent.get("last_turn_terminal") or session.get("last_turn")
        if not isinstance(last_turn, dict):
            return None
        terminal_kind = last_turn.get("kind")
        if terminal_kind not in BOOTSTRAP_DEFERRED_TERMINAL_KINDS:
            return None
        deferred_turn_id = last_turn.get("turn_id")
        if not isinstance(deferred_turn_id, str) or not deferred_turn_id:
            return None
        try:
            events_page = self.request(
                "GET", self.agent_path("events?limit=200&order=desc")
            )
        except Exception:
            return None
        events = events_page.get("events") if isinstance(events_page, dict) else None
        if not isinstance(events, list):
            return None

        chronological = [
            event for event in reversed(events) if isinstance(event, dict)
        ]
        # Prove that deferred_turn_id belongs to the bootstrap message lineage
        # and identify the exact recovery message_id committed for it.
        bootstrap_message_ids: set[str] = set()
        bootstrap_turn_ids: set[str] = set()
        recovery_by_turn: dict[str, tuple[int, str]] = {}
        for idx, event in enumerate(chronological):
            event_type = event.get("type")
            payload = event.get("payload") or {}
            if event_type == "turn_started":
                turn_id = payload.get("turn_id")
                message_id = payload.get("message_id")
                if isinstance(turn_id, str) and turn_id and isinstance(message_id, str):
                    if (
                        _is_bootstrap_message_id(message_id, self.agent_id)
                        or message_id in bootstrap_message_ids
                    ):
                        bootstrap_turn_ids.add(turn_id)
            elif event_type == "turn_terminal":
                turn_id = payload.get("turn_id")
                kind = payload.get("kind")
                if (
                    isinstance(turn_id, str)
                    and turn_id
                    and kind in BOOTSTRAP_DEFERRED_TERMINAL_KINDS
                ):
                    matched_recovery = _same_commit_recovery_enqueued(
                        chronological,
                        idx,
                        turn_id=turn_id,
                        terminal_kind=kind,
                        agent_id=self.agent_id,
                    )
                    if matched_recovery is not None:
                        recovery_by_turn[turn_id] = matched_recovery
                        if turn_id in bootstrap_turn_ids:
                            bootstrap_message_ids.add(matched_recovery[1])

        if deferred_turn_id not in bootstrap_turn_ids:
            return None
        matched_recovery = recovery_by_turn.get(deferred_turn_id)
        if matched_recovery is None:
            return None
        recovery_index, recovery_message_id = matched_recovery

        parked_event: dict[str, Any] | None = None
        for event in chronological[recovery_index + 1 :]:
            event_type = event.get("type")
            payload = event.get("payload") or {}
            if event_type == "provider_queue_parked":
                if (
                    payload.get("message_id") == recovery_message_id
                    and payload.get("agent_id") in (None, self.agent_id)
                ):
                    parked_event = event
            elif event_type in {"turn_started", "queue_entry_settled"}:
                if payload.get("message_id") == recovery_message_id:
                    parked_event = None

        if parked_event is None:
            return None

        attempt_failed_event: dict[str, Any] | None = None
        for event in reversed(chronological[:recovery_index]):
            if event.get("type") != "provider_attempt_failed":
                continue
            payload = event.get("payload") or {}
            if payload.get("turn_id") == deferred_turn_id:
                attempt_failed_event = event
                break

        park_payload = parked_event.get("payload") or {}
        reason = park_payload.get("reason")
        untried_candidates = bool(park_payload.get("untried_candidates"))
        not_before_raw = park_payload.get("not_before")
        cooldown_remaining: float | None = None

        if reason == "recovery_budget_exhausted":
            pass
        elif reason == "chain_cooling" and not untried_candidates:
            if not isinstance(not_before_raw, str) or not not_before_raw.strip():
                return None
            try:
                not_before_dt = rfc3339_seconds(not_before_raw)
            except ValueError:
                return None
            cooldown_remaining = (
                not_before_dt - datetime.now(timezone.utc)
            ).total_seconds()
            if cooldown_remaining <= max(remaining_seconds, 0.0):
                return None
        else:
            return None

        attempt_payload = (
            (attempt_failed_event.get("payload") or {})
            if attempt_failed_event is not None
            else {}
        )
        transport = attempt_payload.get("transport_diagnostics") or {}
        provider_failure_kind = attempt_payload.get("failure_kind")
        http_status = transport.get("status")
        detail_parts = [
            f"turn_id={deferred_turn_id}",
            f"recovery_message_id={recovery_message_id}",
            f"terminal_kind={terminal_kind}",
            f"park_reason={reason}",
        ]
        if provider_failure_kind:
            detail_parts.append(f"failure_kind={provider_failure_kind}")
        if http_status is not None:
            detail_parts.append(f"status={http_status}")
        if not_before_raw:
            detail_parts.append(f"not_before={not_before_raw}")
        if cooldown_remaining is not None:
            detail_parts.append(
                f"cooldown_remaining={cooldown_remaining:.0f}s > "
                f"settle_remaining={max(remaining_seconds, 0.0):.0f}s"
            )
        last_message = last_turn.get("last_assistant_message")
        compact_message = (
            " ".join(last_message.split())
            if isinstance(last_message, str) and last_message.strip()
            else ""
        )
        if len(compact_message) > 500:
            compact_message = compact_message[:497] + "..."
        message = (
            f"default bootstrap turn for agent {self.agent_id} parked on "
            f"provider failure ({', '.join(detail_parts)})"
        )
        if compact_message:
            message = f"{message}: {compact_message}"
        return {
            "agent_id": self.agent_id,
            "turn_id": deferred_turn_id,
            "recovery_message_id": recovery_message_id,
            "terminal_kind": terminal_kind,
            "park_reason": reason,
            "untried_candidates": untried_candidates,
            "not_before": not_before_raw,
            "cooldown_remaining_seconds": (
                round(cooldown_remaining, 3)
                if cooldown_remaining is not None
                else None
            ),
            "settle_remaining_seconds": round(max(remaining_seconds, 0.0), 3),
            "provider_failure_kind": provider_failure_kind,
            "http_status": http_status,
            "parked_event": parked_event,
            "provider_attempt_failed_event": attempt_failed_event,
            "message": message,
        }

    def wait_default_bootstrap_turn_settled(
        self, *, settle_timeout: float | None = None, missing_grace: float = 10.0
    ) -> None:
        """Wait until the default bootstrap initialization turn settles.

        Agents created without an ``initial_message`` run one runtime-owned
        bootstrap initialization turn before ordinary traffic (#2795/#3685).
        An operator prompt sent while that turn is in flight is admitted as
        an interjection into it and never starts its own turn, so scenario
        prompts time out waiting for ``turn_started`` (#3687). Wait until the
        fresh agent completed its first turn and is idle again before the
        caller sends the first prompt. Runtimes that never schedule the
        default bootstrap turn (pre-#3685 images in upgrade cases, or a
        provider-less first-run node) stay idle at ``turn_index`` 0; return
        after a short grace window so those flows keep working.
        """
        timeout = (
            settle_timeout
            if settle_timeout is not None
            else min(float(self.timeout_seconds), 300.0)
        )
        deadline = time.monotonic() + timeout
        idle_since: float | None = None
        last_state: dict[str, Any] | None = None
        while time.monotonic() < deadline:
            last_state = self.request("GET", self.agent_path("state"))
            agent = last_state["agent"]["agent"]
            pending_count = int(last_state["session"]["pending_count"])
            at_rest = (
                agent["status"] in TERMINAL_STATUSES
                and agent.get("current_run_id") is None
            )
            idle = at_rest and pending_count == 0
            if idle:
                if idle_since is None:
                    idle_since = time.monotonic()
                if int(agent["turn_index"]) >= 1:
                    return
                if time.monotonic() - idle_since >= missing_grace:
                    write_json(
                        self.evidence / "bootstrap-settle-skipped.json",
                        {
                            "agent_id": self.agent_id,
                            "turn_index": int(agent["turn_index"]),
                            "idle_seconds": round(
                                time.monotonic() - idle_since, 3
                            ),
                            "reason": "no default bootstrap turn was scheduled",
                        },
                    )
                    return
            else:
                idle_since = None
                if (
                    at_rest
                    and pending_count > 0
                    and int(agent["turn_index"]) >= 1
                ):
                    parked_failure = self._bootstrap_parked_provider_failure(
                        last_state,
                        remaining_seconds=deadline - time.monotonic(),
                    )
                    if parked_failure is not None:
                        write_json(
                            self.evidence / "bootstrap-settle-failed-state.json",
                            {
                                "state": last_state,
                                **parked_failure,
                            },
                        )
                        self.capture_logs()
                        raise BootstrapProviderFailure(
                            parked_failure["message"]
                        )
            time.sleep(1)
        write_json(self.evidence / "bootstrap-settle-timeout-state.json", last_state)
        self.capture_logs()
        summary = _format_bootstrap_state_summary(last_state)
        detail = f" ({summary})" if summary else ""
        raise TimeoutError(
            f"default bootstrap turn did not settle for agent {self.agent_id} "
            f"within {timeout:.0f}s{detail}"
        )

    def wait_readiness(self) -> None:
        deadline = time.monotonic() + 90
        last_error = ""
        while time.monotonic() < deadline:
            running = self.docker(
                "inspect",
                "--format",
                "{{.State.Running}}",
                self.container,
                check=False,
            )
            require(
                running.returncode == 0 and running.stdout.strip() == "true",
                f"container exited before readiness; see {self.evidence}",
            )
            try:
                readiness = self.request("GET", "/api/control/runtime/readiness")
                agent_id = readiness["startup_surface"]["default_agent_id"]
                require(
                    isinstance(agent_id, str) and agent_id,
                    f"readiness response omitted default_agent_id: {readiness}",
                )
                self.agent_id = agent_id
                return
            except Exception as error:  # readiness is intentionally polled
                last_error = str(error)
                time.sleep(1)
        self.capture_logs()
        raise TimeoutError(f"Holon did not become ready: {last_error}")

    def wait_startup_gate(self) -> None:
        # Readiness is served before the business router is installed.
        path = self.agent_path("state")
        # A fresh volume may not have a default agent yet. A 404 proves that the
        # router is serving; leave creation to ensure_bootstrap_agent().
        expected_status = (200, 404) if self.bootstrap_agent_id else 200
        deadline = time.monotonic() + 90
        last_response = ""
        while time.monotonic() < deadline:
            running = self.docker(
                "inspect", "--format", "{{.State.Running}}", self.container, check=False
            )
            require(
                running.returncode == 0 and running.stdout.strip() == "true",
                f"container exited before the startup gate opened; see {self.evidence}",
            )
            try:
                self.request(
                    "GET",
                    path,
                    expected_status=expected_status,
                    startup_probe_deadline=deadline,
                )
                return
            except StartupGateClosed as error:
                last_response = str(error)
            except TimeoutError:
                if time.monotonic() < deadline:
                    raise
                break
            time.sleep(min(1, max(0.0, deadline - time.monotonic())))

        (self.evidence / "startup-gate-timeout-response.txt").write_text(
            redact_evidence(last_response, [self.token]) + "\n"
        )
        self.capture_logs()
        raise TimeoutError(
            f"Holon startup gate did not open for GET {path} within 90s; "
            "see startup-gate-timeout-response.txt and container logs"
        )

    def wait_agent_idle(self) -> None:
        deadline = time.monotonic() + 90
        last_state: dict[str, Any] | None = None
        while time.monotonic() < deadline:
            last_state = self.request("GET", self.agent_path("state"))
            agent = last_state["agent"]["agent"]
            if (
                agent["status"] in TERMINAL_STATUSES
                and agent.get("current_run_id") is None
                and int(last_state["session"]["pending_count"]) == 0
            ):
                return
            time.sleep(1)
        write_json(self.evidence / "startup-idle-timeout-state.json", last_state)
        self.capture_logs()
        raise TimeoutError("default agent did not become idle after readiness")

    def wait_agent_asleep(self, *, timeout: float = 30) -> None:
        """Wait until the agent reaches the *asleep* status specifically.

        ``wait_agent_idle`` returns for any terminal status (including
        ``awake_idle``), but external wake hints fired while the agent is
        still transitioning from ``awake_idle`` to ``asleep`` can be lost.
        Call this before ``fire_callback`` to close that race window.
        """
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            state = self.request("GET", self.agent_path("state"))
            agent = state["agent"]["agent"]
            if agent["status"] == "asleep":
                return
            time.sleep(0.5)
        raise TimeoutError(f"agent did not reach asleep within {timeout} s")

    def wait_queue_drained(self, *, stable_checks: int = 3) -> None:
        """Wait until the agent is idle *and* the queue stays empty for
        ``stable_checks`` consecutive polls.  This closes the race window
        where ``wait_agent_idle`` returns between a message being enqueued
        and the scheduler claiming it."""
        deadline = time.monotonic() + 90
        consecutive = 0
        while time.monotonic() < deadline:
            state = self.request("GET", self.agent_path("state"))
            agent = state["agent"]["agent"]
            idle = (
                agent["status"] in TERMINAL_STATUSES
                and agent.get("current_run_id") is None
                and int(state["session"]["pending_count"]) == 0
            )
            consecutive = consecutive + 1 if idle else 0
            if consecutive >= stable_checks:
                return
            time.sleep(1)
        raise TimeoutError("queue did not drain within 90 s")

    def state(self, label: str) -> dict[str, Any]:
        value = self.request("GET", self.agent_path("state"))
        write_json(self.evidence / f"{label}-state.json", value)
        return value

    def work_items(self, label: str) -> list[dict[str, Any]]:
        value = self.request("GET", self.agent_path("work-items?limit=50"))
        write_json(self.evidence / f"{label}-work-items.json", value)
        return value

    def wait_work_item(
        self,
        *,
        objective_marker: str,
        expected_state: str,
        label: str,
    ) -> dict[str, Any]:
        deadline = time.monotonic() + self.timeout_seconds
        matches: list[dict[str, Any]] = []
        while time.monotonic() < deadline:
            items = self.request("GET", self.agent_path("work-items?limit=50"))
            matches = [
                item for item in items if objective_marker in item.get("objective", "")
            ]
            if len(matches) > 1:
                write_json(
                    self.evidence / f"{label}-duplicate-work-items.json", matches
                )
                self.capture_context(f"{label}-duplicate")
                raise AssertionError(
                    f"multiple WorkItems matched {objective_marker}: "
                    + ", ".join(item.get("id", "<missing-id>") for item in matches)
                )
            if len(matches) == 1 and matches[0].get("state") == expected_state:
                write_json(self.evidence / f"{label}-work-items.json", items)
                return matches[0]
            time.sleep(1)
        write_json(self.evidence / f"{label}-timeout-work-items.json", matches)
        self.capture_context(f"{label}-timeout")
        raise TimeoutError(
            f"timed out waiting for WorkItem {objective_marker} to reach {expected_state}"
        )

    def wait_work_item_scheduling_state(
        self,
        *,
        objective_marker: str,
        expected_scheduling_state: str,
        label: str,
    ) -> dict[str, Any]:
        deadline = time.monotonic() + self.timeout_seconds
        matches: list[dict[str, Any]] = []
        while time.monotonic() < deadline:
            items = self.request("GET", self.agent_path("work-items?limit=50"))
            matches = [
                item for item in items if objective_marker in item.get("objective", "")
            ]
            if len(matches) > 1:
                write_json(
                    self.evidence / f"{label}-duplicate-work-items.json", matches
                )
                self.capture_context(f"{label}-duplicate")
                raise AssertionError(
                    f"multiple WorkItems matched {objective_marker}: "
                    + ", ".join(item.get("id", "<missing-id>") for item in matches)
                )
            if matches and matches[0].get("state") == "completed":
                write_json(self.evidence / f"{label}-premature-work-items.json", items)
                self.capture_context(f"{label}-premature")
                raise AssertionError(
                    f"WorkItem {objective_marker} completed before reaching "
                    f"{expected_scheduling_state}; the agent likely skipped WaitFor"
                )
            if (
                len(matches) == 1
                and matches[0].get("scheduling_state") == expected_scheduling_state
            ):
                write_json(self.evidence / f"{label}-work-items.json", items)
                return matches[0]
            time.sleep(1)
        write_json(self.evidence / f"{label}-timeout-work-items.json", matches)
        self.capture_context(f"{label}-timeout")
        raise TimeoutError(
            f"timed out waiting for WorkItem {objective_marker} to reach "
            f"{expected_scheduling_state}"
        )

    def brief(self, brief_id: str, label: str) -> dict[str, Any]:
        encoded_id = urllib.parse.quote(brief_id, safe="")
        value = self.request("GET", self.agent_path(f"briefs/{encoded_id}"))
        write_json(self.evidence / f"{label}-brief.json", value)
        return value

    def wait_result_brief_terminal_turn(
        self,
        *,
        brief: dict[str, Any],
        label: str,
    ) -> str:
        source_turn_id = brief.get("turn_id")
        require(
            isinstance(source_turn_id, str) and source_turn_id,
            f"{label} result brief omitted its source turn: {brief}",
        )
        deadline = time.monotonic() + self.timeout_seconds
        while time.monotonic() < deadline:
            terminal_events = [
                event
                for event in self.events(f"{label}-terminal-poll")
                if event.get("type") == "turn_terminal"
                and event.get("payload", {}).get("turn_id") == source_turn_id
            ]
            if terminal_events:
                terminal_kind = terminal_events[-1].get("payload", {}).get("kind")
                require(
                    terminal_kind == "completed",
                    f"{label} source turn ended with {terminal_kind}: "
                    f"{terminal_events[-1].get('payload', {})}",
                )
                return source_turn_id
            time.sleep(1)
        self.capture_context(f"{label}-terminal-timeout")
        raise TimeoutError(
            f"timed out waiting for {label} source turn {source_turn_id} "
            "to reach terminal"
        )

    def events(
        self,
        label: str,
        *,
        after_seq: int | None = None,
        limit: int = CONTEXT_EVENT_LIMIT,
    ) -> list[dict[str, Any]]:
        # The per-page window must not hide later Turns in longer scenarios.
        return self.event_batch(
            label, after_seq=after_seq if after_seq is not None else 0, limit=limit
        )["events"]

    def event_cursor(self) -> int:
        page = self.request("GET", self.agent_path("events?limit=1&order=desc"))
        return int(page.get("cursor_seq") or 0)

    def event_batch(
        self,
        label: str,
        *,
        after_seq: int,
        limit: int = CONTEXT_EVENT_LIMIT,
    ) -> dict[str, Any]:
        events: list[dict[str, Any]] = []
        cursor = after_seq
        newest_seq = after_seq
        while True:
            page = self.request(
                "GET",
                self.agent_path(f"events?limit={limit}&order=asc&after_seq={cursor}"),
            )
            events.extend(page["events"])
            page_newest_seq = page.get("newest_seq")
            if type(page_newest_seq) is int:
                newest_seq = max(newest_seq, page_newest_seq)
            if not page.get("has_newer"):
                break
            next_after_seq = page.get("next_after_seq")
            require(
                type(next_after_seq) is int and next_after_seq > cursor,
                f"event pagination did not advance after {cursor}: {page}",
            )
            cursor = next_after_seq
        batch = {
            "events": events,
            "after_seq": after_seq,
            "newest_seq": newest_seq,
            "resume_after_seq": max(cursor, newest_seq),
        }
        write_json(self.evidence / f"{label}-events.json", batch)
        return batch

    def capture_context(
        self,
        label: str,
        *,
        after_seq: int | None = None,
        include_conversation: bool = True,
    ) -> None:
        if include_conversation:
            write_json(
                self.evidence / f"{label}-briefs.json",
                self.request(
                    "GET",
                    self.agent_path(f"briefs?limit={CONTEXT_BRIEF_LIMIT}"),
                ),
            )
            write_json(
                self.evidence / f"{label}-transcript.json",
                self.request(
                    "GET",
                    self.agent_path(f"transcript?limit={CONTEXT_TRANSCRIPT_LIMIT}"),
                ),
            )
        self.state(label)
        self.work_items(label)
        self.events(label, after_seq=after_seq)

    def prompt(
        self,
        label: str,
        text: str,
        *,
        work_item_id: str | None = None,
    ) -> tuple[int, dict[str, Any]]:
        baseline_event_seq = self.event_cursor()
        before = self.state(f"{label}-before")
        baseline = int(before["agent"]["agent"]["turn_index"])
        body = {"text": text}
        if work_item_id is not None:
            body["work_item_id"] = work_item_id
        response = self.request(
            "POST",
            self.agent_path("prompt", control=True),
            body,
        )
        message_id = response.get("message_id")
        require(
            isinstance(message_id, str) and message_id,
            f"prompt response omitted message_id: {response}",
        )
        write_json(self.evidence / f"{label}-prompt-response.json", response)
        (self.evidence / f"{label}-prompt.txt").write_text(text + "\n")

        deadline = time.monotonic() + self.timeout_seconds
        last_state = before
        baseline_failure_at = (
            before["agent"]["agent"].get("last_runtime_failure") or {}
        ).get("occurred_at")
        target_turn_id: str | None = None
        target_turn_index: int | None = None
        event_poll_cursor = baseline_event_seq
        while time.monotonic() < deadline:
            last_state = self.request("GET", self.agent_path("state"))
            failure = last_state["agent"]["agent"].get("last_runtime_failure")
            if failure and failure.get("occurred_at") != baseline_failure_at:
                write_json(
                    self.evidence / f"{label}-runtime-failure-state.json",
                    last_state,
                )
                raise AssertionError(
                    f"runtime failure occurred while waiting for {label}: "
                    f"{failure.get('summary', 'unknown runtime failure')}"
                )
            page = self.event_batch(
                f"{label}-terminal-poll",
                after_seq=event_poll_cursor,
            )
            phase_events = page["events"]
            event_poll_cursor = int(page["resume_after_seq"])
            for event in phase_events:
                payload = event.get("payload", {})
                if (
                    event.get("type") == "turn_started"
                    and payload.get("message_id") == message_id
                ):
                    target_turn_id = payload.get("turn_id")
                    target_turn_index = int(payload.get("turn_index", 0))
            runtime_failures = [
                event
                for event in phase_events
                if event.get("type") == "runtime_error"
                and (
                    event.get("payload", {}).get("message_id") == message_id
                    or (
                        target_turn_id is not None
                        and event.get("payload", {}).get("turn_id") == target_turn_id
                    )
                )
            ]
            if runtime_failures:
                failure = runtime_failures[-1]["payload"]
                source_chain = failure.get("source_chain") or []
                detail = (
                    source_chain[0]
                    if source_chain
                    else failure.get("error", "unknown runtime failure")
                )
                raise AssertionError(
                    f"runtime failure occurred while waiting for {label}: "
                    f"{failure.get('domain', 'unknown')}: {detail}"
                )
            terminal = next(
                (
                    event
                    for event in phase_events
                    if event.get("type") == "turn_terminal"
                    and target_turn_id is not None
                    and event.get("payload", {}).get("turn_id") == target_turn_id
                ),
                None,
            )
            if terminal is not None:
                terminal_kind = terminal.get("payload", {}).get("kind")
                require(
                    terminal_kind == "completed",
                    f"target turn for {label} ended with {terminal_kind}: "
                    f"{terminal.get('payload', {})}",
                )
                self._prompt_scopes[label] = {
                    "message_id": message_id,
                    "turn_id": target_turn_id,
                    "turn_index": target_turn_index,
                    "terminal_kind": terminal_kind,
                }
                write_json(self.evidence / f"{label}-after-state.json", last_state)
                self.capture_context(
                    label,
                    after_seq=baseline_event_seq,
                    include_conversation=False,
                )
                return baseline, last_state
            time.sleep(1)
        write_json(self.evidence / f"{label}-timeout-state.json", last_state)
        self.capture_logs()
        target_state = (
            "target turn was not observed"
            if target_turn_id is None
            else (
                f"target turn {target_turn_id} started at index "
                f"{target_turn_index} but did not reach terminal"
            )
        )
        raise TimeoutError(
            f"timed out after {self.timeout_seconds}s waiting for phase {label}: "
            f"{target_state}"
        )

    def prompt_scope(self, label: str) -> dict[str, Any]:
        scope = self._prompt_scopes.get(label)
        require(scope is not None, f"prompt scope is unavailable for {label}")
        return scope

    def successful_tool_events(
        self,
        label: str,
        baseline_turn: int,
        *,
        end_turn: int | None = None,
        message_id: str | None = None,
        turn_ids: set[str] | None = None,
        storage_busy_tolerance: StorageBusyTolerance | None = None,
    ) -> list[dict[str, Any]]:
        events = self.events(f"{label}-tool-check")
        turn_indexes = {
            event["payload"].get("turn_id"): int(event["payload"].get("turn_index", 0))
            for event in events
            if event["type"] == "turn_started"
        }
        message_turn_ids = {
            event["payload"].get("turn_id")
            for event in events
            if event["type"] == "turn_started"
            and event["payload"].get("message_id") == message_id
        }
        if message_id is not None:
            require(
                message_turn_ids,
                f"no turn was recorded for message {message_id} in {label}",
            )
        require(
            message_id is None or turn_ids is None,
            "tool assertion accepts message_id or turn_ids, not both",
        )

        def in_scope(event: dict[str, Any]) -> bool:
            payload = event["payload"]
            if message_id is not None:
                return payload.get("turn_id") in message_turn_ids
            if turn_ids is not None:
                return payload.get("turn_id") in turn_ids
            turn_index = int(
                turn_indexes.get(
                    payload.get("turn_id"),
                    payload.get("turn_index", 0),
                )
            )
            return turn_index > baseline_turn and (
                end_turn is None or turn_index <= end_turn
            )

        runtime_failures = [
            event
            for event in events
            if event["type"] == "runtime_error" and in_scope(event)
        ]
        if runtime_failures:
            failure = runtime_failures[-1]["payload"]
            source_chain = failure.get("source_chain") or []
            detail = (
                source_chain[0] if source_chain else failure.get("error", "unknown")
            )
            raise AssertionError(
                f"runtime failure occurred in {label}: "
                f"{failure.get('domain', 'unknown')}: {detail}"
            )
        failures = [
            event
            for event in events
            if event["type"] == "tool_execution_failed" and in_scope(event)
        ]
        if storage_busy_tolerance is not None and failures:
            intolerable, tolerated_records = partition_storage_busy_failures(
                label, failures, storage_busy_tolerance
            )
            require(
                not intolerable,
                f"tool failures occurred in {label}: {intolerable}",
            )
            tolerated_store = getattr(self, "_tolerated_storage_busy", None)
            if tolerated_store is None:
                tolerated_store = {}
                self._tolerated_storage_busy = tolerated_store
            tolerated_store[label] = tolerated_records
            if tolerated_records:
                evidence = tolerated_storage_busy_evidence(
                    storage_busy_tolerance, tolerated_records
                )
                write_json(
                    self.evidence / f"{label}-tolerated-storage-busy.json",
                    evidence,
                )
                print(
                    f"NOTE {label}: tolerated {evidence['tolerated_count']} "
                    "retryable storage busy tool failures within caps "
                    f"{evidence['tolerance']} (window "
                    f"{evidence['window_seconds']}s); see "
                    f"{self.evidence.name}/{label}-tolerated-storage-busy.json"
                )
        else:
            require(not failures, f"tool failures occurred in {label}: {failures}")
            if storage_busy_tolerance is not None:
                tolerated_store = getattr(self, "_tolerated_storage_busy", None)
                if tolerated_store is None:
                    tolerated_store = {}
                    self._tolerated_storage_busy = tolerated_store
                # A no-failure window clears the label so a later assertion
                # cannot read tolerated busy from an earlier window and treat
                # an unrelated gap as retry eligible.
                tolerated_store[label] = []
        completed_items: dict[str, dict[str, Any]] | None = None

        def completed_tool(event: dict[str, Any]) -> bool:
            nonlocal completed_items
            payload = event["payload"]
            if payload.get("status") == "success":
                return True
            if (
                payload.get("status") != "deferred"
                or payload.get("tool_name") != "CompleteWorkItem"
            ):
                return False
            # A deferred receipt is not success until its exact report commits.
            work_item_id = payload.get("input", {}).get("work_item_id")
            turn_id = payload.get("turn_id")
            if (
                not work_item_id or work_item_id != payload.get("work_item_id")
                or not turn_id
            ):
                return False
            if completed_items is None:
                completed_items = {
                    item["id"]: item
                    for item in self.work_items(f"{label}-completion-check")
                    if item.get("state") == "completed" and item.get("result_brief_id")
                }
            item = completed_items.get(work_item_id)
            if item is None:
                return False
            brief = self.brief(item["result_brief_id"], f"{label}-completion-check")
            return (
                brief.get("work_item_id") == work_item_id
                and brief.get("turn_id") == turn_id
                and bool((brief.get("text") or "").strip())
            )

        return [
            event
            for event in events
            if event["type"] == "tool_executed"
            and in_scope(event)
            and completed_tool(event)
        ]

    def assert_tools(
        self,
        label: str,
        baseline_turn: int,
        expected: list[str],
        forbidden: list[str] | None = None,
        *,
        end_turn: int | None = None,
        message_id: str | None = None,
        turn_ids: set[str] | None = None,
        storage_busy_tolerance: StorageBusyTolerance | None = None,
    ) -> list[dict[str, Any]]:
        events = self.successful_tool_events(
            label,
            baseline_turn,
            end_turn=end_turn,
            message_id=message_id,
            turn_ids=turn_ids,
            storage_busy_tolerance=storage_busy_tolerance,
        )
        actual = [event["payload"].get("tool_name") for event in events]
        missing = [name for name in expected if name not in actual]
        forbidden_actual = [name for name in (forbidden or []) if name in actual]
        if self.tool_assertion_mode == "observe":
            write_json(
                self.evidence / f"{label}-tool-observation.json",
                {
                    "mode": "observe",
                    "expected": expected,
                    "forbidden": forbidden or [],
                    "actual": actual,
                    "missing": missing,
                    "forbidden_actual": forbidden_actual,
                },
            )
            return events
        if missing and storage_busy_tolerance is not None:
            tolerated = (getattr(self, "_tolerated_storage_busy", {}) or {}).get(
                label, []
            )
            covered = [
                name
                for name in missing
                if any(record.get("tool_name") == name for record in tolerated)
            ]
            # Retry only when every missing required tool is explained by a
            # tolerated busy; a gap with any other cause keeps failing here.
            if covered and len(covered) == len(missing):
                raise RetryableStorageBusyCoverage(label, missing, tolerated)
        require(
            not missing, f"{label} missing successful tools {missing}; got {actual}"
        )
        require(
            not forbidden_actual,
            f"{label} used forbidden tools {forbidden_actual}; got {actual}",
        )
        return events

    def tool_detail(self, event: dict[str, Any], label: str) -> dict[str, Any]:
        execution_id = event["payload"]["tool_execution_id"]
        detail = self.request(
            "GET",
            self.agent_path(f"tool-executions/{execution_id}"),
        )
        write_json(self.evidence / f"{label}-{execution_id}.json", detail)
        return detail

    def agent_home_file(self, relative_path: str, label: str) -> dict[str, Any]:
        encoded_path = "/".join(
            urllib.parse.quote(part, safe="") for part in relative_path.split("/")
        )
        workspace_id = urllib.parse.quote(f"agent_home:{self.agent_id}", safe="")
        value = self.request(
            "GET",
            f"/api/workspaces/{workspace_id}/files/{encoded_path}",
        )
        write_json(self.evidence / f"{label}.json", value)
        return value

    def publish_snapshot_readable(self, snapshot_dir: Path) -> None:
        """Widen copied runtime state so host-side evidence checks can read it.

        Runtime state files are private (0600, root-owned inside the container),
        while the harness reads and uploads them from the host as a different
        user. Copies stay outside the runtime directory and are only widened
        after they have been extracted as evidence.
        """
        self.docker(
            "run",
            "--rm",
            "--user",
            "0:0",
            "--volume",
            f"{snapshot_dir.resolve()}:/snapshot",
            "--entrypoint",
            "bash",
            self.image,
            "-lc",
            "set -euo pipefail; chmod -R a+rX -- /snapshot",
        )

    def runtime_db_snapshot(self, label: str) -> dict[str, Any]:
        snapshot_dir = self.evidence / f"{label}-runtime-state"
        if snapshot_dir.exists():
            shutil.rmtree(snapshot_dir)
        snapshot_dir.mkdir(parents=True)
        try:
            for name in ("runtime.sqlite", "runtime.sqlite-wal", "runtime.sqlite-shm"):
                result = self.docker(
                    "cp",
                    f"{self.container}:/var/lib/holon/state/{name}",
                    str(snapshot_dir / name),
                    check=False,
                    timeout=RUNTIME_DB_COPY_TIMEOUT_SECONDS,
                )
                if name == "runtime.sqlite":
                    require(
                        result.returncode == 0,
                        "runtime database snapshot is missing: "
                        + (result.stderr or result.stdout).strip(),
                    )
            self.publish_snapshot_readable(snapshot_dir)
        except subprocess.TimeoutExpired as error:
            write_json(
                self.evidence / f"{label}-runtime-state-copy-failure.json",
                {
                    "status": "timeout",
                    "timeout_seconds": RUNTIME_DB_COPY_TIMEOUT_SECONDS,
                    "command": error.cmd,
                    "stdout": error.stdout or "",
                    "stderr": error.stderr or "",
                },
            )
            raise
        database = snapshot_dir / "runtime.sqlite"
        require(database.is_file(), "runtime database snapshot is missing")
        connection = sqlite3.connect(f"file:{database}?mode=ro", uri=True)
        connection.row_factory = sqlite3.Row
        try:
            snapshot = {
                "schema_revision": connection.execute(
                    "SELECT COALESCE(MAX(version), 0) FROM schema_migrations"
                ).fetchone()[0],
                "work_items": sqlite_rows(
                    connection,
                    "SELECT work_item_id, agent_id, state, objective, revision, "
                    "current_focus, completed_at, payload_json "
                    "FROM work_items ORDER BY created_at",
                ),
                "messages": sqlite_rows(
                    connection,
                    "SELECT message_id, agent_id, turn_id, work_item_id, kind, "
                    "created_at, payload_json FROM messages ORDER BY created_at",
                ),
                "queue_entries": sqlite_rows(
                    connection,
                    "SELECT message_id, agent_id, priority, status, created_at, "
                    "updated_at, payload_json FROM queue_entries "
                    "ORDER BY created_at, updated_at",
                ),
                "turn_records": sqlite_rows(
                    connection,
                    "SELECT turn_id, turn_index, agent_id, run_id, "
                    f"current_work_item_id, {turn_record_owner_columns(connection)}"
                    "trigger_message_id, terminal_kind, "
                    "created_at, completed_at, payload_json "
                    "FROM turn_records ORDER BY turn_index, created_at",
                ),
                "audit_events": sqlite_rows(
                    connection,
                    "SELECT audit_event_id, event_seq, agent_id, kind, created_at, "
                    "data_json FROM audit_events ORDER BY event_seq",
                ),
                "briefs": sqlite_rows(
                    connection,
                    "SELECT evidence_id, agent_id, turn_id, message_id, task_id, "
                    "work_item_id, kind, preview, payload_json "
                    "FROM briefs ORDER BY created_at",
                ),
                "wait_conditions": sqlite_rows(
                    connection,
                    "SELECT wait_condition_id, agent_id, work_item_id, status, kind, "
                    "subject_ref, waiting_for, last_turn_id, trigger_message_id, "
                    "payload_json "
                    "FROM wait_conditions ORDER BY created_at",
                ),
                "execution_protocol_attempts": sqlite_rows(
                    connection,
                    "SELECT agent_id, attempt_id, lifecycle_state, terminal_outcome_id, "
                    "payload_json FROM execution_protocol_attempts "
                    "ORDER BY agent_id, attempt_id",
                ),
                "execution_protocol_work_items": sqlite_rows(
                    connection,
                    "SELECT agent_id, work_item_id, source_revision, generation, "
                    "lifecycle_state, payload_json "
                    "FROM execution_protocol_work_items "
                    "ORDER BY agent_id, work_item_id",
                ),
                "execution_protocol_outcomes": sqlite_rows(
                    connection,
                    "SELECT agent_id, outcome_id, attempt_id, payload_json "
                    "FROM execution_protocol_outcomes "
                    "ORDER BY agent_id, outcome_id",
                ),
            }
        finally:
            connection.close()
        write_json(self.evidence / f"{label}-runtime-db.json", snapshot)
        return snapshot

    def offline_runtime_db_snapshot(self, label: str) -> dict[str, Any]:
        snapshot_dir = self.evidence / f"{label}-runtime-state"
        if snapshot_dir.exists():
            shutil.rmtree(snapshot_dir)
        snapshot_dir.mkdir(parents=True)
        # Host-uid snapshot copy: the volume is host-owned after the L1
        # chown, so the copies land host-owned in the evidence bind mount.
        self.docker(
            "run",
            "--rm",
            *host_user_args(),
            "--volume",
            f"{self.volume}:/var/lib/holon:ro",
            "--volume",
            f"{snapshot_dir}:/snapshot",
            "--entrypoint",
            "bash",
            self.image,
            "-lc",
            "set -euo pipefail; cp /var/lib/holon/state/runtime.sqlite* /snapshot/; "
            "chmod -R a+rX -- /snapshot",
        )
        database = snapshot_dir / "runtime.sqlite"
        require(database.is_file(), "offline runtime database snapshot is missing")
        connection = sqlite3.connect(f"file:{database}?mode=ro", uri=True)
        connection.row_factory = sqlite3.Row
        try:
            tables = {
                row[0]
                for row in connection.execute(
                    "SELECT name FROM sqlite_master WHERE type = 'table'"
                )
            }
            snapshot = {
                "integrity_check": connection.execute(
                    "PRAGMA integrity_check"
                ).fetchone()[0],
                "schema_revision": connection.execute(
                    "SELECT COALESCE(MAX(version), 0) FROM schema_migrations"
                ).fetchone()[0],
                "tables": sorted(tables),
                "messages": sqlite_rows(
                    connection,
                    "SELECT message_id, agent_id, work_item_id, kind, payload_json "
                    "FROM messages ORDER BY created_at",
                ),
                "queue_entries": sqlite_rows(
                    connection,
                    "SELECT message_id, agent_id, status, payload_json "
                    "FROM queue_entries ORDER BY created_at, updated_at",
                ),
                "execution_protocol_attempts": sqlite_rows(
                    connection,
                    "SELECT agent_id, attempt_id, lifecycle_state, terminal_outcome_id, "
                    "payload_json FROM execution_protocol_attempts "
                    "ORDER BY agent_id, attempt_id",
                ),
                "execution_protocol_work_items": sqlite_rows(
                    connection,
                    "SELECT agent_id, work_item_id, generation, lifecycle_state, "
                    "payload_json FROM execution_protocol_work_items "
                    "ORDER BY agent_id, work_item_id",
                ),
                "migration_baselines": (
                    sqlite_rows(
                        connection,
                        "SELECT baseline_id, source_version, target_version, "
                        "covered_versions_json, schema_fingerprint "
                        "FROM schema_migration_baselines",
                    )
                    if "schema_migration_baselines" in tables
                    else []
                ),
                "agent_identities": (
                    sqlite_rows(
                        connection,
                        "SELECT agent_id, status, payload_json "
                        "FROM agent_identities ORDER BY agent_id",
                    )
                    if "agent_identities" in tables
                    else []
                ),
                "agent_lineages": (
                    sqlite_rows(
                        connection,
                        "SELECT child_agent_id, parent_agent_id, creation_cause, "
                        "revision, payload_json FROM agent_lineages "
                        "ORDER BY child_agent_id, revision",
                    )
                    if "agent_lineages" in tables
                    else []
                ),
                "agent_supervisions": (
                    sqlite_rows(
                        connection,
                        "SELECT child_agent_id, supervisor_agent_id, state, revision, "
                        "payload_json FROM agent_supervisions "
                        "ORDER BY child_agent_id, revision",
                    )
                    if "agent_supervisions" in tables
                    else []
                ),
                "agent_durability_records": (
                    sqlite_rows(
                        connection,
                        "SELECT agent_id, durability, revision, payload_json "
                        "FROM agent_durability_records ORDER BY agent_id, revision",
                    )
                    if "agent_durability_records" in tables
                    else []
                ),
                "agent_lifecycle_attachment_records": (
                    sqlite_rows(
                        connection,
                        "SELECT agent_id, attachment, revision, payload_json "
                        "FROM agent_lifecycle_attachment_records "
                        "ORDER BY agent_id, revision",
                    )
                    if "agent_lifecycle_attachment_records" in tables
                    else []
                ),
                "agent_capability_policy_records": (
                    sqlite_rows(
                        connection,
                        "SELECT agent_id, revision, payload_json "
                        "FROM agent_capability_policy_records "
                        "ORDER BY agent_id, revision",
                    )
                    if "agent_capability_policy_records" in tables
                    else []
                ),
                "agent_message_policy_records": (
                    sqlite_rows(
                        connection,
                        "SELECT agent_id, revision, default_effect, payload_json "
                        "FROM agent_message_policy_records "
                        "ORDER BY agent_id, revision",
                    )
                    if "agent_message_policy_records" in tables
                    else []
                ),
                "agent_relation_backfill_runs": (
                    sqlite_rows(
                        connection,
                        "SELECT run_id, status, started_at, updated_at, completed_at, "
                        "report_json FROM agent_relation_backfill_runs "
                        "ORDER BY started_at, run_id",
                    )
                    if "agent_relation_backfill_runs" in tables
                    else []
                ),
                "agent_relation_backfill_outcomes": (
                    sqlite_rows(
                        connection,
                        "SELECT run_id, agent_id, outcome, migrated_axes_json, "
                        "issues_json FROM agent_relation_backfill_outcomes "
                        "ORDER BY run_id, agent_id",
                    )
                    if "agent_relation_backfill_outcomes" in tables
                    else []
                ),
            }
        finally:
            connection.close()
        write_json(self.evidence / f"{label}-runtime-db.json", snapshot)
        return snapshot

    def fresh_schema_revision(self, image: str, label: str) -> int:
        """Report the schema revision ``image`` creates on a fresh volume.

        ``debug runtime-db retention --dry-run`` initializes the runtime
        database through the same ``open_and_migrate`` path as daemon boot,
        so a scratch volume exposes the image's own head revision without
        starting a second runtime. Upgrade assertions compare the migrated
        database against this value: releases without new migrations keep
        the revision unchanged, while a candidate that failed to run its
        migrations on the upgraded database would report a stale revision.

        The scratch container runs without credentials but still needs a
        default model configured before the binary opens the runtime
        database, so seed ``HOLON_MODEL`` from the harness configuration.
        ``retention --dry-run`` performs no model calls.
        """
        volume = f"{self.volume}-candidate-fresh"
        snapshot_dir = self.evidence / f"{label}-runtime-state"
        if snapshot_dir.exists():
            shutil.rmtree(snapshot_dir)
        snapshot_dir.mkdir(parents=True)
        self.docker("volume", "rm", volume, check=False)
        self.docker("volume", "create", volume)
        self.chown_volume_to_host(volume)
        try:
            self.docker(
                "run",
                "--rm",
                *host_user_args(),
                "--env",
                f"HOLON_MODEL={self.model}",
                "--volume",
                f"{volume}:/var/lib/holon",
                image,
                "debug",
                "runtime-db",
                "retention",
                "--dry-run",
                "--json",
            )
            self.docker(
                "run",
                "--rm",
                *host_user_args(),
                "--volume",
                f"{volume}:/var/lib/holon:ro",
                "--volume",
                f"{snapshot_dir}:/snapshot",
                "--entrypoint",
                "bash",
                image,
                "-lc",
                "set -euo pipefail; cp /var/lib/holon/state/runtime.sqlite* /snapshot/; "
                "chmod -R a+rX -- /snapshot",
            )
        finally:
            self.docker("volume", "rm", volume, check=False)
        database = snapshot_dir / "runtime.sqlite"
        require(
            database.is_file(),
            f"candidate fresh database snapshot is missing: {label}",
        )
        connection = sqlite3.connect(f"file:{database}?mode=ro", uri=True)
        try:
            revision = connection.execute(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations"
            ).fetchone()[0]
            migrations = sqlite_rows(
                connection,
                "SELECT version, name, applied_at FROM schema_migrations "
                "ORDER BY version",
            )
        finally:
            connection.close()
        require(
            isinstance(revision, int) and revision > 0,
            f"candidate produced an invalid fresh schema revision: {revision}",
        )
        write_json(
            self.evidence / f"{label}-fresh-schema-revision.json",
            {
                "schema_revision": revision,
                "schema_migrations": migrations,
                "database_path": str(database),
                "volume": volume,
                "image": image,
                "read_mode": "sqlite-read-only-at-rest",
            },
        )
        return revision

    def ensure_snapshot_reader_image(self) -> None:
        """Guarantee the Python helper image used for consistent DB reads."""
        result = self.docker("inspect", OPENAI_STUB_IMAGE, check=False)
        if result.returncode == 0:
            return
        run(
            ["docker", "build", "--tag", OPENAI_STUB_IMAGE, str(OPENAI_STUB_ROOT)],
            capture=False,
        )

    def upgrade_db_snapshot(self, label: str, marker: str) -> dict[str, Any]:
        """Sample upgrade validation items from the live volume consistently.

        A helper container mounts the runtime volume read-only and reads every
        validation item inside one SQLite read-only transaction, so a WAL
        commit landing between item queries cannot split the view. The online
        database is never copied out file by file, no checkpoint is forced,
        and collection failures fail closed instead of falling back to stale
        file copies.
        """
        snapshot_dir = self.evidence / f"{label}-runtime-state"
        if snapshot_dir.exists():
            shutil.rmtree(snapshot_dir)
        snapshot_dir.mkdir(parents=True)
        self.ensure_snapshot_reader_image()
        output = snapshot_dir / "upgrade-db.json"
        result = self.docker(
            "run",
            "--rm",
            *host_user_args(),
            "--volume",
            f"{self.volume}:/var/lib/holon:ro",
            "--volume",
            f"{snapshot_dir.resolve()}:/snapshot",
            "--volume",
            f"{UPGRADE_SNAPSHOT_READER}:/reader/upgrade_snapshot.py:ro",
            "--entrypoint",
            "python3",
            OPENAI_STUB_IMAGE,
            "/reader/upgrade_snapshot.py",
            marker,
            "/snapshot/upgrade-db.json",
            timeout=RUNTIME_DB_COPY_TIMEOUT_SECONDS,
        )
        require(
            result.returncode == 0,
            f"upgrade database snapshot collection failed for {label}: "
            + (result.stderr or result.stdout or "docker helper produced no output").strip(),
        )
        require(
            output.is_file(),
            f"upgrade database snapshot helper produced no report for {label}",
        )
        snapshot = json.loads(output.read_text())
        snapshot["container"] = self.container
        snapshot["volume"] = self.volume
        snapshot["image"] = self.image
        snapshot["reader_image"] = OPENAI_STUB_IMAGE
        require(
            snapshot.get("status") == "ok",
            f"upgrade database snapshot collection failed for {label}: {snapshot}",
        )
        write_json(self.evidence / f"{label}-upgrade-db.json", snapshot)
        return snapshot


def result_value(detail: dict[str, Any]) -> dict[str, Any]:
    output = detail.get("output", {})
    return output.get("envelope", {}).get("result", output.get("result", output))


def sqlite_rows(
    connection: sqlite3.Connection,
    query: str,
    parameters: tuple[Any, ...] = (),
) -> list[dict[str, Any]]:
    connection.row_factory = sqlite3.Row
    return [dict(row) for row in connection.execute(query, parameters).fetchall()]


def turn_record_owner_columns(connection: sqlite3.Connection) -> str:
    """Return the owner identity columns present in ``turn_records``.

    Turn owner columns only exist from migration 52 onward, and the
    interrupted-upgrade case snapshots the previous release's live database,
    whose ``turn_records`` table predates those columns.
    """
    columns = {
        row[0]
        for row in connection.execute(
            "SELECT name FROM pragma_table_info('turn_records')"
        )
    }
    if {"owner_kind", "owner_id"}.issubset(columns):
        return "owner_kind, owner_id, "
    return ""


def require_processed_queue_entries(
    queue_entries: list[dict[str, Any]], message_ids: set[str]
) -> None:
    matching = [row for row in queue_entries if row.get("message_id") in message_ids]
    require(
        len(matching) == len(message_ids)
        and all(row.get("status") == "processed" for row in matching),
        f"work_queue messages did not reach processed current state: {matching}",
    )


def require_turn_local_compaction(
    snapshot: dict[str, Any],
    *,
    label: str,
) -> list[dict[str, Any]]:
    events = [
        json.loads(row["data_json"])["data"]
        for row in snapshot["audit_events"]
        if row["kind"] == "turn_local_compaction_applied"
    ]
    require(
        events
        and any(
            int(event.get("compacted_rounds") or 0) > 0
            or int(event.get("compacted_tool_results") or 0) > 0
            for event in events
        ),
        f"{label} compaction stimulus did not compact rounds or tool results: {events}",
    )
    return events


def require_scheduler_engine_activation_chain(
    harness: CaseHarness,
    snapshot: dict[str, Any],
    *,
    work_item_id: str,
    expected_source_kinds: tuple[str, ...],
    conversation_message_ids: set[str] | None = None,
) -> None:
    require_execution_attempt_chain(
        snapshot,
        agent_id=harness.agent_id,
        work_item_id=work_item_id,
        expected_source_kinds=expected_source_kinds,
        conversation_message_ids=conversation_message_ids or set(),
    )


def require_scheduler_engine_wait_resolution(
    harness: CaseHarness,
    snapshot: dict[str, Any],
    *,
    work_item_id: str,
    wait_ids: set[str],
    expected_statuses: set[str] | None = None,
) -> None:
    allowed_statuses = expected_statuses or {"resolved"}
    waits = [
        row
        for row in snapshot["wait_conditions"]
        if row["wait_condition_id"] in wait_ids
    ]
    require(
        len(waits) == len(wait_ids)
        and all(
            row["agent_id"] == harness.agent_id
            and row["work_item_id"] == work_item_id
            and row["status"] in allowed_statuses
            for row in waits
        ),
        (
            f"canonical waits did not resolve exactly once: {waits}"
            if expected_statuses is None
            else f"canonical waits did not reach expected terminal state {sorted(allowed_statuses)}: {waits}"
        ),
    )


def require_scheduler_wait_terminal(
    harness: CaseHarness,
    snapshot: dict[str, Any],
    *,
    work_item_id: str,
    wait_kind: str,
    expected_status: str = "resolved",
    require_callback_trigger: bool = False,
    callback_external_trigger_id: str | None = None,
) -> list[dict[str, Any]]:
    waits = [
        row
        for row in snapshot["wait_conditions"]
        if row["work_item_id"] == work_item_id and row["kind"] == wait_kind
    ]
    require(
        len(waits) == 1,
        f"expected one {wait_kind} wait for {work_item_id}: {waits}",
    )
    wait = waits[0]
    require(
        wait["status"] == expected_status,
        f"canonical {wait_kind} wait did not reach {expected_status}: {wait}",
    )
    if require_callback_trigger:
        wake_events = [
            json.loads(row["data_json"])["data"]
            for row in snapshot["audit_events"]
            if row["kind"] in {"wake_hint_triggered", "wake_hint_coalesced"}
        ]
        require(
            any(
                event.get("source") == "inbox_wake_bridge"
                for event in wake_events
            ),
            f"canonical {wait_kind} wait lacked inbox_wake_bridge wake evidence: "
            f"external_trigger_id={callback_external_trigger_id}, "
            f"wake_events={wake_events}",
        )
        if expected_status == "cancelled":
            cancelled_events = [
                json.loads(row["data_json"])["data"]
                for row in snapshot["audit_events"]
                if row["kind"] == "wait_conditions_cancelled"
            ]
            require(
                any(
                    event.get("reason") == "pick_work_item_clear_blocker"
                    and wait["wait_condition_id"] in event.get("wait_condition_ids", [])
                    for event in cancelled_events
                ),
                f"canonical {wait_kind} wait lacked pick_work_item_clear_blocker cancellation evidence: "
                f"wait={wait}, cancelled_events={cancelled_events}",
            )
    return waits


def execution_attempt(row: dict[str, Any]) -> dict[str, Any]:
    return json.loads(row["payload_json"])


def execution_outcome(row: dict[str, Any]) -> dict[str, Any]:
    return json.loads(row["payload_json"])


def execution_binding_work_item(attempt: dict[str, Any], agent_id: str) -> str | None:
    return (agent_attribution(attempt.get("binding", {}), agent_id) or {}).get("work_item_id")


def execution_binding_retains_interaction(
    binding: dict[str, Any], agent_id: str
) -> bool:
    attribution = agent_attribution(binding, agent_id)
    if attribution is not None:
        return "interaction_id" in attribution
    return binding.get("kind") in {"agent_lifecycle", "conversation"}


def execution_binding_retains_work_item(binding: dict[str, Any], agent_id: str) -> bool:
    attribution = agent_attribution(binding, agent_id)
    if attribution is not None:
        return "work_item_id" in attribution
    return binding.get("kind") == "work_item"


def execution_binding_interaction(attempt: dict[str, Any], agent_id: str) -> str | None:
    attribution = agent_attribution(attempt.get("binding", {}), agent_id)
    if attribution is None or "work_item_id" in attribution:
        return None
    return attribution.get("interaction_id")


def sanitized_turn_summaries(
    snapshot: dict[str, Any], agent_id: str
) -> list[dict[str, Any]]:
    """Turn digests for diagnostics: identifiers and states only, no payloads."""
    return [
        {
            "turn_id": row.get("turn_id"),
            "turn_index": row.get("turn_index"),
            "owner_kind": row.get("owner_kind"),
            "current_work_item_id": row.get("current_work_item_id"),
            "trigger_message_id": row.get("trigger_message_id"),
            "terminal_kind": row.get("terminal_kind"),
        }
        for row in snapshot.get("turn_records", [])
        if row.get("agent_id") == agent_id
    ]


def sanitized_attempt_summaries(
    snapshot: dict[str, Any], agent_id: str
) -> list[dict[str, Any]]:
    """Attempt digests for diagnostics: identifiers and states only, no payloads."""
    return [
        {
            "attempt_id": row.get("attempt_id"),
            "lifecycle_state": row.get("lifecycle_state"),
            "terminal_outcome_id": row.get("terminal_outcome_id"),
            "source_kind": attempt.get("source", {}).get("identity", {}).get("kind"),
            "source_message_id": attempt.get("source_message_id"),
            "work_item_id": execution_binding_work_item(attempt, agent_id),
        }
        for row in snapshot.get("execution_protocol_attempts", [])
        if row.get("agent_id") == agent_id
        for attempt in (execution_attempt(row),)
    ]


def require_scheduler_external_wake_continuation(
    harness: CaseHarness,
    snapshot: dict[str, Any],
    *,
    work_item_id: str,
    wait: dict[str, Any],
    prompt_message_id: str,
    result_brief: dict[str, Any],
) -> dict[str, Any]:
    """Require the external wake and the completion to land in separate turns.

    The inbox-wake bridge turn must cancel the wait with a non-terminal
    PickWorkItem and end without completing. The completion must happen in a
    later work-item-owned scheduler continuation turn whose execution attempt
    is bound to this WorkItem with a ``work_item_continuation`` source and a
    terminal outcome, and the completion brief must belong to that turn.
    Completing inside the wake turn fails even when the brief is correct.
    """
    agent_id = harness.agent_id
    turns = sanitized_turn_summaries(snapshot, agent_id)
    turns_by_id = {row["turn_id"]: row for row in turns if row["turn_id"]}
    prompt_turns = [
        row for row in turns if row["trigger_message_id"] == prompt_message_id
    ]
    require(
        len(prompt_turns) == 1,
        "external wait prompt turn not found for message "
        f"{prompt_message_id}: turns={turns}",
    )
    prompt_turn = prompt_turns[0]
    wake_messages = [
        row
        for row in snapshot.get("messages", [])
        if row.get("agent_id") == agent_id
        and row.get("kind") == "system_tick"
        and "wake_hint" in json.loads(row.get("payload_json") or "{}").get(
            "metadata", {}
        )
    ]
    require(
        len(wake_messages) == 1,
        "external inbox wake turn is missing: expected exactly one system_tick "
        "message carrying wake_hint metadata, found "
        f"{len(wake_messages)} (not woken): turns={turns}",
    )
    wake_message = wake_messages[0]
    wake_turn = turns_by_id.get(wake_message.get("turn_id"))
    require(
        wake_turn is not None,
        "external inbox wake message "
        f"{wake_message.get('message_id')} has no turn record: turns={turns}",
    )
    require(
        wake_turn["turn_index"] > prompt_turn["turn_index"],
        "external inbox wake turn did not follow the waiting prompt turn: "
        f"wake_turn_index={wake_turn['turn_index']}, "
        f"prompt_turn_index={prompt_turn['turn_index']}",
    )
    wake_trigger_events = [
        json.loads(row["data_json"])["data"]
        for row in snapshot.get("audit_events", [])
        if row.get("kind") == "continuation_trigger_received"
        and json.loads(row["data_json"])["data"].get("message_id")
        == wake_message.get("message_id")
    ]
    require(
        any(
            event.get("wake_hint_source") == "inbox_wake_bridge"
            and event.get("trigger_kind") == "system_tick"
            for event in wake_trigger_events
        ),
        "external inbox wake turn lacked inbox_wake_bridge trigger evidence: "
        f"wake_message_id={wake_message.get('message_id')}, "
        f"trigger_events={wake_trigger_events}",
    )
    return _require_external_continuation_turn(
        snapshot,
        agent_id=agent_id,
        work_item_id=work_item_id,
        wait=wait,
        wake_turn=wake_turn,
        prompt_message_id=prompt_message_id,
        prompt_turn=prompt_turn,
        result_brief=result_brief,
    )


def _require_external_continuation_turn(
    snapshot: dict[str, Any],
    *,
    agent_id: str,
    work_item_id: str,
    wait: dict[str, Any],
    wake_turn: dict[str, Any],
    prompt_message_id: str,
    prompt_turn: dict[str, Any],
    result_brief: dict[str, Any],
) -> dict[str, Any]:
    turns = sanitized_turn_summaries(snapshot, agent_id)
    attempt_summaries = sanitized_attempt_summaries(snapshot, agent_id)
    work_item_attempt_count = sum(
        1 for row in attempt_summaries if row["work_item_id"] == work_item_id
    )
    continuation_turns = [
        row
        for row in turns
        if row["current_work_item_id"] == work_item_id
        and row["owner_kind"] == "work_item"
    ]
    if not continuation_turns:
        completion_turn_id = result_brief.get("turn_id")
        detail = (
            "external wake completed the WorkItem inside the wake turn "
            "instead of an independent work-item-owned continuation turn "
            "(same-turn completion)"
            if completion_turn_id == wake_turn["turn_id"]
            else "no work-item-owned continuation turn executed after the "
            "external wake (not scheduled)"
        )
        require(
            False,
            f"{detail}: work_item_id={work_item_id}, "
            f"wake_turn={wake_turn['turn_id']}, "
            f"completion_brief_turn={completion_turn_id}, "
            f"wait_status={wait.get('status')}, attempt_counts="
            f"{{total={len(attempt_summaries)}, "
            f"work_item={work_item_attempt_count}}}, turns={turns}",
        )
    require(
        len(continuation_turns) == 1,
        "expected exactly one work-item-owned continuation turn for "
        f"{work_item_id}: turns={turns}",
    )
    continuation_turn = continuation_turns[0]
    require(
        continuation_turn["turn_index"] > wake_turn["turn_index"],
        "work-item continuation turn did not follow the external wake turn: "
        f"continuation_turn_index={continuation_turn['turn_index']}, "
        f"wake_turn_index={wake_turn['turn_index']}",
    )
    require(
        continuation_turn["terminal_kind"] == "completed",
        "work-item continuation turn did not reach completed (unsettled): "
        f"terminal_kind={continuation_turn['terminal_kind']}, turns={turns}",
    )
    continuation_message_id = continuation_turn["trigger_message_id"]
    continuation_attempt_rows = [
        row
        for row in snapshot.get("execution_protocol_attempts", [])
        if row.get("agent_id") == agent_id
        and execution_attempt(row).get("source_message_id")
        == continuation_message_id
    ]
    require(
        continuation_attempt_rows,
        "continuation turn executed but no execution attempt records it "
        "(record missing): continuation_turn="
        f"{continuation_turn['turn_id']}, attempt_counts="
        f"{{total={len(attempt_summaries)}, "
        f"work_item={work_item_attempt_count}}}, attempts={attempt_summaries}",
    )
    require(
        len(continuation_attempt_rows) == 1,
        "expected exactly one execution attempt for the continuation turn: "
        f"attempts={attempt_summaries}",
    )
    continuation_attempt_row = continuation_attempt_rows[0]
    continuation_attempt = execution_attempt(continuation_attempt_row)
    bound_work_item = execution_binding_work_item(continuation_attempt, agent_id)
    require(
        bound_work_item == work_item_id,
        "continuation attempt is not bound to the target WorkItem (misbound): "
        f"bound={bound_work_item}, expected={work_item_id}, "
        f"attempts={attempt_summaries}",
    )
    source_kind = (
        continuation_attempt.get("source", {}).get("identity", {}).get("kind")
    )
    require(
        source_kind == "work_item_continuation",
        "continuation attempt source does not identify the scheduler WorkItem "
        f"continuation (replaced source): source_kind={source_kind}, "
        f"attempts={attempt_summaries}",
    )
    require(
        continuation_attempt_row.get("lifecycle_state") == "settled"
        and continuation_attempt_row.get("terminal_outcome_id") is not None,
        "continuation attempt did not settle (unsettled): "
        f"lifecycle_state={continuation_attempt_row.get('lifecycle_state')}, "
        "terminal_outcome_id="
        f"{continuation_attempt_row.get('terminal_outcome_id')}",
    )
    completion_brief_turn_id = result_brief.get("turn_id")
    require(
        completion_brief_turn_id == continuation_turn["turn_id"],
        "completion brief was published outside the work-item continuation "
        "turn: brief_turn="
        f"{completion_brief_turn_id}, "
        f"continuation_turn={continuation_turn['turn_id']}",
    )
    return {
        "work_item_id": work_item_id,
        "wait_id": wait.get("wait_condition_id"),
        "prompt_turn": {
            "turn_id": prompt_turn["turn_id"],
            "turn_index": prompt_turn["turn_index"],
            "message_id": prompt_message_id,
        },
        "wake_turn": {
            "turn_id": wake_turn["turn_id"],
            "turn_index": wake_turn["turn_index"],
        },
        "continuation_turn": {
            "turn_id": continuation_turn["turn_id"],
            "turn_index": continuation_turn["turn_index"],
            "message_id": continuation_message_id,
        },
        "continuation_attempt": {
            "attempt_id": continuation_attempt_row.get("attempt_id"),
            "source_kind": source_kind,
            "lifecycle_state": continuation_attempt_row.get("lifecycle_state"),
            "terminal_outcome_id": continuation_attempt_row.get(
                "terminal_outcome_id"
            ),
        },
        "completion_brief": {
            "id": result_brief.get("id"),
            "turn_id": completion_brief_turn_id,
        },
        "attempt_counts": {
            "total": len(attempt_summaries),
            "work_item": work_item_attempt_count,
        },
    }


def require_execution_work_items_terminal(
    snapshot: dict[str, Any],
    *,
    agent_id: str,
    work_item_ids: set[str],
    label: str,
) -> None:
    records = [
        row
        for row in snapshot["execution_protocol_work_items"]
        if row["agent_id"] == agent_id and row["work_item_id"] in work_item_ids
    ]
    require(
        len(records) == len(work_item_ids)
        and all(row["lifecycle_state"] == "terminal" for row in records),
        f"{label} execution WorkItems did not converge: {records}",
    )


def require_execution_attempt_chain(
    snapshot: dict[str, Any],
    *,
    agent_id: str,
    work_item_id: str,
    expected_source_kinds: tuple[str, ...],
    conversation_message_ids: set[str],
) -> list[dict[str, Any]]:
    attempts = [
        (row, execution_attempt(row))
        for row in snapshot["execution_protocol_attempts"]
        if row["agent_id"] == agent_id
    ]
    work_item_attempts = [
        (row, attempt)
        for row, attempt in attempts
        if execution_binding_work_item(attempt, agent_id) == work_item_id
    ]
    conversation_attempts = [
        (row, attempt)
        for row, attempt in attempts
        if attempt.get("source_message_id") in conversation_message_ids
        and execution_binding_interaction(attempt, agent_id) is not None
    ]
    require(
        len(conversation_attempts) == len(conversation_message_ids)
        and all(
            row["lifecycle_state"] == "settled"
            and row["terminal_outcome_id"] is not None
            for row, _ in conversation_attempts
        ),
        "canonical Conversation attempts did not settle without claiming a "
        f"WorkItem: {[attempt for _, attempt in conversation_attempts]}",
    )
    attempt_summaries = sanitized_attempt_summaries(snapshot, agent_id)
    work_item_attempt_summaries = [
        summary
        for summary in attempt_summaries
        if summary["work_item_id"] == work_item_id
    ]
    require(
        sorted(
            attempt.get("source", {}).get("identity", {}).get("kind")
            for _, attempt in work_item_attempts
        )
        == sorted(expected_source_kinds),
        "canonical WorkItem attempt lineage did not match the expected "
        f"source kinds {expected_source_kinds}: attempt_counts="
        f"{{total={len(attempts)}, "
        f"work_item={len(work_item_attempts)}}}, "
        f"work_item_attempts={work_item_attempt_summaries}",
    )
    require(
        all(
            row["lifecycle_state"] == "settled"
            and row["terminal_outcome_id"] is not None
            for row, _ in work_item_attempts
        ),
        "canonical WorkItem attempts did not settle (unsettled): "
        f"work_item_attempts={work_item_attempt_summaries}",
    )
    terminal_attempts = work_item_attempts + conversation_attempts
    outcome_by_id = {
        row["outcome_id"]: execution_outcome(row)
        for row in snapshot["execution_protocol_outcomes"]
        if row["agent_id"] == agent_id
    }
    require(
        all(
            row["terminal_outcome_id"] in outcome_by_id
            and outcome_by_id[row["terminal_outcome_id"]]["attempt_id"]
            == row["attempt_id"]
            for row, _ in terminal_attempts
        ),
        "canonical execution outcomes are missing or mismatched: "
        f"attempts={[attempt for _, attempt in terminal_attempts]}, "
        f"outcomes={outcome_by_id}",
    )
    require(
        not [
            row
            for row in snapshot["execution_protocol_attempts"]
            if row["agent_id"] == agent_id and row["lifecycle_state"] == "open"
        ],
        "canonical execution lane retained an open attempt",
    )
    return [attempt for _, attempt in terminal_attempts]


def require_checkpoint_restart_activation_lineage(
    before_restart_snapshot: dict[str, Any],
    snapshot: dict[str, Any],
    *,
    work_item_id: str,
    wait_id: str,
) -> None:
    before_restart_attempts = [
        execution_attempt(row)
        for row in before_restart_snapshot["execution_protocol_attempts"]
        if execution_binding_work_item(execution_attempt(row), row["agent_id"]) == work_item_id
    ]
    require(
        len(before_restart_attempts) == 1
        and before_restart_attempts[0]["source"]["identity"]["kind"]
        == "work_item_continuation"
        and before_restart_attempts[0]["admitted_fences"]["work_item_generation"] == 1,
        "checkpoint replay restart boundary did not preserve exactly the initial "
        f"scheduling attempt: {before_restart_attempts}",
    )
    attempts = sorted(
        (
            execution_attempt(row)
            for row in snapshot["execution_protocol_attempts"]
            if execution_binding_work_item(execution_attempt(row), row["agent_id"]) == work_item_id
        ),
        key=lambda attempt: attempt["admitted_fences"]["work_item_generation"],
    )
    require(
        len(attempts) == 2,
        f"checkpoint replay expected exactly two WorkItem attempts: {attempts}",
    )
    scheduling, completion = attempts
    require(
        scheduling["admitted_fences"]["work_item_generation"] == 1
        and scheduling["source"]["identity"]["kind"] == "work_item_continuation",
        f"checkpoint replay initial scheduling attempt mismatch: {scheduling}",
    )
    require(
        completion["admitted_fences"]["work_item_generation"] == 3
        and completion["source"]["identity"]
        == {
            "kind": "work_item_continuation",
            "work_item_id": work_item_id,
        },
        f"checkpoint replay completion attempt mismatch: {completion}",
    )
    waits = [
        row
        for row in snapshot["wait_conditions"]
        if row["wait_condition_id"] == wait_id
    ]
    require(
        len(waits) == 1
        and waits[0]["work_item_id"] == work_item_id
        and waits[0]["status"] == "cancelled",
        f"checkpoint replay wait identity mismatch: {waits}",
    )


def require_lifecycle_wait_adoption(
    snapshot: dict[str, Any],
    *,
    agent_id: str,
    work_item_id: str,
    wait: dict[str, Any],
) -> None:
    source_turn_id = wait.get("last_turn_id")
    require(
        isinstance(source_turn_id, str) and source_turn_id,
        f"adopted wait omitted its source turn: {wait}",
    )
    source_turns = [
        row
        for row in snapshot["turn_records"]
        if row["agent_id"] == agent_id and row["turn_id"] == source_turn_id
    ]
    require(
        len(source_turns) == 1,
        f"adopted wait source turn is missing or duplicated: {source_turns}",
    )
    source_turn = source_turns[0]
    source_message_id = source_turn["trigger_message_id"]
    owner_kind = source_turn.get("owner_kind")
    owner_id = source_turn.get("owner_id")
    if owner_kind == "conversation":
        require(isinstance(owner_id, str) and owner_id, "source Conversation lacks its interaction ID")
        expected_binding = agent_binding(agent_id, interaction_id=owner_id)
    else:
        require(
            owner_kind in {None, "agent_lifecycle"}
            and owner_id in {None, agent_id},
            f"adopted wait source turn has an invalid owner: {source_turn}",
        )
        expected_binding = agent_binding(agent_id)
    attempts = [
        (row, execution_attempt(row))
        for row in snapshot["execution_protocol_attempts"]
        if row["agent_id"] == agent_id
        and execution_attempt(row).get("source_message_id") == source_message_id
    ]
    require(
        len(attempts) == 1
        and attempts[0][0]["lifecycle_state"] == "settled"
        and attempts[0][1].get("binding") == expected_binding,
        f"lifecycle handoff source attempt is invalid: {attempts}",
    )
    terminal_outcome_id = attempts[0][0]["terminal_outcome_id"]
    outcomes = [
        row
        for row in snapshot["execution_protocol_outcomes"]
        if row["agent_id"] == agent_id and row["outcome_id"] == terminal_outcome_id
    ]
    outcome = execution_outcome(outcomes[0]) if len(outcomes) == 1 else {}
    require(
        len(outcomes) == 1
        and outcome.get("attempt_id") == attempts[0][0]["attempt_id"]
        and outcome.get("outcome")
        == turn_settlement(
            {"kind": "wait", "wait": {"wait_id": wait["wait_condition_id"]}},
            {"kind": "handoff", "work_item_id": work_item_id},
        ),
        f"lifecycle wait handoff outcome is missing or mismatched: {outcomes}",
    )


def find_case(manifest: dict[str, Any], case_id: str) -> dict[str, Any]:
    for case in manifest["cases"]:
        if case["id"] == case_id:
            return case
    raise KeyError(case_id)


def phase_tools(phase: dict[str, Any]) -> tuple[list[str], list[str]]:
    required = phase.get("required_tools", phase.get("expected_tools", []))
    return list(required), list(phase.get("forbidden_tools", []))


def split_shell_commands(cmd: str) -> list[list[str]]:
    """Split a shell command string into simple command argv lists."""
    lexer = shlex.shlex(cmd, posix=True, punctuation_chars=";&|\n")
    lexer.whitespace = " \t\r"
    lexer.whitespace_split = True
    try:
        tokens = list(lexer)
    except ValueError:
        tokens = cmd.split()
    commands: list[list[str]] = []
    current: list[str] = []
    for token in tokens:
        if token and all(ch in _SHELL_SEPARATOR_CHARS for ch in token):
            if current:
                commands.append(current)
                current = []
            continue
        current.append(token)
    if current:
        commands.append(current)
    return commands


def strip_env_prefix(argv: list[str]) -> list[str]:
    index = 0
    while index < len(argv) and _ENV_ASSIGNMENT_RE.match(argv[index]):
        index += 1
    return argv[index:]


def matches_holon_subcommand(argv: list[str], subcommand: tuple[str, ...]) -> bool:
    """Return True when ``argv`` invokes ``holon <subcommand...>`` (excluding help)."""
    args = strip_env_prefix(argv)
    if not args or os.path.basename(args[0]) != "holon":
        return False
    rest = args[1:]
    if len(rest) < len(subcommand):
        return False
    if tuple(rest[: len(subcommand)]) != subcommand:
        return False
    return not any(token in {"-h", "--help"} for token in rest[len(subcommand) :])


def is_raw_git_worktree_command(argv: list[str]) -> bool:
    """Return True when ``argv`` invokes raw ``git ... worktree ...``."""
    args = strip_env_prefix(argv)
    if not args or os.path.basename(args[0]) != "git":
        return False
    index = 1
    while index < len(args):
        token = args[index]
        if token in {"-C", "-c", "--git-dir", "--work-tree", "--namespace"}:
            index += 2
            continue
        if token.startswith("-"):
            index += 1
            continue
        return token == "worktree"
    return False


def extract_json_objects(text: str) -> list[dict[str, Any]]:
    """Extract top-level JSON objects from command stdout text."""
    decoder = json.JSONDecoder()
    objects: list[dict[str, Any]] = []
    index = 0
    length = len(text)
    while index < length:
        start = text.find("{", index)
        if start == -1:
            break
        try:
            value, end = decoder.raw_decode(text, start)
        except json.JSONDecodeError:
            index = start + 1
            continue
        if isinstance(value, dict):
            objects.append(value)
        index = end
    return objects


def extract_json_values(text: str) -> list[Any]:
    """Extract top-level JSON objects and arrays from command stdout text."""
    decoder = json.JSONDecoder()
    values: list[Any] = []
    index = 0
    length = len(text)
    while index < length:
        starts = [
            position
            for position in (text.find("{", index), text.find("[", index))
            if position != -1
        ]
        if not starts:
            break
        start = min(starts)
        try:
            value, end = decoder.raw_decode(text, start)
        except json.JSONDecodeError:
            index = start + 1
            continue
        values.append(value)
        index = end
    return values


def exec_command_cmd(event: dict[str, Any], detail: dict[str, Any]) -> str:
    payload = event.get("payload") or {}
    cmd = (
        (detail.get("input") or {}).get("cmd")
        or payload.get("exec_command_cmd")
        or (payload.get("input") or {}).get("cmd")
        or ""
    )
    return cmd if isinstance(cmd, str) else ""


SHELL_COMMAND_TOOL_NAMES = frozenset({"ExecCommand", "ExecCommandBatch"})


def shell_command_records(
    harness: CaseHarness,
    label: str,
    tool_events: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Return one record per shell command executed by ``tool_events``.

    ``ExecCommand`` contributes its single command. ``ExecCommandBatch``
    contributes one record per ``items`` entry of its result
    (``ExecCommandBatchResult``), each carrying the executed ``cmd`` and its own
    flattened ``ExecCommandResult`` (``exit_status``, ``stdout_preview``,
    ``stdout_artifact``, ``artifacts``). A batch item succeeds only when the
    runtime marked it ``completed`` with exit status 0.
    """
    records: list[dict[str, Any]] = []
    for event in tool_events:
        tool_name = event["payload"].get("tool_name")
        if tool_name not in SHELL_COMMAND_TOOL_NAMES:
            continue
        detail = harness.tool_detail(event, label)
        result = result_value(detail)
        result = result if isinstance(result, dict) else {}
        if tool_name == "ExecCommand":
            records.append(
                {
                    "tool_name": tool_name,
                    "cmd": exec_command_cmd(event, detail),
                    "result": result,
                    "succeeded": result.get("exit_status") == 0,
                }
            )
            continue
        items = result.get("items")
        for item in items if isinstance(items, list) else []:
            if not isinstance(item, dict):
                continue
            item_result = item.get("result")
            item_result = item_result if isinstance(item_result, dict) else {}
            cmd = item.get("cmd")
            records.append(
                {
                    "tool_name": tool_name,
                    "cmd": cmd if isinstance(cmd, str) else "",
                    "result": item_result,
                    "succeeded": (
                        item.get("status") == "completed"
                        and item_result.get("exit_status") == 0
                    ),
                }
            )
    return records


def exec_command_stdout(
    harness: CaseHarness,
    result: dict[str, Any],
    label: str,
) -> str:
    """Return full ExecCommand stdout, reading the spilled artifact when present."""
    artifact_idx = result.get("stdout_artifact")
    artifacts = result.get("artifacts")
    if (
        isinstance(artifact_idx, int)
        and isinstance(artifacts, list)
        and 0 <= artifact_idx < len(artifacts)
    ):
        entry = artifacts[artifact_idx]
        raw_path = entry.get("path") if isinstance(entry, dict) else None
        if isinstance(raw_path, str) and raw_path:
            if raw_path.startswith("tool-artifacts/"):
                rel_path = raw_path
            elif "/tool-artifacts/" in raw_path:
                rel_path = "tool-artifacts/" + raw_path.rsplit("/tool-artifacts/", 1)[1]
            else:
                rel_path = None
            if rel_path:
                artifact = harness.agent_home_file(rel_path, f"{label}-stdout-artifact")
                content = artifact.get("content")
                if isinstance(content, str):
                    return content
    return result.get("stdout_preview") or ""


def assert_holon_agent_get_cli(
    harness: CaseHarness,
    label: str,
    tool_events: list[dict[str, Any]],
) -> dict[str, Any]:
    """Assert a successful ``holon agent get`` shell command returning the active agent.

    The command may run through ``ExecCommand`` or as an ``ExecCommandBatch`` item.
    """
    records = shell_command_records(harness, label, tool_events)
    observed_cmds = [record["cmd"] for record in records]
    for record in records:
        cmd = record["cmd"]
        result = record["result"]
        if not record["succeeded"]:
            continue
        commands = split_shell_commands(cmd)
        if not any(
            matches_holon_subcommand(argv, ("agent", "get")) for argv in commands
        ):
            continue
        stdout = exec_command_stdout(harness, result, f"{label}-agent-get")
        for obj in extract_json_objects(stdout):
            identity = obj.get("identity") if isinstance(obj.get("identity"), dict) else {}
            agent = obj.get("agent") if isinstance(obj.get("agent"), dict) else {}
            if (
                identity.get("agent_id") == harness.agent_id
                or agent.get("id") == harness.agent_id
                or obj.get("id") == harness.agent_id
            ):
                return obj
    require(
        False,
        f"{label} missing successful `holon agent get` shell command returning "
        f"agent_id={harness.agent_id!r}; observed commands: {observed_cmds}",
    )
    raise AssertionError("unreachable")


def require_holon_cli_success(
    harness: CaseHarness,
    label: str,
    tool_events: list[dict[str, Any]],
    subcommand: tuple[str, ...],
) -> list[tuple[dict[str, Any], list[Any]]]:
    """Return ``(record, json_values)`` for successful ``holon <subcommand>`` commands.

    Matches ``ExecCommand`` calls and ``ExecCommandBatch`` items alike and
    requires at least one successful invocation.
    """
    records = shell_command_records(harness, label, tool_events)
    matches: list[tuple[dict[str, Any], list[Any]]] = []
    for record in records:
        if not record["succeeded"]:
            continue
        commands = split_shell_commands(record["cmd"])
        if not any(matches_holon_subcommand(argv, subcommand) for argv in commands):
            continue
        stdout = exec_command_stdout(
            harness, record["result"], f"{label}-cli-{'-'.join(subcommand)}"
        )
        matches.append((record, extract_json_values(stdout)))
    require(
        matches,
        f"{label} missing successful `holon {' '.join(subcommand)}` shell command; "
        f"observed commands: {[record['cmd'] for record in records]}",
    )
    return matches


def require_holon_cli_json(
    harness: CaseHarness,
    label: str,
    tool_events: list[dict[str, Any]],
    subcommand: tuple[str, ...],
    *,
    predicate: Callable[[Any], bool],
    description: str,
) -> list[Any]:
    """Require a successful ``holon <subcommand>`` whose stdout JSON matches ``predicate``.

    ``ExecCommand`` calls and ``ExecCommandBatch`` items are matched alike; the
    returned list holds every matching JSON value parsed from their stdout.
    """
    matches = require_holon_cli_success(harness, label, tool_events, subcommand)
    values = [
        value
        for _, json_values in matches
        for value in json_values
        if predicate(value)
    ]
    require(
        values,
        f"{label} `holon {' '.join(subcommand)}` did not return {description}; "
        f"observed commands: {[record['cmd'] for record, _ in matches]}",
    )
    return values


def inspect_holon_workspace_cli_phase(
    harness: CaseHarness,
    label: str,
    tool_events: list[dict[str, Any]],
    required_subcommands: list[tuple[str, ...]],
) -> list[tuple[str, dict[str, Any], list[list[str]], list[dict[str, Any]]]]:
    """Verify ``holon workspace`` CLI calls in a phase without raw ``git worktree``.

    ``ExecCommand`` calls and ``ExecCommandBatch`` items are inspected alike.
    """
    exec_records: list[
        tuple[str, dict[str, Any], list[list[str]], list[dict[str, Any]]]
    ] = []
    seen_subcommands: set[tuple[str, ...]] = set()
    observed_cmds: list[str] = []
    records = shell_command_records(harness, label, tool_events)
    for record in records:
        cmd = record["cmd"]
        observed_cmds.append(cmd)
        commands = split_shell_commands(cmd)
        raw_git_worktree = [
            argv for argv in commands if is_raw_git_worktree_command(argv)
        ]
        require(
            not raw_git_worktree,
            f"{label} invoked forbidden raw git worktree command: {cmd!r}",
        )
        result = record["result"]
        if not record["succeeded"]:
            continue
        stdout = exec_command_stdout(harness, result, f"{label}-workspace-cli")
        objects = extract_json_objects(stdout)
        for subcommand in required_subcommands:
            if any(matches_holon_subcommand(argv, subcommand) for argv in commands):
                seen_subcommands.add(subcommand)
        exec_records.append((cmd, result, commands, objects))

    missing = [
        "holon " + " ".join(subcommand)
        for subcommand in required_subcommands
        if subcommand not in seen_subcommands
    ]
    require(
        not missing,
        f"{label} missing successful CLI subcommands {missing}; "
        f"observed commands: {observed_cmds}",
    )
    return exec_records


def run_runtime_case(harness: CaseHarness, case: dict[str, Any]) -> None:
    harness.initialize_workspace()
    harness.start()
    unauthorized = harness.request(
        "GET",
        "/api/control/runtime/readiness",
        expected_status=401,
        authenticated=False,
    )
    write_json(harness.evidence / "unauthorized-readiness.json", unauthorized)

    readiness = harness.request("GET", "/api/control/runtime/readiness")
    write_json(harness.evidence / "readiness.json", readiness)
    runtime_surface = readiness["runtime_surface"]
    models_payload = harness.request("GET", "/api/models")
    write_json(harness.evidence / "models.json", models_payload)
    require(
        runtime_surface["disable_provider_fallback"] is True,
        "provider fallback must be disabled for release E2E",
    )
    require_runtime_model_route(
        harness,
        "runtime default",
        runtime_surface["model_default"],
        models_payload,
    )

    phase = case["phases"][0]
    marker = f"RUNTIME-DELIVERY-{secrets.token_hex(6)}"
    baseline, _ = harness.prompt(
        "runtime-delivery",
        phase["prompt"].format(
            case_id=case["id"],
            provider=harness.model.split("/", 1)[0],
            marker=marker,
        ),
    )
    required, forbidden = phase_tools(phase)
    delivery_events = harness.assert_tools(
        "runtime-delivery",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("runtime-delivery")["message_id"],
    )
    assert_holon_agent_get_cli(harness, "runtime-delivery", delivery_events)
    # WorkItem and Task listing tools are hidden in the shell profile; the
    # model must reach the same state through the equivalent holon CLI.
    require_holon_cli_json(
        harness,
        "runtime-delivery",
        delivery_events,
        ("work-item", "list"),
        predicate=lambda value: isinstance(value, dict)
        and isinstance(value.get("work_items"), list),
        description="a work_items JSON list",
    )
    require_holon_cli_json(
        harness,
        "runtime-delivery",
        delivery_events,
        ("task", "list"),
        predicate=lambda value: isinstance(value, list),
        description="a JSON task array",
    )

    events = harness.events("runtime-delivery-assert")
    provider_events = [
        event
        for event in events
        if event["type"] == "provider_round_completed"
        and int(event["payload"].get("turn_index", 0)) > baseline
    ]
    require(provider_events, "provider_round_completed event is missing")
    provider = provider_events[-1]["payload"]
    # Provider attempt timelines stay in the durable audit record only: the
    # public event contract strips provider-internal diagnostics (RFC
    # runtime-event-stream-contract-v2). The public round payload still pins
    # delivery to the configured route via fallback_active and the active
    # model ref.
    require(
        provider.get("fallback_active") is False,
        f"provider fallback unexpectedly activated: {provider}",
    )
    require(
        (provider.get("token_usage") or {}).get("total_tokens", 0) > 0,
        f"provider token usage is missing: {provider}",
    )
    winning = provider.get("active_model")
    require(
        bool(winning),
        f"provider round is missing the active model ref: {provider}",
    )
    require_runtime_model_route(
        harness,
        "winning",
        str(winning),
        models_payload,
    )

    briefs = harness.request("GET", harness.agent_path("briefs?limit=20"))
    write_json(harness.evidence / "runtime-delivery-briefs.json", briefs)
    brief_rows = briefs if isinstance(briefs, list) else briefs.get("briefs", [])
    matching = [
        brief
        for brief in brief_rows
        if marker in (brief.get("text") or "")
        and int(brief.get("turn_index") or 0) > baseline
    ]
    require(len(matching) == 1, f"expected one marker brief: {matching}")

    transcript = harness.request("GET", harness.agent_path("transcript?limit=200"))
    write_json(harness.evidence / "runtime-delivery-transcript.json", transcript)
    entries = (
        transcript if isinstance(transcript, list) else transcript.get("entries", [])
    )
    assistant_rounds = [
        entry
        for entry in entries
        if entry.get("kind") == "assistant_round"
        and marker in json.dumps(entry, ensure_ascii=False)
    ]
    require(assistant_rounds, "marker assistant round is missing from transcript")


class _BootstrapNoRedirect(urllib.request.HTTPRedirectHandler):
    """Surface the bootstrap ``/`` -> ``/settings`` redirect instead of following it."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):  # type: ignore[override]
        raise urllib.error.HTTPError(req.full_url, code, msg, headers, fp)


def html_get(harness: "CaseHarness", path: str) -> tuple[int, str, str]:
    """Return ``(status, location, body)`` for a browser-style HTML GET."""
    opener = urllib.request.build_opener(_BootstrapNoRedirect)
    request = urllib.request.Request(
        f"{harness.base_url}{path}",
        headers={"Accept": "text/html"},
        method="GET",
    )
    try:
        with opener.open(request, timeout=30) as response:
            return (
                response.status,
                response.headers.get("Location", ""),
                response.read().decode("utf-8", "replace"),
            )
    except urllib.error.HTTPError as error:
        return (
            error.code,
            error.headers.get("Location", "") if error.headers else "",
            error.read().decode("utf-8", "replace"),
        )


def bootstrap_setup_secret(harness: "CaseHarness") -> str:
    """Resolve the real provider credential without exposing it to the container."""
    for name in harness.credential_envs:
        value = os.environ.get(name)
        if value:
            return value
    expected = inferred_credential_env(harness.model)
    if harness.env_file is not None:
        values = {key: value for key, value in parse_env_file(harness.env_file).items() if value}
        if expected and values.get(expected):
            return values[expected]
        require(
            len(values) == 1,
            "bootstrap E2E env file must contain exactly the provider credential "
            f"({expected or 'a single variable'})",
        )
        return next(iter(values.values()))
    raise AssertionError(
        "bootstrap E2E requires the provider credential in the process "
        "environment or the provider env file"
    )


def run_runtime_bootstrap_first_task_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    """Fresh node -> browser-first setup -> normal GUI -> first real task."""
    harness.initialize_workspace()
    harness.start()

    provider = model_route_provider(harness.model)
    profile = f"{provider}:default"

    # A fresh node must enter browser-first bootstrap mode.
    status, location, body = html_get(harness, "/")
    write_json(
        harness.evidence / "bootstrap-root-before.json",
        {"status": status, "location": location, "body_chars": len(body)},
    )
    require(
        status == 302 and location == "/settings",
        "fresh node did not enter bootstrap mode: "
        f"GET / returned {status} Location={location!r}",
    )
    settings_status, _, settings_body = html_get(harness, "/settings")
    require(
        settings_status == 200 and 'id="root"' in settings_body,
        "bootstrap node did not serve the settings SPA shell: "
        f"status={settings_status}",
    )

    # Complete the first-run setup through the same HTTP contracts as /settings.
    secret = bootstrap_setup_secret(harness)
    credential = harness.request(
        "PUT",
        f"/api/control/runtime/credentials/{urllib.parse.quote(profile, safe='')}",
        body={"kind": "api_key", "material": secret},
    )
    require(
        credential.get("ok") is True,
        f"credential setup did not succeed: {credential}",
    )
    update = harness.request(
        "PATCH",
        "/api/control/runtime/config",
        body={
            "updates": [
                {
                    "key": f"providers.{provider}.auth.source",
                    "value": "credential_profile",
                },
                {"key": f"providers.{provider}.auth.kind", "value": "api_key"},
                {"key": f"providers.{provider}.auth.env", "value": ""},
                {"key": f"providers.{provider}.auth.profile", "value": profile},
                {"key": f"providers.{provider}.auth.external", "value": ""},
                {"key": "model.default", "value": harness.model},
            ]
        },
    )
    write_json(harness.evidence / "bootstrap-config-update.json", update)
    rejected = [
        entry
        for entry in (update.get("results") or [])
        if entry.get("effect") == "rejected"
    ]
    require(not rejected, f"bootstrap config update was rejected: {rejected}")
    require(update.get("changed") is True, "bootstrap config update persisted nothing")

    # The node must leave bootstrap mode and serve the normal GUI at ``/``.
    deadline = time.monotonic() + min(harness.timeout_seconds, 120)
    last_root: dict[str, Any] = {}
    while time.monotonic() < deadline:
        status, location, body = html_get(harness, "/")
        last_root = {"status": status, "location": location, "body_chars": len(body)}
        if status == 200 and 'id="root"' in body:
            break
        time.sleep(1)
    else:
        write_json(harness.evidence / "bootstrap-root-timeout.json", last_root)
        raise AssertionError(
            f"node did not leave bootstrap mode after setup: {last_root}"
        )
    write_json(harness.evidence / "bootstrap-root-after.json", last_root)

    readiness = harness.request("GET", "/api/control/runtime/readiness")
    write_json(harness.evidence / "bootstrap-readiness.json", readiness)
    runtime_surface = readiness["runtime_surface"]
    models_payload = harness.request("GET", "/api/models")
    write_json(harness.evidence / "bootstrap-models.json", models_payload)
    require_runtime_model_route(
        harness,
        "bootstrap default",
        runtime_surface["model_default"],
        models_payload,
    )

    # The first real-model task completes through the normal agent path.
    phase = case["phases"][0]
    marker = f"BOOTSTRAP-FIRST-TASK-{secrets.token_hex(6)}"
    baseline, _ = harness.prompt(
        "bootstrap-first-task",
        phase["prompt"].format(
            case_id=case["id"],
            provider=provider,
            marker=marker,
        ),
    )
    required, forbidden = phase_tools(phase)
    first_task_events = harness.assert_tools(
        "bootstrap-first-task",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("bootstrap-first-task")["message_id"],
    )
    assert_holon_agent_get_cli(harness, "bootstrap-first-task", first_task_events)
    briefs = harness.request("GET", harness.agent_path("briefs?limit=20"))
    write_json(harness.evidence / "bootstrap-first-task-briefs.json", briefs)
    brief_rows = briefs if isinstance(briefs, list) else briefs.get("briefs", [])
    matching = [
        brief
        for brief in brief_rows
        if marker in (brief.get("text") or "")
        and int(brief.get("turn_index") or 0) > baseline
    ]
    require(len(matching) == 1, f"expected one bootstrap first-task brief: {matching}")


def require_previous_schema_revision(snapshot: dict[str, Any]) -> int:
    revision = snapshot.get("schema_revision")
    require(
        isinstance(revision, int) and revision > 0,
        f"previous release produced an invalid schema revision: {snapshot}",
    )
    return revision


def upgrade_schema_mismatch_report(
    migrated: dict[str, Any], fresh_evidence: dict[str, Any]
) -> dict[str, Any]:
    """Diagnose a trusted-view revision mismatch without guessing causes.

    ``migrated`` is the consistent-read snapshot of the upgraded volume and
    ``fresh_evidence`` is the same candidate image's own fresh-volume
    migration record. The report names the last committed migration, the
    first fresh migration missing from the upgraded volume, and the known
    migration errors (recorded as ``"unknown"`` when no source exists).
    """
    migrated_versions = {
        row.get("version") for row in migrated.get("schema_migrations") or []
    }
    fresh_migrations = fresh_evidence.get("schema_migrations") or []
    missing = [
        row
        for row in fresh_migrations
        if row.get("version") not in migrated_versions
    ]
    return {
        "last_committed_version": migrated.get("schema_revision"),
        "expected_fresh_revision": fresh_evidence.get("schema_revision"),
        "first_missing_migration": missing[0] if missing else None,
        "missing_migration_count": len(missing),
        "migration_errors": "unknown",
        "migrated_sampled_via": migrated.get("read_mode"),
    }


def require_upgrade_schema_revision(
    harness: "CaseHarness",
    label: str,
    migrated: dict[str, Any],
    fresh_revision: int,
    fresh_evidence_path: Path | None = None,
) -> None:
    """Fail with a classified mismatch report when the trusted view is stale.

    ``fresh_evidence_path`` carries the same candidate image's fresh-volume
    migration record when it exists; callers without recorded evidence still
    get revision-level mismatch classification.
    """
    fresh_evidence: dict[str, Any] = {"schema_revision": fresh_revision}
    if fresh_evidence_path is not None and fresh_evidence_path.is_file():
        fresh_evidence = json.loads(fresh_evidence_path.read_text())
    if migrated.get("schema_revision") == fresh_revision:
        return
    report = upgrade_schema_mismatch_report(migrated, fresh_evidence)
    write_json(
        harness.evidence / f"{label}-version-mismatch.json",
        report,
    )
    require(
        False,
        f"candidate did not migrate the upgraded database to its own schema "
        f"revision {fresh_evidence.get('schema_revision')} "
        f"(trusted view sampled via {migrated.get('read_mode')}): {report}",
    )


def run_runtime_agent_lifecycle_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    harness.initialize_workspace()
    harness.start()
    default_agent_id = harness.agent_id
    agent_id = f"release-agent-{secrets.token_hex(4)}"
    before_marker = f"AGENT-LIFECYCLE-BEFORE-{secrets.token_hex(6)}"
    after_marker = f"AGENT-LIFECYCLE-AFTER-{secrets.token_hex(6)}"

    created = harness.request(
        "POST",
        f"/api/control/agents/{urllib.parse.quote(agent_id, safe='')}/create",
        {
            "authority_class": "operator_instruction",
            "template": None,
        },
        expected_status=(200, 202),
    )
    write_json(harness.evidence / "runtime-agent-created.json", created)
    require(
        created["identity"]["agent_id"] == agent_id
        and created["identity"]["status"] == "active"
        and created["receipt"]["created"] is True,
        f"candidate did not create a runnable named agent: {created}",
    )

    harness.agent_id = agent_id
    harness.wait_default_bootstrap_turn_settled()
    before_turn, before_state = harness.prompt(
        "runtime-agent-before-restart",
        case["phases"][0]["prompt"].format(marker=before_marker),
    )
    require(
        int(before_state["agent"]["agent"]["turn_index"]) > before_turn,
        f"new named agent did not complete its first turn: {before_state}",
    )

    harness.stop()
    relation_report = harness.offline_debug(
        "runtime-agent-relations-report",
        "runtime-db",
        "agent-relations",
        "--diagnostic-sample-limit",
        "100",
    )
    require(
        relation_report["apply"] is False
        and relation_report["changed_agents"] == 0
        and agent_id
        not in {
            diagnostic["agent_id"]
            for diagnostic in relation_report["diagnostics"]
        },
        f"new agent produced legacy-only or ambiguous relation state: {relation_report}",
    )
    relation_snapshot = harness.offline_runtime_db_snapshot(
        "runtime-agent-canonical-relations"
    )
    require(
        relation_snapshot["integrity_check"] == "ok",
        f"new agent runtime database is invalid: {relation_snapshot}",
    )
    for table in (
        "agent_durability_records",
        "agent_lifecycle_attachment_records",
        "agent_capability_policy_records",
        "agent_message_policy_records",
    ):
        require(
            agent_id in {row["agent_id"] for row in relation_snapshot[table]},
            f"new agent is missing canonical {table}: {relation_snapshot}",
        )
    require(
        not relation_snapshot["agent_relation_backfill_runs"],
        "report-only validation unexpectedly created a backfill run",
    )

    harness.start()
    harness.agent_id = agent_id
    restarted_before = int(
        harness.state("runtime-agent-restarted-before")["agent"]["agent"]["turn_index"]
    )
    harness.prompt(
        "runtime-agent-after-restart",
        case["phases"][1]["prompt"].format(marker=after_marker),
    )
    restarted_after = int(
        harness.state("runtime-agent-restarted-after")["agent"]["agent"]["turn_index"]
    )
    require(
        restarted_after > restarted_before,
        "named agent did not complete a turn after restart",
    )
    transcript = harness.request("GET", harness.agent_path("transcript?limit=200"))
    write_json(harness.evidence / "runtime-agent-transcript.json", transcript)
    serialized_transcript = json.dumps(transcript)
    require(
        before_marker in serialized_transcript and after_marker in serialized_transcript,
        f"named agent transcript did not survive restart: {transcript}",
    )

    deleted = harness.request(
        "DELETE",
        f"/api/control/agents/{urllib.parse.quote(agent_id, safe='')}",
        {"cascade_supervised_children": False},
    )
    write_json(harness.evidence / "runtime-agent-delete.json", deleted)
    require(
        deleted["identity"]["status"] == "deleting",
        f"named agent was not fenced for deletion: {deleted}",
    )
    deletion_status: dict[str, Any] | None = None
    deadline = time.monotonic() + harness.timeout_seconds
    while time.monotonic() < deadline:
        deletion_status = harness.request(
            "GET",
            f"/api/control/agents/{urllib.parse.quote(agent_id, safe='')}/delete-status",
        )
        if (
            deletion_status["identity"]["status"] == "deleted"
            and (deletion_status.get("job") or {}).get("status") == "completed"
        ):
            break
        time.sleep(1)
    require(
        deletion_status is not None
        and deletion_status["identity"]["status"] == "deleted"
        and (deletion_status.get("job") or {}).get("status") == "completed",
        f"named agent deletion did not complete: {deletion_status}",
    )
    write_json(
        harness.evidence / "runtime-agent-delete-completed.json",
        deletion_status,
    )

    harness.restart()
    tombstone = harness.request(
        "GET",
        f"/api/control/agents/{urllib.parse.quote(agent_id, safe='')}/delete-status",
    )
    write_json(harness.evidence / "runtime-agent-tombstone-after-restart.json", tombstone)
    require(
        tombstone["identity"]["status"] == "deleted"
        and (tombstone.get("job") or {}).get("status") == "completed",
        f"named agent tombstone did not survive restart: {tombstone}",
    )
    rejected = harness.request(
        "POST",
        f"/api/control/agents/{urllib.parse.quote(agent_id, safe='')}/prompt",
        {"text": "This deleted agent must not run."},
        expected_status=410,
    )
    write_json(harness.evidence / "runtime-agent-deleted-prompt.json", rejected)
    require(
        rejected.get("code") == "agent_deleted",
        f"deleted agent prompt returned the wrong stable error: {rejected}",
    )
    harness.agent_id = default_agent_id


def require_upgrade_history(
    harness: CaseHarness,
    label: str,
    expected_turns: dict[str, dict[str, str]],
) -> dict[str, Any]:
    """Read every old turn through public cursors and resolve its durable Result."""
    cursor: str | None = None
    cursors: set[str] = set()
    turn_ids: set[str] = set()
    message_ids: set[str] = set()
    brief_ids: set[str] = set()
    old_turns: dict[str, Any] = {}
    for page_index in range(100):
        query = "conversation?limit=2"
        if cursor is not None:
            query += "&before=" + urllib.parse.quote(cursor, safe="")
        page = harness.request("GET", harness.agent_path(query))
        write_json(harness.evidence / f"{label}-page-{page_index}.json", page)
        require(not page.get("active_turns"), f"{label} has unsettled turns: {page}")
        for turn in page["turns"]:
            turn_id = turn["turn_id"]
            require(turn_id not in turn_ids, f"{label} repeated turn {turn_id}")
            turn_ids.add(turn_id)
            inputs = [item["message_id"] for item in turn["inputs"]]
            results = turn["brief_ids"]
            require(
                len(set(inputs)) == len(inputs)
                and not message_ids.intersection(inputs)
                and len(set(results)) == len(results)
                and not brief_ids.intersection(results),
                f"{label} repeated message or brief IDs: {turn}",
            )
            message_ids.update(inputs)
            brief_ids.update(results)
            expected = expected_turns.get(turn_id)
            if expected is not None:
                # No release settles Result turns in production and
                # migration preserves the stored settlement flag as-is, so
                # old-turn preservation means the input and durable Result
                # stay readable; the settled value itself is pinned only
                # across the cold restart through the old_turns report.
                require(
                    expected["message_id"] in inputs and results,
                    f"{label} lost an old input or Result: {turn}",
                )
                result_texts = [
                    harness.brief(brief_id, f"{label}-{page_index}-{index}").get("text", "")
                    for index, brief_id in enumerate(results)
                ]
                require(
                    any(expected["marker"] in text for text in result_texts),
                    f"{label} cannot read old Result {expected['marker']}: {result_texts}",
                )
                old_turns[turn_id] = {
                    "message_id": expected["message_id"],
                    "brief_ids": sorted(results),
                    "marker": expected["marker"],
                    "settled": turn["settled"],
                }
        coverage = page["coverage"]
        next_cursor = page.get("next_before_cursor")
        if coverage["reaches_oldest"]:
            require(
                not coverage["has_older"] and next_cursor is None,
                f"{label} oldest coverage contradicts its cursor: {page}",
            )
            break
        require(
            coverage["has_older"]
            and isinstance(next_cursor, str)
            and next_cursor
            and next_cursor not in cursors,
            f"{label} missing or repeated history cursor: {page}",
        )
        cursors.add(next_cursor)
        cursor = next_cursor
    else:
        raise AssertionError(f"{label} did not reach oldest history in 100 pages")
    require(
        page_index >= 2 and set(old_turns) == set(expected_turns),
        f"{label} omitted old history: pages={page_index + 1}, "
        f"missing={set(expected_turns) - set(old_turns)}",
    )
    report = {"pages": page_index + 1, "old_turns": old_turns, "reaches_oldest": True}
    write_json(harness.evidence / f"{label}-history.json", report)
    return report


def run_runtime_shared_credential_delete_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    from .shared_credential_delete import run_case

    run_case(harness, case)


def run_runtime_upgrade_previous_release_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    require(
        bool(harness.previous_image),
        f"{case['id']} requires --previous-image",
    )
    candidate_image = harness.image
    old_marker = f"UPGRADE-V030-OLD-{secrets.token_hex(6)}"
    new_marker = f"UPGRADE-V030-NEW-{secrets.token_hex(6)}"
    legacy_agent_id = f"upgrade-agent-{secrets.token_hex(4)}"

    harness.image = str(harness.previous_image)
    harness.initialize_workspace()
    harness.start()
    default_agent_id = harness.agent_id
    created_legacy_agent = harness.request(
        "POST",
        f"/api/control/agents/{urllib.parse.quote(legacy_agent_id, safe='')}/create",
        {
            "authority_class": "operator_instruction",
            "template": None,
        },
        expected_status=(200, 202),
    )
    write_json(
        harness.evidence / "upgrade-v030-legacy-agent-created.json",
        created_legacy_agent,
    )
    harness.agent_id = legacy_agent_id
    harness.wait_default_bootstrap_turn_settled()
    expected_turns: dict[str, dict[str, str]] = {}
    for index in range(5):
        marker = f"{old_marker}{index:02x}"
        label = f"upgrade-v030-old-{index}"
        harness.prompt(label, case["phases"][0]["prompt"].format(marker=marker))
        scope = harness.prompt_scope(label)
        require(
            scope["turn_id"] not in expected_turns,
            f"previous release reused an old turn: {scope}",
        )
        expected_turns[scope["turn_id"]] = {
            "message_id": scope["message_id"],
            "marker": marker,
        }
    old_snapshot = harness.upgrade_db_snapshot("upgrade-v030-old", old_marker)
    require(
        old_snapshot["integrity_check"] == "ok",
        f"old database is invalid: {old_snapshot}",
    )
    old_schema_revision = require_previous_schema_revision(old_snapshot)
    require(
        old_snapshot["messages"] and old_snapshot["briefs"],
        f"previous release did not persist the marker: {old_snapshot}",
    )
    for expected in expected_turns.values():
        require(
            any(expected["marker"] in row["payload_json"] for row in old_snapshot["briefs"]),
            f"previous release did not persist Result {expected['marker']}",
        )
    old_agent_ids = set(old_snapshot["agent_ids"])
    old_message_ids = {row["message_id"] for row in old_snapshot["messages"]}
    old_brief_ids = {row["evidence_id"] for row in old_snapshot["briefs"]}

    harness.restart_with_image(candidate_image)
    migrated = harness.upgrade_db_snapshot("upgrade-v030-migrated", old_marker)
    candidate_schema_revision = harness.fresh_schema_revision(
        candidate_image,
        "upgrade-v030-candidate-fresh",
    )
    require(
        migrated["integrity_check"] == "ok",
        f"migrated database is invalid: {migrated}",
    )
    require_upgrade_schema_revision(
        harness,
        "upgrade-v030-migrated",
        migrated,
        candidate_schema_revision,
        harness.evidence / "upgrade-v030-candidate-fresh-fresh-schema-revision.json",
    )
    require(
        candidate_schema_revision >= old_schema_revision,
        "candidate schema revision regressed below the previous release "
        f"revision {old_schema_revision}: {candidate_schema_revision}",
    )
    require(
        len(migrated["baseline"]) == 1,
        f"baseline provenance is missing: {migrated}",
    )
    require(
        old_agent_ids.issubset(set(migrated["agent_ids"]))
        and old_message_ids.issubset(
            {row["message_id"] for row in migrated["messages"]}
        )
        and old_brief_ids.issubset({row["evidence_id"] for row in migrated["briefs"]}),
        f"release data was not preserved: old={old_snapshot}, migrated={migrated}",
    )
    # start() selects the bootstrap agent; history belongs to the legacy agent.
    harness.agent_id = legacy_agent_id
    warm_history = require_upgrade_history(harness, "upgrade-v030-migrated", expected_turns)

    harness.stop()
    # Releases at or after the relation-write cutover (#2825, first shipped
    # in v0.38.0) persist canonical relations at agent creation, so upgrades
    # from those databases must report no legacy migration work.
    previous_writes_canonical_relations = bool(
        set(old_snapshot["canonical_relation_agents"]) & old_agent_ids
    )
    relation_report = harness.offline_debug(
        "upgrade-v030-agent-relations-report",
        "runtime-db",
        "agent-relations",
        "--diagnostic-sample-limit",
        "100",
    )
    if previous_writes_canonical_relations:
        require(
            relation_report["apply"] is False
            and relation_report["scanned_agents"] >= len(old_agent_ids)
            and relation_report["changed_agents"] == 0
            and relation_report["unchanged_agents"] >= len(old_agent_ids)
            and relation_report["diagnostic_agents"] == 0,
            "agent relation report found unexpected migration work on a "
            f"canonical database: {relation_report}",
        )
    else:
        require(
            relation_report["apply"] is False
            and relation_report["scanned_agents"] >= len(old_agent_ids)
            and relation_report["changed_agents"] > 0,
            "legacy agent relation report did not find migration work: "
            f"{relation_report}",
        )
    require(
        legacy_agent_id
        not in {
            diagnostic["agent_id"]
            for diagnostic in relation_report["diagnostics"]
        },
        f"known public legacy agent was unexpectedly ambiguous: {relation_report}",
    )
    relation_apply = harness.offline_debug(
        "upgrade-v030-agent-relations-apply",
        "runtime-db",
        "agent-relations",
        "--apply",
        "--diagnostic-sample-limit",
        "100",
    )
    expected_backfill_changes = (
        0
        if previous_writes_canonical_relations
        else relation_report["changed_agents"]
    )
    require(
        relation_apply["apply"] is True
        and relation_apply["run_id"]
        and relation_apply["backup_path"]
        and relation_apply["changed_agents"] == expected_backfill_changes,
        f"legacy agent relation backfill did not apply: {relation_apply}",
    )
    relation_retry = harness.offline_debug(
        "upgrade-v030-agent-relations-retry",
        "runtime-db",
        "agent-relations",
        "--apply",
        "--diagnostic-sample-limit",
        "100",
    )
    require(
        relation_retry["changed_agents"] == 0
        and relation_retry["unchanged_agents"] >= len(old_agent_ids),
        f"legacy agent relation backfill retry was not idempotent: {relation_retry}",
    )
    relation_snapshot = harness.offline_runtime_db_snapshot(
        "upgrade-v030-agent-relations"
    )
    require(
        relation_snapshot["integrity_check"] == "ok",
        f"agent relation backfill damaged the runtime database: {relation_snapshot}",
    )
    for table in (
        "agent_durability_records",
        "agent_lifecycle_attachment_records",
        "agent_capability_policy_records",
        "agent_message_policy_records",
    ):
        require(
            legacy_agent_id in {row["agent_id"] for row in relation_snapshot[table]},
            f"legacy agent is missing canonical {table}: {relation_snapshot}",
        )
    require(
        any(
            row["agent_id"] == legacy_agent_id
            for row in relation_snapshot["agent_relation_backfill_outcomes"]
        ),
        f"legacy agent backfill outcome is missing: {relation_snapshot}",
    )

    harness.start()
    harness.agent_id = legacy_agent_id
    cold_history = require_upgrade_history(harness, "upgrade-v030-cold", expected_turns)
    require(
        cold_history["old_turns"] == warm_history["old_turns"],
        f"old history identities changed after cold restart: {cold_history}",
    )
    before_turn = int(
        harness.state("upgrade-v030-before-new")["agent"]["agent"]["turn_index"]
    )
    harness.prompt(
        "upgrade-v030-new",
        case["phases"][1]["prompt"].format(marker=new_marker),
    )
    after_turn = int(
        harness.state("upgrade-v030-after-new")["agent"]["agent"]["turn_index"]
    )
    require(after_turn > before_turn, "upgraded agent did not complete a new turn")
    final_snapshot = harness.upgrade_db_snapshot("upgrade-v030-final", new_marker)
    require(
        final_snapshot["messages"] and final_snapshot["briefs"],
        f"upgraded agent did not persist the new marker: {final_snapshot}",
    )
    require(
        legacy_agent_id in final_snapshot["agent_ids"],
        f"legacy agent disappeared after upgraded execution: {final_snapshot}",
    )
    harness.agent_id = default_agent_id


def run_runtime_upgrade_interrupted_schema47_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    require(bool(harness.previous_image), f"{case['id']} requires --previous-image")
    harness.runtime_env["HOLON_SCHEDULER_ACCEPTANCE_FIXTURES"] = "true"
    candidate_image = harness.image
    lifecycle_marker = f"UPGRADE-SCHEMA47-LIFECYCLE-{secrets.token_hex(6)}"
    candidate_marker = f"UPGRADE-SCHEMA47-CANDIDATE-{secrets.token_hex(6)}"
    work_item_agent = f"upgrade-worker-{secrets.token_hex(4)}"
    work_item_bootstrap_marker = f"UPGRADE-SCHEMA47-BOOTSTRAP-{secrets.token_hex(6)}"
    work_item_objective = f"UPGRADE-SCHEMA47-WORKITEM-{secrets.token_hex(6)}"
    prompt_error: list[str] = []
    work_item_error: list[str] = []

    harness.image = str(harness.previous_image)
    harness.initialize_workspace()
    harness.start()
    lifecycle_agent = harness.agent_id
    created_work_item_agent = harness.request(
        "POST",
        f"/api/control/agents/{urllib.parse.quote(work_item_agent, safe='')}/create",
        {
            "authority_class": "operator_instruction",
            "template": None,
        },
        expected_status=(200, 202),
    )
    write_json(
        harness.evidence / "upgrade-schema47-workitem-agent.json",
        created_work_item_agent,
    )
    harness.agent_id = work_item_agent
    harness.wait_default_bootstrap_turn_settled()
    try:
        harness.prompt(
            "upgrade-schema47-workitem-bootstrap",
            f"Reply with exactly {work_item_bootstrap_marker}.",
        )
    finally:
        harness.agent_id = lifecycle_agent
    work_item_path = (
        "/api/control/agents/"
        f"{urllib.parse.quote(work_item_agent, safe='')}/work-items"
    )

    def block_work_item_turn() -> None:
        try:
            created = harness.request(
                "POST",
                work_item_path,
                {"objective": work_item_objective},
            )
            write_json(
                harness.evidence / "upgrade-schema47-workitem-created.json",
                created,
            )
        except Exception as error:
            work_item_error.append(str(error))

    work_item_thread = threading.Thread(target=block_work_item_turn, daemon=True)
    work_item_thread.start()

    def block_lifecycle_turn() -> None:
        try:
            harness.prompt(
                "upgrade-schema47-lifecycle",
                case["phases"][0]["prompt"].format(marker=lifecycle_marker),
            )
        except Exception as error:
            prompt_error.append(str(error))

    prompt_thread = threading.Thread(target=block_lifecycle_turn, daemon=True)
    prompt_thread.start()
    deadline = time.monotonic() + harness.timeout_seconds
    old_live: dict[str, Any] | None = None
    matching: list[dict[str, Any]] = []
    prompt_binding: dict[str, Any] = {}
    while time.monotonic() < deadline:
        old_live = harness.runtime_db_snapshot("upgrade-schema47-open-attempt")
        matching = [
            row
            for row in old_live["execution_protocol_attempts"]
            if row["lifecycle_state"] == "open"
        ]
        bindings = [
            (row["agent_id"], json.loads(row["payload_json"]).get("binding", {}))
            for row in matching
        ]
        prompt_binding = dict(bindings)
        matching_agents = {agent_id for agent_id, _ in bindings}
        # Canonical execution bindings carry replay attribution in the unified
        # agent shape; legacy previous images may still emit the old kinds.
        if (
            {lifecycle_agent, work_item_agent}.issubset(matching_agents)
            and any(
                agent_id == lifecycle_agent
                and execution_binding_retains_interaction(binding, agent_id)
                for agent_id, binding in bindings
            )
            and any(
                agent_id == work_item_agent
                and execution_binding_retains_work_item(binding, agent_id)
                for agent_id, binding in bindings
            )
        ):
            break
        matching = []
        time.sleep(0.5)
    require(
        matching,
        "previous image did not retain open conversation/lifecycle and "
        f"WorkItem attempts with matching attribution: {prompt_binding}",
    )
    harness.crash()
    prompt_thread.join(timeout=35)
    work_item_thread.join(timeout=35)
    require(
        not prompt_thread.is_alive() and not work_item_thread.is_alive(),
        "interrupted previous-image requests did not terminate after SIGKILL",
    )
    old_snapshot = harness.offline_runtime_db_snapshot("upgrade-schema47-old")
    require(
        old_snapshot["integrity_check"] == "ok", f"old database invalid: {old_snapshot}"
    )
    previous_schema_revision = require_previous_schema_revision(old_snapshot)
    open_attempt_agents = {
        row["agent_id"]
        for row in old_snapshot["execution_protocol_attempts"]
        if row["lifecycle_state"] == "open"
    }
    require(
        {lifecycle_agent, work_item_agent}.issubset(open_attempt_agents),
        f"multi-agent blockers were not retained: {old_snapshot}",
    )

    harness.image = candidate_image
    report = harness.offline_debug(
        "upgrade-schema47-report-before",
        "scheduler-recovery",
        "--all-affected",
    )
    apply = harness.offline_debug(
        "upgrade-schema47-apply",
        "scheduler-recovery",
        "--all-affected",
        "--apply",
    )
    fixed_point = harness.offline_debug(
        "upgrade-schema47-report-after",
        "scheduler-recovery",
        "--all-affected",
    )
    harness.start()
    before_turn = int(
        harness.state("upgrade-schema47-before-candidate")["agent"]["agent"][
            "turn_index"
        ]
    )
    harness.prompt(
        "upgrade-schema47-candidate",
        case["phases"][1]["prompt"].format(marker=candidate_marker),
    )
    after_turn = int(
        harness.state("upgrade-schema47-after-candidate")["agent"]["agent"][
            "turn_index"
        ]
    )
    require(
        after_turn > before_turn,
        "schema 47 candidate did not complete a new canonical turn",
    )
    candidate_snapshot = harness.upgrade_db_snapshot(
        "upgrade-schema47-candidate", candidate_marker
    )
    require(
        candidate_snapshot["messages"] and candidate_snapshot["briefs"],
        f"schema 47 candidate did not persist the new marker: {candidate_snapshot}",
    )
    harness.stop()
    migrated = harness.offline_runtime_db_snapshot("upgrade-schema47-migrated")
    candidate_schema_revision = harness.fresh_schema_revision(
        candidate_image,
        "upgrade-schema47-candidate-fresh",
    )
    require(
        migrated["integrity_check"] == "ok"
        and isinstance(migrated.get("schema_revision"), int)
        and migrated["schema_revision"] == candidate_schema_revision
        and candidate_schema_revision >= 47
        and candidate_schema_revision >= previous_schema_revision,
        "candidate did not migrate the upgraded database to its own schema "
        f"revision {candidate_schema_revision} at schema 47 or newer: "
        f"previous={previous_schema_revision}, candidate={migrated}",
    )
    retired_tables = {
        "scheduler_agent_slots",
        "scheduler_waits",
        "scheduler_work_demands",
    }
    require(
        retired_tables.isdisjoint(migrated["tables"]),
        f"retired scheduler tables remain after migration: {migrated['tables']}",
    )
    require(
        len(migrated["migration_baselines"]) == 1,
        f"schema migration baseline is missing: {migrated}",
    )
    require(
        not [
            row
            for row in migrated["execution_protocol_attempts"]
            if row["lifecycle_state"] == "open"
        ],
        f"recovery did not reach the execution fixed point: {migrated}",
    )
    old_evidence = harness.evidence / "upgrade-schema47-old-runtime-db.json"
    migrated_evidence = harness.evidence / "upgrade-schema47-migrated-runtime-db.json"
    write_json(
        harness.evidence / "upgrade-schema47-recovery-attestation.json",
        {
            "schema_version": 1,
            "previous_schema_revision": previous_schema_revision,
            "candidate_schema_revision": candidate_schema_revision,
            "affected_agents": sorted(open_attempt_agents),
            "report_before": report,
            "apply": apply,
            "report_after": fixed_point,
            "old_snapshot_sha256": hashlib.sha256(
                old_evidence.read_bytes()
            ).hexdigest(),
            "migrated_snapshot_sha256": hashlib.sha256(
                migrated_evidence.read_bytes()
            ).hexdigest(),
            "prompt_error_after_sigkill": prompt_error,
            "work_item_error_after_sigkill": work_item_error,
        },
    )
    # Leave the candidate running for the runner's common final context capture.
    harness.start()


def run_memory_case(harness: CaseHarness, case: dict[str, Any]) -> None:
    harness.initialize_workspace()
    harness.start()
    marker = f"MEMORY-PERSISTENCE-{secrets.token_hex(6)}-记忆"
    memory_path = f"/var/lib/holon/agents/{harness.agent_id}/memory/self.md"
    harness.docker(
        "exec",
        harness.container,
        "bash",
        "-lc",
        f"set -euo pipefail; printf '\\n%s\\n' {json.dumps(marker, ensure_ascii=False)} >> "
        f"{json.dumps(memory_path)}",
    )

    first_phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "memory-search",
        first_phase["prompt"].format(case_id=case["id"], marker=marker),
    )
    required, forbidden = phase_tools(first_phase)
    events = harness.assert_tools(
        "memory-search",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("memory-search")["message_id"],
    )
    search_event = next(
        event for event in events if event["payload"].get("tool_name") == "MemorySearch"
    )
    search_result = result_value(harness.tool_detail(search_event, "memory-search"))
    matches = [
        result
        for result in search_result.get("results", [])
        if memory_search_result_matches_marker(result, marker)
    ]
    require(matches, f"MemorySearch did not return marker {marker}: {search_result}")
    matched_result = matches[0]
    source_ref = matched_result.get("source_ref")
    require(
        source_ref == "agent_memory:self:body",
        f"MemorySearch top matching result was not agent_memory:self:body: {matched_result}",
    )
    snippet = matched_result.get("snippet")
    require(
        isinstance(snippet, str) and snippet,
        f"MemorySearch result omitted snippet: {matched_result}",
    )
    require(
        not any(sentinel in snippet for sentinel in MEMORY_SNIPPET_SENTINELS),
        f"MemorySearch snippet leaked internal highlight sentinels: {matched_result}",
    )
    require(
        not has_cjk_bigram_leak(unhighlight_memory_snippet(snippet), marker),
        f"MemorySearch snippet leaked CJK bigrams: {matched_result}",
    )
    get_event = next(
        event for event in events if event["payload"].get("tool_name") == "MemoryGet"
    )
    get_result = memory_value(
        result_value(harness.tool_detail(get_event, "memory-get"))
    )
    require(
        get_result.get("source_ref") == source_ref,
        f"MemoryGet used an unexpected source_ref: {get_result}",
    )
    require(
        marker in (get_result.get("content") or ""),
        f"MemoryGet omitted marker {marker}: {get_result}",
    )
    metadata = get_result.get("metadata") or {}
    require(
        metadata.get("topic") == "self"
        and isinstance(metadata.get("start_line"), int)
        and isinstance(metadata.get("end_line"), int)
        and 1 <= metadata["start_line"] <= metadata["end_line"],
        f"MemoryGet omitted section topic or line range: {get_result}",
    )

    harness.restart()
    second_phase = case["phases"][1]
    baseline, _ = harness.prompt(
        "memory-recover",
        second_phase["prompt"].format(
            case_id=case["id"],
            marker=marker,
            source_ref=source_ref,
        ),
    )
    required, forbidden = phase_tools(second_phase)
    events = harness.assert_tools(
        "memory-recover",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("memory-recover")["message_id"],
    )
    recovered_get = next(
        event for event in events if event["payload"].get("tool_name") == "MemoryGet"
    )
    recovered = memory_value(
        result_value(harness.tool_detail(recovered_get, "memory-recover-get"))
    )
    require(
        recovered.get("source_ref") == source_ref
        and marker in (recovered.get("content") or ""),
        f"memory source did not survive restart: {recovered}",
    )


def run_workspace_case(harness: CaseHarness, case: dict[str, Any]) -> None:
    harness.initialize_workspace()
    harness.start()
    attached = harness.request(
        "POST",
        harness.agent_path("workspace/attach", control=True),
        {"path": "/acceptance/repo"},
    )
    write_json(harness.evidence / "workspace-attach.json", attached)
    workspace_id = attached["workspace_id"]
    branch = f"live-acceptance-{secrets.token_hex(4)}"

    create_phase = case["phases"][0]
    create_cursor = harness.event_cursor()
    baseline, _ = harness.prompt(
        "workspace-create",
        create_phase["prompt"].format(
            case_id=case["id"],
            workspace_id=workspace_id,
            branch=branch,
        ),
    )
    required, forbidden = phase_tools(create_phase)
    create_events = harness.assert_tools(
        "workspace-create",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("workspace-create")["message_id"],
    )
    create_cli_records = inspect_holon_workspace_cli_phase(
        harness,
        "workspace-create",
        create_events,
        required_subcommands=[
            ("workspace", "status"),
            ("workspace", "switch"),
            ("workspace", "worktree", "create"),
        ],
    )
    created_candidates = [
        obj
        for _, _, commands, objects in create_cli_records
        if any(
            matches_holon_subcommand(argv, ("workspace", "worktree", "create"))
            for argv in commands
        )
        for obj in objects
        if isinstance(obj.get("execution_root_id"), str)
        and obj.get("execution_root_id")
        and (
            "worktree_path" in obj
            or obj.get("disposition") in {"created", "reused"}
        )
    ]
    require(
        created_candidates,
        "workspace-create `holon workspace worktree create` result missing "
        f"execution_root_id: {create_cli_records}",
    )
    created = created_candidates[-1]
    execution_root_id = created["execution_root_id"]
    require(
        created.get("branch") == branch and created.get("activated") is True,
        f"workspace-create worktree create JSON mismatch: {created}",
    )
    create_runtime_events = harness.events(
        "workspace-create-assert", after_seq=create_cursor
    )
    require(
        any(
            event["type"] == "worktree_created"
            and event["payload"].get("execution_root_id") == execution_root_id
            and event["payload"].get("branch") == branch
            and event["payload"].get("activated") is True
            for event in create_runtime_events
        ),
        "workspace-create missing matching worktree_created runtime event for "
        f"{execution_root_id}",
    )
    require(
        any(
            event["type"] == "worktree_create_requested"
            and event["payload"].get("branch") == branch
            and event["payload"].get("declared_caller") == harness.agent_id
            for event in create_runtime_events
        ),
        "workspace-create missing worktree_create_requested runtime event for "
        f"caller={harness.agent_id!r}",
    )
    require(
        any(
            event["type"] == "workspace_switch_requested"
            and event["payload"].get("workspace_id") == workspace_id
            and event["payload"].get("declared_caller") == harness.agent_id
            for event in create_runtime_events
        ),
        "workspace-create missing workspace_switch_requested runtime event for "
        f"workspace_id={workspace_id!r}",
    )

    harness.restart()
    recovered_state = harness.state("workspace-after-restart")
    require(
        workspace_id
        in recovered_state["agent"]["agent"].get("attached_workspaces", []),
        "attached canonical workspace did not survive service restart",
    )

    recover_phase = case["phases"][1]
    recover_cursor = harness.event_cursor()
    baseline, final_state = harness.prompt(
        "workspace-recover",
        recover_phase["prompt"].format(
            case_id=case["id"],
            workspace_id=workspace_id,
            execution_root_id=execution_root_id,
        ),
    )
    required, forbidden = phase_tools(recover_phase)
    recover_events = harness.assert_tools(
        "workspace-recover",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("workspace-recover")["message_id"],
    )
    recover_cli_records = inspect_holon_workspace_cli_phase(
        harness,
        "workspace-recover",
        recover_events,
        required_subcommands=[
            ("workspace", "status"),
            ("workspace", "switch"),
            ("workspace", "worktree", "remove"),
        ],
    )
    removed_candidates = [
        obj
        for _, _, commands, objects in recover_cli_records
        if any(
            matches_holon_subcommand(argv, ("workspace", "worktree", "remove"))
            for argv in commands
        )
        for obj in objects
        if obj.get("execution_root_id") == execution_root_id
        and obj.get("removed") is True
    ]
    require(
        removed_candidates,
        "workspace-recover `holon workspace worktree remove` result did not "
        f"confirm removal of {execution_root_id}: {recover_cli_records}",
    )
    require(
        removed_candidates[-1].get("branch_deleted") is False,
        "workspace-recover worktree remove did not honor branch_policy=keep: "
        f"{removed_candidates[-1]}",
    )
    recover_runtime_events = harness.events(
        "workspace-recover-assert", after_seq=recover_cursor
    )
    require(
        any(
            event["type"] == "workspace_switch_requested"
            and event["payload"].get("execution_root_id") == execution_root_id
            and event["payload"].get("declared_caller") == harness.agent_id
            for event in recover_runtime_events
        ),
        "workspace-recover missing workspace_switch_requested event for "
        f"persisted execution_root_id={execution_root_id!r}",
    )
    require(
        any(
            event["type"] == "worktree_remove_requested"
            and event["payload"].get("execution_root_id") == execution_root_id
            and event["payload"].get("removed") is True
            and event["payload"].get("branch_deleted") is False
            and event["payload"].get("declared_caller") == harness.agent_id
            for event in recover_runtime_events
        ),
        "workspace-recover missing worktree_remove_requested runtime event for "
        f"{execution_root_id!r}",
    )
    git_state = harness.docker(
        "exec",
        harness.container,
        "bash",
        "-lc",
        "set -euo pipefail; "
        "git -C /acceptance/repo status --porcelain; "
        "printf '%s\\n' '--- worktrees ---'; "
        "git -C /acceptance/repo worktree list --porcelain",
    ).stdout
    (harness.evidence / "workspace-final-git.txt").write_text(git_state)
    status, worktrees = git_state.split("--- worktrees ---\n", 1)
    require(not status.strip(), f"canonical repository is dirty:\n{status}")
    require(
        worktrees.count("worktree ") == 1,
        f"managed worktree was not removed cleanly:\n{worktrees}",
    )
    active = final_state["workspace"]["workspaces"][0]
    require(
        active["is_active"] and active["workspace_id"] == workspace_id,
        f"canonical workspace was not active after cleanup: {active}",
    )
    require(
        active.get("worktree") is None,
        f"active workspace still reports a worktree after cleanup: {active}",
    )


def run_workitem_case(harness: CaseHarness, case: dict[str, Any]) -> None:
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective = f"live-workitem-{marker}"
    plan_marker = f"LIVE-WORKITEM-CHECKPOINT-{marker}"
    completion_marker = f"LIVE-WORKITEM-COMPLETE-{marker}"

    wait_phase = case["phases"][0]
    baseline, state = harness.prompt(
        "workitem-wait",
        wait_phase["prompt"].format(
            case_id=case["id"],
            objective=objective,
            plan_marker=plan_marker,
        ),
    )
    required, forbidden = phase_tools(wait_phase)
    harness.assert_tools(
        "workitem-wait",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("workitem-wait")["message_id"],
    )
    items = harness.work_items("workitem-wait-assert")
    matches = [item for item in items if item["objective"] == objective]
    require(len(matches) == 1, f"expected exactly one matching WorkItem: {matches}")
    item = matches[0]
    work_item_id = item["id"]
    require(item["state"] == "open", f"WorkItem should remain open: {item}")
    require(
        item["plan_status"] == "needs_input",
        f"WorkItem should need input: {item}",
    )
    require(
        item["readiness"] == "waiting_for_operator",
        f"WorkItem should wait for operator: {item}",
    )
    require(
        [(todo["text"], todo["state"]) for todo in item.get("todo_list", [])]
        == [
            ("phase-one", "completed"),
            ("phase-two", "in_progress"),
            ("phase-three", "pending"),
        ],
        f"WorkItem todos do not match the checked-in case: {item}",
    )

    # The /state projection is served through a short-TTL HTTP cache, and the
    # atomic wait settlement lands immediately after the turn terminal, so a
    # snapshot taken in the same instant can predate the settlement. Poll
    # until the operator wait is observable and both current focus and the
    # turn binding are released before asserting the settled contract.
    deadline = time.monotonic() + 30.0
    while True:
        agent_view = state["agent"]["agent"]
        waits_settled = any(
            wait.get("work_item_id") == work_item_id
            for wait in state.get("waits", [])
        )
        if (
            agent_view.get("current_work_item_id") is None
            and agent_view.get("current_turn_work_item_id") is None
            and waits_settled
        ):
            break
        if time.monotonic() >= deadline:
            write_json(
                harness.evidence / "workitem-wait-settle-timeout-state.json",
                state,
            )
            require(
                agent_view.get("current_work_item_id") is None,
                "waiting WorkItem should release current focus after WaitFor",
            )
            require(
                agent_view.get("current_turn_work_item_id") is None,
                "waiting WorkItem should release its turn binding after WaitFor",
            )
            require(
                waits_settled,
                "WorkItem operator wait did not become observable in agent state",
            )
            require(False, "workitem wait settle poll exited unexpectedly")
        time.sleep(0.5)
        state = harness.request("GET", harness.agent_path("state"))
    write_json(harness.evidence / "workitem-wait-settled-state.json", state)
    require(
        state["agent"]["agent"].get("current_work_item_id") is None,
        "waiting WorkItem should release current focus after WaitFor",
    )
    require(
        state["agent"]["agent"].get("current_turn_work_item_id") is None,
        "waiting WorkItem should release its turn binding after WaitFor",
    )
    require(
        item.get("has_active_waits") is True,
        f"WorkItem should retain an active operator wait: {item}",
    )
    plan = harness.agent_home_file(
        f"work-items/{work_item_id}/plan.md", "workitem-plan"
    )
    require(
        plan_marker in plan.get("content", ""),
        "WorkItem plan artifact did not preserve the required marker",
    )

    harness.restart()
    restart_state = harness.state("workitem-after-restart")
    restart_items = harness.work_items("workitem-after-restart")
    restored = next(item for item in restart_items if item["id"] == work_item_id)
    require(restored["state"] == "open", "WorkItem was not restored as open")
    require(
        restored["readiness"] == "waiting_for_operator",
        f"WorkItem wait did not survive restart: {restored}",
    )
    require(
        restart_state["agent"]["agent"].get("current_work_item_id") is None,
        "blocked WorkItem should not become current merely because of restart",
    )
    require(
        restored.get("has_active_waits") is True,
        f"WorkItem operator wait did not survive restart: {restored}",
    )

    complete_phase = case["phases"][1]
    baseline, _ = harness.prompt(
        "workitem-complete",
        complete_phase["prompt"].format(
            case_id=case["id"],
            work_item_id=work_item_id,
            objective=objective,
            plan_marker=plan_marker,
            completion_marker=completion_marker,
        ),
        # Resuming a waiting WorkItem is explicitly targeted operator input,
        # matching scheduler-operator-wait-resume. An untargeted control prompt
        # is admitted at Priority::Interject and is a lifecycle nudge by
        # contract (#2708), so it would not bind the completion to this
        # WorkItem.
        work_item_id=work_item_id,
    )
    required, forbidden = phase_tools(complete_phase)
    complete_events = harness.assert_tools(
        "workitem-complete",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("workitem-complete")["message_id"],
    )
    # ListWorkItems/GetWorkItem are hidden in the shell profile; the model must
    # read the resumed WorkItem through the equivalent holon CLI before the
    # write tools fire.
    require_holon_cli_json(
        harness,
        "workitem-complete",
        complete_events,
        ("work-item", "list"),
        predicate=lambda value: isinstance(value, dict)
        and isinstance(value.get("work_items"), list),
        description="a work_items JSON list",
    )
    require_holon_cli_json(
        harness,
        "workitem-complete",
        complete_events,
        ("work-item", "get"),
        predicate=lambda value: isinstance(value, dict)
        and value.get("id") == work_item_id
        and value.get("objective") == objective,
        description=f"WorkItem {work_item_id} with objective {objective!r}",
    )
    final_items = harness.work_items("workitem-final")
    completed = next(item for item in final_items if item["id"] == work_item_id)
    require(completed["state"] == "completed", f"WorkItem not completed: {completed}")
    require(
        len(completed.get("todo_list", [])) == 3
        and all(
            todo["state"] == "completed" for todo in completed.get("todo_list", [])
        ),
        f"WorkItem todos were not all completed: {completed}",
    )
    result_brief_id = completed.get("result_brief_id")
    require(
        isinstance(result_brief_id, str) and result_brief_id,
        f"completed WorkItem omitted result_brief_id: {completed}",
    )
    result_brief = harness.brief(result_brief_id, "workitem-result")
    require(
        result_brief.get("work_item_id") == work_item_id,
        f"completion brief is not linked to WorkItem {work_item_id}: {result_brief}",
    )
    require(
        completion_marker in (result_brief.get("text") or ""),
        f"completion brief did not preserve marker {completion_marker}: {result_brief}",
    )


def work_queue_message_evidence(
    snapshot: dict[str, Any],
    *,
    work_item_id: str,
    reason: str,
) -> list[dict[str, Any]]:
    queue_status = {
        row["message_id"]: row["status"] for row in snapshot["queue_entries"]
    }
    evidence = []
    for row in snapshot["messages"]:
        if row.get("work_item_id") != work_item_id:
            continue
        try:
            payload = json.loads(row["payload_json"])
        except (TypeError, json.JSONDecodeError):
            continue
        work_queue = (payload.get("metadata") or {}).get("work_queue") or {}
        if work_queue.get("reason") != reason:
            continue
        evidence.append(
            {
                "message_id": row["message_id"],
                "idempotency_key": work_queue.get("idempotency_key"),
                "status": queue_status.get(row["message_id"]),
            }
        )
    return evidence


def require_provider_retry_parking(
    snapshot: dict[str, Any],
    *,
    agent_id: str,
    work_item_id: str,
    parked_message_id: str,
) -> dict[str, Any]:
    items = [
        row for row in snapshot["work_items"]
        if row["agent_id"] == agent_id and row["work_item_id"] == work_item_id
    ]
    require(
        len(items) == 1 and items[0]["state"] == "open",
        f"provider failure did not preserve the open WorkItem: {items}",
    )
    messages = {
        row["message_id"]: row for row in snapshot["messages"]
        if row["agent_id"] == agent_id and row.get("work_item_id") == work_item_id
    }
    ticks = work_queue_message_evidence(
        snapshot, work_item_id=work_item_id, reason="continue_active"
    )
    require(
        len(ticks) == 1 and ticks[0]["status"] == "processed"
        and ticks[0]["message_id"] in messages,
        f"provider retry did not retain one processed source tick: {ticks}",
    )
    root_id = ticks[0]["message_id"]
    require(
        set(messages) == {root_id, parked_message_id}
        and root_id != parked_message_id,
        f"provider retry lost its source or created a recovery loop: {messages}",
    )
    root = json.loads(messages[root_id]["payload_json"])
    parked = json.loads(messages[parked_message_id]["payload_json"])
    work_queue = root["metadata"]["work_queue"]
    require(
        root.get("id") == root_id and root.get("kind") == "system_tick"
        and root.get("agent_id") == agent_id
        and root.get("work_item_id") == work_item_id
        and root.get("origin") == {"kind": "system", "subsystem": "work_queue"}
        and root.get("authority_class") == "runtime_instruction"
        and work_queue.get("work_item_id") == work_item_id
        and work_queue.get("work_item_revision") == items[0]["revision"]
        and work_queue.get("work_item_generation") == 1
        and ticks[0]["idempotency_key"]
        == f"work_queue:continue_active:{work_item_id}:{items[0]['revision']}:generation:1",
        f"provider retry changed the original source/idempotency: {root}",
    )
    turns = [
        row for row in snapshot["turn_records"]
        if row["agent_id"] == agent_id
        and (row.get("owner_id") == work_item_id
             or row.get("trigger_message_id") in messages)
    ]
    require(
        len(turns) == 1 and turns[0]["trigger_message_id"] == root_id
        and turns[0]["turn_id"] == messages[root_id]["turn_id"]
        and turns[0].get("owner_kind") == "work_item"
        and turns[0].get("owner_id") == work_item_id
        and turns[0]["terminal_kind"] == "deferred_to_fallback",
        f"parking fabricated a turn or lost the deferred source owner: {turns}",
    )
    root_turn_id = turns[0]["turn_id"]
    recovery = (parked.get("metadata") or {}).get("provider_recovery") or {}
    require(
        parked.get("id") == parked_message_id
        and parked.get("agent_id") == agent_id
        and parked.get("work_item_id") == work_item_id
        and parked.get("kind") == "internal_followup"
        and parked.get("origin")
        == {"kind": "system", "subsystem": "model_lineage_recovery"}
        and parked.get("authority_class") == "runtime_instruction"
        and parked.get("admission_context") == "runtime_owned"
        and parked.get("causation_id") == root_id
        and recovery.get("root_message_id") == root_id
        and recovery.get("source_message_id") == root_id
        and recovery.get("source_turn_id") == root_turn_id
        and recovery.get("source_terminal_kind") == "deferred_to_fallback"
        and recovery.get("fallback_attempt") == 1
        and parked.get("source_refs")
        == {"source_message_id": root_id, "source_turn_id": root_turn_id},
        f"parked recovery is not the original runtime-owned source: {parked}",
    )
    queues = [
        row for row in snapshot["queue_entries"]
        if row["message_id"] == parked_message_id
    ]
    require(
        len(queues) == 1 and queues[0]["agent_id"] == agent_id
        and queues[0]["status"] == "queued"
        and json.loads(queues[0]["payload_json"]).get("status") == "queued",
        f"parked recovery was already claimed or terminal: {queues}",
    )
    attempts = [
        (row, execution_attempt(row))
        for row in snapshot["execution_protocol_attempts"]
        if row["agent_id"] == agent_id
    ]
    owned_attempts = [
        (row, attempt) for row, attempt in attempts
        if execution_binding_work_item(attempt, agent_id) == work_item_id
        or attempt.get("source_message_id") in messages
    ]
    require(
        len(owned_attempts) == 1
        and owned_attempts[0][1].get("source_message_id") == root_id
        and execution_binding_work_item(owned_attempts[0][1], agent_id) == work_item_id
        and owned_attempts[0][1].get("turn_id") == root_turn_id
        and owned_attempts[0][1].get("recovery_of_attempt_id") is None
        and owned_attempts[0][0]["lifecycle_state"] == "settled",
        f"parking admitted an attempt or lost the source binding: {owned_attempts}",
    )
    audit = [
        (row, json.loads(row["data_json"])["data"])
        for row in snapshot["audit_events"] if row["agent_id"] == agent_id
    ]
    failures = [
        data for row, data in audit
        if row["kind"] == "provider_attempt_failed"
        and data.get("turn_id") == root_turn_id
    ]
    require(
        failures and all(
            data.get("failure_kind") == "connection"
            and data.get("disposition") == "retryable" for data in failures
        ),
        f"source turn did not encounter a real retryable network failure: {failures}",
    )
    parking = [
        (row, data) for row, data in audit
        if row["kind"] == "provider_queue_parked"
        and data.get("message_id") == parked_message_id
    ]

    def timestamp(value: str) -> datetime:
        return rfc3339_seconds(value)

    require(
        len(parking) == 1 and parking[0][1].get("reason") == "chain_cooling"
        and bool(parking[0][1].get("episode_key"))
        and parking[0][1].get("request_count", 0) >= 1
        and parking[0][1].get("untried_candidates") is False
        and timestamp(parking[0][1]["not_before"])
        > timestamp(parking[0][0]["created_at"]),
        f"recovery lacks full-chain cooldown parking evidence: {parking}",
    )
    require(
        not [
            data for row, data in audit
            if (row["kind"] == "queue_entry_claimed"
                and data.get("message_id") == parked_message_id)
            or (row["kind"] == "runtime_error"
                and (data.get("message_id") in messages
                     or data.get("turn_id") == root_turn_id))
        ],
        "provider parking was claimed or reported as a runtime_error",
    )
    return {
        "root_message": root,
        "parked_message": parked,
        "root_attempt_id": owned_attempts[0][0]["attempt_id"],
    }


def require_provider_retry_recovery(
    snapshot: dict[str, Any],
    *,
    agent_id: str,
    work_item_id: str,
    parking: dict[str, Any],
) -> str:
    root = parking["root_message"]
    parked = parking["parked_message"]
    messages = {
        row["message_id"]: json.loads(row["payload_json"])
        for row in snapshot["messages"]
        if row["agent_id"] == agent_id and row.get("work_item_id") == work_item_id
    }
    require(
        messages == {root["id"]: root, parked["id"]: parked},
        f"provider recovery replaced the parked source or emitted another tick: {messages}",
    )
    require_processed_queue_entries(snapshot["queue_entries"], set(messages))
    attempts = require_execution_attempt_chain(
        snapshot, agent_id=agent_id, work_item_id=work_item_id,
        expected_source_kinds=("work_item_continuation", "runtime_recovery"),
        conversation_message_ids=set(),
    )
    roots = [a for a in attempts if a.get("source_message_id") == root["id"]]
    recovered = [a for a in attempts if a.get("source_message_id") == parked["id"]]
    require(
        len(roots) == len(recovered) == 1
        and roots[0]["attempt_id"] == parking["root_attempt_id"]
        and recovered[0].get("recovery_of_attempt_id") == parking["root_attempt_id"],
        f"canonical recovery did not preserve the original root attempt: {attempts}",
    )
    turns = [
        row for row in snapshot["turn_records"]
        if row["agent_id"] == agent_id
        and (row.get("owner_id") == work_item_id
             or row.get("trigger_message_id") in messages)
    ]
    # ExecutionAttempt.turn_id is only a preallocated hint copied from the
    # source message; runtime-owned recovery envelopes carry none. The
    # authoritative completion link is the Turn that consumed the exact
    # parked source with the original owner.
    completing = [
        row for row in turns
        if row.get("trigger_message_id") == parked["id"]
        and parked["id"] in (
            json.loads(row.get("payload_json") or "{}").get("input_message_ids")
            or []
        )
    ]
    require(
        len(turns) == 2
        and {row["trigger_message_id"] for row in turns} == set(messages)
        and all(
            row.get("owner_kind") == "work_item"
            and row.get("owner_id") == work_item_id for row in turns
        )
        and len(completing) == 1
        and completing[0]["terminal_kind"] == "completed"
        and recovered[0].get("turn_id") in (None, completing[0]["turn_id"]),
        f"recovery did not complete the exact parked source with its owner: {turns}",
    )
    require(
        not [
            row for row in snapshot["audit_events"]
            if row["agent_id"] == agent_id and row["kind"] == "runtime_error"
            and (json.loads(row["data_json"])["data"].get("message_id") in messages
                 or json.loads(row["data_json"])["data"].get("turn_id")
                 in {turn["turn_id"] for turn in turns})
        ],
        "provider recovery emitted a runtime_error",
    )
    return completing[0]["turn_id"]


def run_scheduler_task_wait_resume_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_marker = f"SCHEDULER-TASK-WAIT-{marker}"
    task_marker = f"SCHEDULER-TASK-RESULT-{marker}"
    completion_marker = f"SCHEDULER-TASK-WAIT-COMPLETE-{marker}"
    objective = (
        f"{objective_marker}. This is an intentional crash/restart acceptance "
        "drill, not a command-success task. Across the entire WorkItem lifecycle, "
        "only one ExecCommand call is allowed. On the first autonomous work_queue "
        "turn only, call "
        f"ExecCommand exactly once with command `sleep 15; printf {task_marker}`, "
        "yield_time_ms=50, and a bounded output limit. Use the returned promoted "
        "task_id to call WaitFor with wake=task_result and resource set to that "
        "exact task_id. The harness will crash the runtime while that task is "
        "pending. Its restart TaskResult saying the task was interrupted is the "
        "expected result; command success and the stdout marker are not required. "
        "Do not repeat or retry ExecCommand after restart, even if the result is "
        "interrupted, and do not run a replacement command. Do not call TaskStatus "
        "or TaskOutput in any turn, including through CLI workarounds. Do not poll "
        "the task or complete the WorkItem before the external wake. On that interrupted "
        "task-result rejoin, call GetWorkItem for "
        "the current WorkItem first, then call WaitFor with wake=external, "
        f"resource=docker-e2e:{marker}, and a concrete reason. Do not run diagnostic "
        "or recovery commands on that rejoin. When the external inbox wake "
        "arrives, call PickWorkItem with clear_blocker=true and a reason to "
        "resume this item. On the resumed turn, call GetWorkItem, update both "
        "existing todos to completed, then emit a concise completion result "
        f"containing {completion_marker} immediately followed by "
        "CompleteWorkItem for the exact current item. Do not create another "
        "WorkItem."
    )
    callback = harness.reset_callback("scheduler-task-wait-callback")
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-task-wait-seed",
        phase["prompt"].format(
            case_id=case["id"],
            objective=json.dumps(objective, ensure_ascii=False),
            completion_marker=completion_marker,
        ),
    )
    task_waiting = harness.wait_work_item_scheduling_state(
        objective_marker=objective_marker,
        expected_scheduling_state="waiting_task",
        label="scheduler-task-wait-task",
    )
    harness.crash_restart(wait_idle=False)
    external_waiting = harness.wait_work_item_scheduling_state(
        objective_marker=objective_marker,
        expected_scheduling_state="waiting_external",
        label="scheduler-task-wait-external",
    )
    require(
        external_waiting["id"] == task_waiting["id"],
        "task-result rejoin changed WorkItem identity",
    )
    harness.wait_agent_asleep()
    harness.fire_callback(
        "scheduler-task-wait-wake",
        callback["trigger_url"],
        {"case_id": case["id"], "marker": marker},
    )
    item = harness.wait_work_item(
        objective_marker=objective_marker,
        expected_state="completed",
        label="scheduler-task-wait-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-task-wait-seed",
        baseline,
        ["CreateWorkItem"],
        forbidden
        + [
            "ExecCommand",
            "WaitFor",
            "GetWorkItem",
            "UpdateWorkItem",
            "CompleteWorkItem",
        ],
        message_id=harness.prompt_scope("scheduler-task-wait-seed")["message_id"],
    )
    work_item_id = item["id"]
    result_brief_id = item.get("result_brief_id")
    require(
        isinstance(result_brief_id, str) and result_brief_id,
        f"task/wait WorkItem omitted result brief: {item}",
    )
    result_brief = harness.brief(result_brief_id, "scheduler-task-wait-result")
    require(
        result_brief.get("work_item_id") == work_item_id
        and completion_marker in (result_brief.get("text") or ""),
        f"task/wait completion brief mismatch: {result_brief}",
    )

    snapshot = live_snapshot(harness, "scheduler-task-wait")
    turns = [
        row
        for row in snapshot["turn_records"]
        if row.get("current_work_item_id") == work_item_id
        and row.get("owner_kind") == "work_item"
        and row.get("terminal_kind") == "completed"
    ]
    message_ids = {row["trigger_message_id"] for row in turns}
    require(
        len(turns) == 3 and None not in message_ids,
        f"expected autonomous, task-result, and resumed work-item turns: {turns}",
    )
    harness.assert_tools(
        "scheduler-task-wait-continuations",
        baseline,
        [name for name in required if name != "CreateWorkItem"],
        forbidden + ["CreateWorkItem"],
        turn_ids={row["turn_id"] for row in turns},
    )
    require_processed_queue_entries(snapshot["queue_entries"], message_ids)
    final_turn_id = result_brief.get("turn_id")
    final_message_id = result_brief.get("related_message_id")
    require(
        any(
            row["turn_id"] == final_turn_id
            and row["trigger_message_id"] == final_message_id
            for row in turns
        ),
        f"result brief was not bound to the terminal continuation turn: {result_brief}",
    )
    brief_rows = [
        row for row in snapshot["briefs"] if row["evidence_id"] == result_brief_id
    ]
    require(
        len(brief_rows) == 1
        and brief_rows[0]["work_item_id"] == work_item_id
        and brief_rows[0]["turn_id"] == final_turn_id
        and brief_rows[0]["message_id"] == final_message_id,
        f"database result brief binding is not exact: {brief_rows}",
    )
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_id,
        expected_source_kinds=(
            "work_item_continuation",
            "task_result",
            "work_item_continuation",
        ),
        conversation_message_ids={
            harness.prompt_scope("scheduler-task-wait-seed")["message_id"]
        },
    )
    activation_causes = [
        execution_attempt(row)["source"]["identity"]["kind"]
        for row in snapshot["execution_protocol_attempts"]
        if execution_binding_work_item(execution_attempt(row), row["agent_id"]) == work_item_id
    ]
    require(
        sorted(activation_causes)
        == ["task_result", "work_item_continuation", "work_item_continuation"],
        "canonical task/wait execution sources did not preserve scheduling, "
        f"task-result, and external-resume provenance: {activation_causes}",
    )
    task_waits = require_scheduler_wait_terminal(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_kind="task",
    )
    external_waits = require_scheduler_wait_terminal(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_kind="external",
        expected_status="cancelled",
        require_callback_trigger=True,
        callback_external_trigger_id=callback["external_trigger_id"],
    )
    require_scheduler_engine_wait_resolution(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_ids={wait["wait_condition_id"] for wait in task_waits},
    )
    require_scheduler_engine_wait_resolution(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_ids={wait["wait_condition_id"] for wait in external_waits},
        expected_statuses={"cancelled"},
    )
    restart_messages = [
        row
        for row in snapshot["messages"]
        if row["kind"] == "task_result"
        and row["message_id"].startswith("message:task-restart:")
    ]
    require(
        len(restart_messages) == 1,
        f"canonical rejoin did not use the deterministic restart TaskResult: {restart_messages}",
    )
    restart_message_id = restart_messages[0]["message_id"]
    from .task_result_oracle import require_result_brief

    require_result_brief(
        snapshot, agent_id=harness.agent_id, turn_id=final_turn_id,
        message_id=final_message_id, work_item_id=work_item_id,
        brief_id=result_brief_id,
    )
    settlements = [
        row for row in snapshot["task_result_settlements"]
        if row["message_id"] == restart_message_id
    ]
    require(len(settlements) == 1, "restart result has no unique settlement")
    require_live_task_reentry(
        snapshot, agent_id=harness.agent_id, task_id=settlements[0]["task_id"],
        parent_turn_id=settlements[0]["parent_turn_id"], require_completion=False,
    )
    task_result_turns = [
        row for row in turns if row["trigger_message_id"] == restart_message_id
    ]
    require(
        len(task_result_turns) == 1,
        f"restart task result did not create exactly one model rejoin: {task_result_turns}",
    )
    restart_task_waits = [
        wait
        for wait in task_waits
        if wait.get("trigger_message_id") == restart_message_id
    ]
    require(
        len(restart_task_waits) == 1,
        "restart TaskResult did not resolve the exact task wait with message provenance: "
        f"{task_waits}",
    )


def run_scheduler_provider_failure_retry_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    harness.initialize_workspace()
    base_url_env = provider_base_url_env(harness.model)
    harness.start()
    original_base_url = harness.runtime_env.get(base_url_env)
    original_stub_provider_base_url = harness.stub_provider_base_url

    harness.request(
        "POST",
        harness.agent_path("control", control=True),
        {"action": "stop"},
    )
    marker = secrets.token_hex(4)
    objective_marker = f"SCHEDULER-PROVIDER-RETRY-{marker}"
    completion_marker = f"SCHEDULER-PROVIDER-RETRY-COMPLETE-{marker}"
    objective = (
        f"{objective_marker}. This WorkItem is being resumed by an autonomous "
        "runtime-owned recovery after a provider transport failure. Call "
        "ListWorkItems with filter current, then call CompleteWorkItem for the "
        "exact current WorkItem and provide a concise completion report containing "
        f"{completion_marker} in the same response. If a deferred final report is "
        "requested, include that marker in the final report. Do not create another "
        "WorkItem or wait for input."
    )
    created = harness.request(
        "POST",
        harness.agent_path("work-items", control=True),
        {"objective": objective},
    )
    write_json(harness.evidence / "provider-retry-created.json", created)
    work_item_id = created["id"]
    picked = harness.request(
        "POST",
        harness.agent_path(f"work-items/{work_item_id}/pick", control=True),
        {"reason": "prepare deterministic provider failure retry"},
    )
    write_json(harness.evidence / "provider-retry-picked.json", picked)
    failure_event_cursor = harness.event_cursor()
    harness.stop()
    if harness.provider_mode == "stub":
        harness.stub_provider_base_url = "http://127.0.0.1:9"
    else:
        harness.runtime_env[base_url_env] = "http://127.0.0.1:9"
    harness.start(wait_idle=False)
    harness.request(
        "POST",
        harness.agent_path("control", control=True),
        {"action": "start"},
    )

    deadline = time.monotonic() + harness.timeout_seconds
    target_message_ids: set[str] = set()
    parked_message_id = None
    while time.monotonic() < deadline:
        events = harness.events(
            "provider-retry-failure-poll",
            after_seq=failure_event_cursor,
        )
        target_message_ids.update(
            event["payload"]["message_id"]
            for event in events
            if event["type"] == "message_admitted"
            and event["payload"].get("work_item_id") == work_item_id
            and isinstance(event["payload"].get("message_id"), str)
        )
        runtime_errors = [
            event
            for event in events
            if event["type"] == "runtime_error"
            and event["payload"].get("message_id") in target_message_ids
        ]
        require(
            not runtime_errors,
            f"provider failure unexpectedly produced runtime_error: {runtime_errors}",
        )
        parking_events = [
            event for event in events
            if event["type"] == "provider_queue_parked"
            and event["payload"].get("reason") == "chain_cooling"
        ]
        if parking_events:
            # Runtime-owned recoveries do not emit message_admitted. Resolve
            # their owner and original source from the persisted envelope.
            failed = harness.runtime_db_snapshot("provider-retry-failed")
            messages = {
                row["message_id"]: row for row in failed["messages"]
                if row["agent_id"] == harness.agent_id
                and row.get("work_item_id") == work_item_id
            }
            for event in parking_events:
                message_id = event["payload"].get("message_id")
                row = messages.get(message_id)
                if row is None:
                    continue
                message = json.loads(row["payload_json"])
                recovery = (message.get("metadata") or {}).get("provider_recovery") or {}
                if recovery.get("root_message_id") in target_message_ids:
                    parked_message_id = message_id
                    break
        if parked_message_id is not None:
            break
        time.sleep(0.1)
    require(
        parked_message_id,
        "invalid provider endpoint did not park a same-root recovery for the "
        f"target WorkItem; admitted messages={sorted(target_message_ids)}",
    )
    # Observe the first cooldown before shutdown. Agent stop would abort the
    # exact queued source whose restart recovery this case must prove.
    parking = require_provider_retry_parking(
        failed, agent_id=harness.agent_id,
        work_item_id=work_item_id,
        parked_message_id=parked_message_id,
    )
    write_json(harness.evidence / "provider-retry-parking.json", parking)

    harness.stop()
    if harness.provider_mode == "stub":
        harness.stub_provider_base_url = original_stub_provider_base_url
    elif original_base_url is None:
        harness.runtime_env.pop(base_url_env, None)
    else:
        harness.runtime_env[base_url_env] = original_base_url
    harness.start(wait_idle=False)
    harness.request(
        "POST",
        harness.agent_path("control", control=True),
        {"action": "start"},
    )
    completed = harness.wait_work_item(
        objective_marker=objective_marker,
        expected_state="completed",
        label="provider-retry-completed",
    )
    result_brief_id = completed.get("result_brief_id")
    require(
        isinstance(result_brief_id, str) and result_brief_id,
        f"provider retry completion omitted result brief: {completed}",
    )
    result_brief = harness.brief(result_brief_id, "provider-retry-result")
    require(
        completion_marker in (result_brief.get("text") or "")
        and result_brief.get("work_item_id") == work_item_id
        and result_brief.get("related_message_id") == parked_message_id,
        f"provider retry completion brief lost its marker/source/owner: {result_brief}",
    )
    harness.wait_queue_drained()
    recovered = harness.runtime_db_snapshot("provider-retry-recovered")
    recovery_turn_id = require_provider_retry_recovery(
        recovered, agent_id=harness.agent_id, work_item_id=work_item_id,
        parking=parking,
    )
    require(
        result_brief.get("turn_id") == recovery_turn_id,
        f"provider retry result brief came from another turn: {result_brief}",
    )
    required, forbidden = phase_tools(case["phases"][0])
    harness.assert_tools(
        "provider-retry-tools",
        0,
        required,
        forbidden,
        message_id=parked_message_id,
    )


def run_scheduler_multi_workitem_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_a_marker = f"SCHEDULER-MULTI-A-{marker}"
    objective_b_marker = f"SCHEDULER-MULTI-B-{marker}"
    completion_a = f"SCHEDULER-MULTI-COMPLETE-A-{marker}"
    completion_b = f"SCHEDULER-MULTI-COMPLETE-B-{marker}"
    objective_a = (
        f"{objective_a_marker}. Inspect the current agent identity by calling "
        "GetAgent, then call ListWorkItems with filter current to confirm "
        "this WorkItem is the active focus. Complete this WorkItem only after "
        "the Runtime resumes it through an autonomous work_queue SystemTick. "
        "On that autonomous turn, perform the inspection steps, update both "
        "existing todos to completed, then provide a concise completion report "
        f"containing the exact marker {completion_a} in the same assistant "
        "response as CompleteWorkItem for that exact item. If the tool instead "
        "requests a deferred final report, repeat that exact marker in the "
        "final report. Do not wait for more operator input."
    )
    objective_b = (
        f"{objective_b_marker}. Review the agent workspace by calling "
        "GetWorkspaceState to inspect the current projection, then call "
        "ListWorkItems to verify the work item queue. Complete this WorkItem "
        "only after the Runtime resumes it through an autonomous work_queue "
        "SystemTick. On that autonomous turn, perform the review steps, "
        "update both existing todos to completed, then provide a concise "
        f"completion report containing the exact marker {completion_b} in "
        "the same assistant response as CompleteWorkItem for that exact item. "
        "If the tool instead requests a deferred final report, repeat that "
        "exact marker in the final report. Do not wait for more operator input."
    )
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-multi-create",
        phase["prompt"].format(
            case_id=case["id"],
            objective_a=json.dumps(objective_a, ensure_ascii=False),
            objective_b=json.dumps(objective_b, ensure_ascii=False),
            completion_a=completion_a,
            completion_b=completion_b,
        ),
    )
    item_a = harness.wait_work_item(
        objective_marker=objective_a_marker,
        expected_state="completed",
        label="scheduler-multi-a-completed",
    )
    item_b = harness.wait_work_item(
        objective_marker=objective_b_marker,
        expected_state="completed",
        label="scheduler-multi-b-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-multi-create",
        baseline,
        ["CreateWorkItem"],
        forbidden
        + [
            "GetAgent",
            "GetWorkspaceState",
            "ListWorkItems",
            "UpdateWorkItem",
            "CompleteWorkItem",
        ],
        message_id=harness.prompt_scope("scheduler-multi-create")["message_id"],
    )
    work_item_a_id = item_a["id"]
    work_item_b_id = item_b["id"]
    require(item_a["state"] == "completed", f"WorkItem A not completed: {item_a}")
    require(item_b["state"] == "completed", f"WorkItem B not completed: {item_b}")
    require(work_item_a_id != work_item_b_id, "WorkItem A and B share the same id")
    terminal_turn_ids_by_work_item: dict[str, str] = {}
    for item, label_letter, completion, brief_label in (
        (item_a, "A", completion_a, "scheduler-multi-result-a"),
        (item_b, "B", completion_b, "scheduler-multi-result-b"),
    ):
        brief_id = item.get("result_brief_id")
        require(
            isinstance(brief_id, str) and brief_id,
            f"WorkItem {label_letter} omitted result brief: {item}",
        )
        brief = harness.brief(brief_id, brief_label)
        require(
            brief.get("work_item_id") == item["id"]
            and completion in (brief.get("text") or ""),
            f"WorkItem {label_letter} brief mismatch: {brief}",
        )
        terminal_turn_ids_by_work_item[item["id"]] = (
            harness.wait_result_brief_terminal_turn(
                brief=brief,
                label=brief_label,
            )
        )
    snapshot = harness.runtime_db_snapshot("scheduler-multi")
    for work_item_id, terminal_turn_id in terminal_turn_ids_by_work_item.items():
        require(
            any(
                row["turn_id"] == terminal_turn_id
                and row["current_work_item_id"] == work_item_id
                and row["terminal_kind"] == "completed"
                for row in snapshot["turn_records"]
            ),
            "multi-WorkItem source turn was not persisted as completed: "
            f"work_item_id={work_item_id}, turn_id={terminal_turn_id}",
        )
    harness.assert_tools(
        "scheduler-multi-a",
        baseline,
        ["GetAgent", "ListWorkItems", "UpdateWorkItem", "CompleteWorkItem"],
        forbidden + ["CreateWorkItem", "GetWorkspaceState"],
        turn_ids={terminal_turn_ids_by_work_item[work_item_a_id]},
    )
    harness.assert_tools(
        "scheduler-multi-b",
        baseline,
        [
            "GetWorkspaceState",
            "ListWorkItems",
            "UpdateWorkItem",
            "CompleteWorkItem",
        ],
        forbidden + ["CreateWorkItem", "GetAgent"],
        turn_ids={terminal_turn_ids_by_work_item[work_item_b_id]},
    )
    for wid in (work_item_a_id, work_item_b_id):
        require_scheduler_engine_activation_chain(
            harness,
            snapshot,
            work_item_id=wid,
            expected_source_kinds=("work_item_continuation",),
            conversation_message_ids={
                harness.prompt_scope("scheduler-multi-create")["message_id"]
            },
        )
    require_execution_work_items_terminal(
        snapshot,
        agent_id=harness.agent_id,
        work_item_ids={work_item_a_id, work_item_b_id},
        label="multi-WorkItem",
    )
    harness.restart()
    restarted_items = harness.work_items("scheduler-multi-after-restart")
    for wid, brief_id in (
        (work_item_a_id, item_a.get("result_brief_id")),
        (work_item_b_id, item_b.get("result_brief_id")),
    ):
        restarted = next(item for item in restarted_items if item["id"] == wid)
        require(
            restarted["state"] == "completed"
            and restarted.get("result_brief_id") == brief_id,
            f"multi-WorkItem did not survive restart: {restarted}",
        )


def run_scheduler_external_wait_resume_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_marker = f"SCHEDULER-EXTERNAL-WAIT-{marker}"
    completion_marker = f"SCHEDULER-EXTERNAL-COMPLETE-{marker}"
    objective = (
        f"{objective_marker}. This WorkItem must finish through three "
        "separate turns. First register the external wait and let the "
        "scheduler park this item. When the external inbox wake arrives, "
        "only unblock this item: call PickWorkItem with clear_blocker=true "
        "and a concrete reason, then end that turn without any further "
        "work. Only on the scheduler's later independent continuation turn "
        "for this item, call GetWorkItem, update both existing todos to "
        f"completed, then emit a concise completion result containing "
        f"{completion_marker} immediately followed by CompleteWorkItem for the "
        "exact current item. Do not wait for more operator input."
    )
    callback = harness.reset_callback("scheduler-external-callback")
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-external-wait",
        phase["prompt"].format(
            case_id=case["id"],
            objective=json.dumps(objective, ensure_ascii=False),
            marker=marker,
            completion_marker=completion_marker,
        ),
    )
    waiting = harness.wait_work_item_scheduling_state(
        objective_marker=objective_marker,
        expected_scheduling_state="waiting_external",
        label="scheduler-external-waiting",
    )
    harness.wait_agent_asleep()
    harness.fire_callback(
        "scheduler-external-wake",
        callback["trigger_url"],
        {"case_id": case["id"], "marker": marker},
    )
    item = harness.wait_work_item(
        objective_marker=objective_marker,
        expected_state="completed",
        label="scheduler-external-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-external-wait",
        baseline,
        ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        forbidden + ["GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"],
        message_id=harness.prompt_scope("scheduler-external-wait")["message_id"],
    )
    work_item_id = item["id"]
    require(item["state"] == "completed", f"WorkItem not completed: {item}")
    require(
        item["id"] == waiting["id"], "external wait-resume changed WorkItem identity"
    )
    result_brief_id = item.get("result_brief_id")
    require(
        isinstance(result_brief_id, str) and result_brief_id,
        f"external wait WorkItem omitted result brief: {item}",
    )
    result_brief = harness.brief(result_brief_id, "scheduler-external-result")
    require(
        result_brief.get("work_item_id") == work_item_id
        and completion_marker in (result_brief.get("text") or ""),
        f"external wait completion brief mismatch: {result_brief}",
    )
    # CompleteWorkItem persists the completed WorkItem before the canonical
    # scheduler records the enclosing activation settlement. Wait for the
    # resume turn to fully drain before inspecting activation lineage.
    harness.wait_queue_drained()
    snapshot = harness.runtime_db_snapshot("scheduler-external")
    waits = require_scheduler_wait_terminal(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_kind="external",
        expected_status="cancelled",
        require_callback_trigger=True,
        callback_external_trigger_id=callback["external_trigger_id"],
    )
    wake_chain = require_scheduler_external_wake_continuation(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait=waits[0],
        prompt_message_id=harness.prompt_scope("scheduler-external-wait")[
            "message_id"
        ],
        result_brief=result_brief,
    )
    write_json(harness.evidence / "scheduler-external-wake-chain.json", wake_chain)
    harness.assert_tools(
        "scheduler-external-wake-turn",
        baseline,
        ["PickWorkItem"],
        forbidden
        + [
            "CreateWorkItem",
            "WaitFor",
            "GetWorkItem",
            "UpdateWorkItem",
            "CompleteWorkItem",
        ],
        turn_ids={wake_chain["wake_turn"]["turn_id"]},
    )
    resume_turn_ids = {wake_chain["continuation_turn"]["turn_id"]}
    harness.assert_tools(
        "scheduler-external-resume",
        baseline,
        [
            name
            for name in required
            if name not in {"CreateWorkItem", "PickWorkItem", "WaitFor"}
        ],
        forbidden + ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        turn_ids=resume_turn_ids,
    )
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_id,
        expected_source_kinds=("work_item_continuation",),
        conversation_message_ids={
            harness.prompt_scope("scheduler-external-wait")["message_id"]
        },
    )
    require_lifecycle_wait_adoption(
        snapshot,
        agent_id=harness.agent_id,
        work_item_id=work_item_id,
        wait=waits[0],
    )
    require_scheduler_engine_wait_resolution(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_ids={wait["wait_condition_id"] for wait in waits},
        expected_statuses={"cancelled"},
    )


def run_scheduler_operator_wait_resume_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_marker = f"SCHEDULER-OPERATOR-WAIT-{marker}"
    completion_marker = f"SCHEDULER-OPERATOR-COMPLETE-{marker}"
    objective = (
        f"{objective_marker}. Complete this WorkItem only after the operator "
        "sends a message. On the resume turn, call GetWorkItem, update both "
        "existing todos to completed, then emit a concise completion result "
        f"containing {completion_marker} immediately followed by "
        "CompleteWorkItem for the exact current item. Do not wait for more "
        "operator input."
    )
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-operator-wait",
        phase["prompt"].format(
            case_id=case["id"],
            objective=json.dumps(objective, ensure_ascii=False),
            completion_marker=completion_marker,
        ),
    )
    waiting = harness.wait_work_item_scheduling_state(
        objective_marker=objective_marker,
        expected_scheduling_state="waiting_operator",
        label="scheduler-operator-waiting",
    )
    harness.wait_agent_asleep()
    harness.prompt(
        "scheduler-operator-resume",
        f"The operator is resuming WorkItem {marker}. Proceed with the "
        "completion steps described in the objective.",
        work_item_id=waiting["id"],
    )
    item = harness.wait_work_item(
        objective_marker=objective_marker,
        expected_state="completed",
        label="scheduler-operator-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-operator-wait",
        baseline,
        ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        forbidden + ["GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"],
        message_id=harness.prompt_scope("scheduler-operator-wait")["message_id"],
    )
    work_item_id = item["id"]
    require(item["state"] == "completed", f"WorkItem not completed: {item}")
    require(
        item["id"] == waiting["id"], "operator wait-resume changed WorkItem identity"
    )
    result_brief_id = item.get("result_brief_id")
    require(
        isinstance(result_brief_id, str) and result_brief_id,
        f"operator wait WorkItem omitted result brief: {item}",
    )
    result_brief = harness.brief(result_brief_id, "scheduler-operator-result")
    require(
        result_brief.get("work_item_id") == work_item_id
        and completion_marker in (result_brief.get("text") or ""),
        f"operator wait completion brief mismatch: {result_brief}",
    )
    snapshot = harness.runtime_db_snapshot("scheduler-operator")
    resume_turn_ids = {
        row["turn_id"]
        for row in snapshot["turn_records"]
        if row["current_work_item_id"] == work_item_id
    }
    harness.assert_tools(
        "scheduler-operator-resume",
        baseline,
        [
            name
            for name in required
            if name not in {"CreateWorkItem", "PickWorkItem", "WaitFor"}
        ],
        forbidden + ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        turn_ids=resume_turn_ids,
    )
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_id,
        expected_source_kinds=("triggered_wait",),
        conversation_message_ids={
            harness.prompt_scope("scheduler-operator-wait")["message_id"]
        },
    )
    waits = require_scheduler_wait_terminal(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_kind="operator",
    )
    require_lifecycle_wait_adoption(
        snapshot,
        agent_id=harness.agent_id,
        work_item_id=work_item_id,
        wait=waits[0],
    )
    require_scheduler_engine_wait_resolution(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_ids={wait["wait_condition_id"] for wait in waits},
    )


def run_scheduler_concurrent_claim_fencing_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    """SCHED-E2E-010: interject during external wait creates new WorkItem."""
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_a_marker = f"SCHEDULER-CONCURRENT-A-{marker}"
    completion_a = f"SCHEDULER-CONCURRENT-COMPLETE-A-{marker}"
    objective_b_marker = f"SCHEDULER-CONCURRENT-B-{marker}"
    completion_b = f"SCHEDULER-CONCURRENT-COMPLETE-B-{marker}"
    objective_a = (
        f"{objective_a_marker}. Complete this WorkItem only after an external "
        "inbox wake arrives. When the inbox wake arrives, call PickWorkItem "
        "with clear_blocker=true and a reason to resume this item. On the "
        "resumed turn, call GetWorkItem, update both existing todos to "
        f"completed, then emit a concise completion result containing "
        f"{completion_a} immediately followed by CompleteWorkItem for the "
        "exact current item. Do not wait for more operator input."
    )
    objective_b = (
        f"{objective_b_marker}. Complete this WorkItem only after the Runtime "
        "resumes it through an autonomous work_queue SystemTick. On that "
        "autonomous turn, inspect the exact current item with ListWorkItems "
        "using filter current and optionally GetWorkItem, update both existing "
        f"todos to completed, then emit a concise completion result containing "
        f"{completion_b} immediately followed by CompleteWorkItem for that "
        "exact item. Do not wait for more operator input."
    )
    callback = harness.reset_callback("scheduler-concurrent-callback")
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-concurrent-create",
        phase["prompt"].format(
            case_id=case["id"],
            objective_a=json.dumps(objective_a, ensure_ascii=False),
            marker=marker,
            completion_a=completion_a,
        ),
    )
    waiting = harness.wait_work_item_scheduling_state(
        objective_marker=objective_a_marker,
        expected_scheduling_state="waiting_external",
        label="scheduler-concurrent-waiting",
    )
    harness.wait_agent_asleep()
    created_b = harness.request(
        "POST",
        harness.agent_path("work-items", control=True),
        {"objective": objective_b},
    )
    write_json(harness.evidence / "scheduler-concurrent-created-b.json", created_b)
    item_b = harness.wait_work_item(
        objective_marker=objective_b_marker,
        expected_state="completed",
        label="scheduler-concurrent-b-completed",
    )
    harness.fire_callback(
        "scheduler-concurrent-wake",
        callback["trigger_url"],
        {"case_id": case["id"], "marker": marker},
    )
    item_a = harness.wait_work_item(
        objective_marker=objective_a_marker,
        expected_state="completed",
        label="scheduler-concurrent-a-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-concurrent-create",
        baseline,
        ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        forbidden + ["GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"],
        message_id=harness.prompt_scope("scheduler-concurrent-create")["message_id"],
    )
    work_item_a_id = item_a["id"]
    work_item_b_id = item_b["id"]
    require(
        created_b.get("id") == work_item_b_id,
        f"concurrent control-plane WorkItem identity mismatch: {created_b}",
    )
    require(item_a["state"] == "completed", f"WorkItem A not completed: {item_a}")
    require(item_b["state"] == "completed", f"WorkItem B not completed: {item_b}")
    require(work_item_a_id != work_item_b_id, "WorkItem A and B share the same id")
    for item, letter, completion, brief_label in (
        (item_a, "A", completion_a, "scheduler-concurrent-result-a"),
        (item_b, "B", completion_b, "scheduler-concurrent-result-b"),
    ):
        brief_id = item.get("result_brief_id")
        require(
            isinstance(brief_id, str) and brief_id,
            f"WorkItem {letter} omitted result brief: {item}",
        )
        brief = harness.brief(brief_id, brief_label)
        require(
            brief.get("work_item_id") == item["id"]
            and completion in (brief.get("text") or ""),
            f"WorkItem {letter} brief mismatch: {brief}",
        )
    snapshot = harness.runtime_db_snapshot("scheduler-concurrent")
    messages_by_id = {row["message_id"]: row for row in snapshot["messages"]}
    a_turn_ids = {
        row["turn_id"]
        for row in snapshot["turn_records"]
        if row["current_work_item_id"] == work_item_a_id
        and messages_by_id.get(row["trigger_message_id"], {}).get("work_item_id")
        == work_item_a_id
    }
    b_turn_ids = {
        row["turn_id"]
        for row in snapshot["turn_records"]
        if row["current_work_item_id"] == work_item_b_id
        and messages_by_id.get(row["trigger_message_id"], {}).get("work_item_id")
        == work_item_b_id
    }
    harness.assert_tools(
        "scheduler-concurrent-a-resume",
        baseline,
        ["GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"],
        forbidden + ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        turn_ids=a_turn_ids,
    )
    harness.assert_tools(
        "scheduler-concurrent-b-autonomous",
        baseline,
        ["ListWorkItems", "UpdateWorkItem", "CompleteWorkItem"],
        forbidden + ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        turn_ids=b_turn_ids,
    )
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        expected_source_kinds=("work_item_continuation",),
        conversation_message_ids={
            harness.prompt_scope("scheduler-concurrent-create")["message_id"]
        },
    )
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_b_id,
        expected_source_kinds=("work_item_continuation",),
        conversation_message_ids=set(),
    )
    waits = require_scheduler_wait_terminal(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        wait_kind="external",
        expected_status="cancelled",
        require_callback_trigger=True,
        callback_external_trigger_id=callback["external_trigger_id"],
    )
    require_scheduler_engine_wait_resolution(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        wait_ids={wait["wait_condition_id"] for wait in waits},
        expected_statuses={"cancelled"},
    )
    require_execution_work_items_terminal(
        snapshot,
        agent_id=harness.agent_id,
        work_item_ids={work_item_a_id, work_item_b_id},
        label="concurrent",
    )
    harness.restart()
    restarted_items = harness.work_items("scheduler-concurrent-after-restart")
    for wid, brief_id in (
        (work_item_a_id, item_a.get("result_brief_id")),
        (work_item_b_id, item_b.get("result_brief_id")),
    ):
        restarted = next(item for item in restarted_items if item["id"] == wid)
        require(
            restarted["state"] == "completed"
            and restarted.get("result_brief_id") == brief_id,
            f"concurrent WorkItem did not survive restart: {restarted}",
        )


def require_scheduler_interject_setup(
    harness: CaseHarness,
    snapshot: dict[str, Any],
    *,
    work_item_id: str,
    create_message_id: str,
    resume_message_id: str,
) -> tuple[str, str]:
    """Bind the setup wait to its Conversation or exact A continuation."""
    waits = [
        row for row in snapshot["wait_conditions"]
        if row["work_item_id"] == work_item_id
    ]
    require(
        len(waits) == 1
        and waits[0]["agent_id"] == harness.agent_id
        and waits[0]["kind"] == "operator"
        and waits[0]["status"] == "resolved"
        and waits[0]["trigger_message_id"] == resume_message_id,
        f"interject setup wait identity mismatch: {waits}",
    )
    wait = waits[0]
    turns = {
        row["turn_id"]: row for row in snapshot["turn_records"]
        if row["agent_id"] == harness.agent_id
    }
    setup = turns.get(wait["last_turn_id"], {})
    autonomous_setup = setup.get("owner_kind") == "work_item"
    attempts = require_execution_attempt_chain(
        snapshot,
        agent_id=harness.agent_id,
        work_item_id=work_item_id,
        expected_source_kinds=(
            ("work_item_continuation", "triggered_wait")
            if autonomous_setup else ("triggered_wait",)
        ),
        conversation_message_ids={create_message_id},
    )
    conversation = next(
        attempt for attempt in attempts
        if attempt.get("source_message_id") == create_message_id
        and execution_binding_interaction(attempt, harness.agent_id) is not None
    )
    seed = turns.get(conversation.get("turn_id"), {})
    require(
        seed.get("owner_kind") == "conversation"
        and seed.get("owner_id") == execution_binding_interaction(conversation, harness.agent_id)
        and seed.get("current_work_item_id") is None
        and seed.get("trigger_message_id") == create_message_id
        and conversation["source"]["identity"]
        == {"kind": "queue_message", "message_id": create_message_id},
        f"interject setup Conversation mismatch: {conversation}, {seed}",
    )
    setup_attempts = [
        attempt for attempt in attempts
        if attempt.get("turn_id") == setup.get("turn_id")
    ]
    require(
        len(setup_attempts) == 1,
        f"interject wait lacks its exact canonical setup attempt: {setup}",
    )
    setup_attempt = setup_attempts[0]
    if autonomous_setup:
        require(
            setup.get("owner_id") == work_item_id
            and setup.get("current_work_item_id") == work_item_id
            and setup_attempt["binding"]
            == agent_binding(harness.agent_id, work_item_id=work_item_id)
            and setup_attempt["source"]["identity"]
            == {"kind": "work_item_continuation", "work_item_id": work_item_id}
            and setup_attempt["source_message_id"] == setup["trigger_message_id"]
            and seed["turn_index"] < setup["turn_index"],
            f"interject wait is not A's ordered canonical continuation: {setup_attempt}",
        )
    else:
        require(
            setup_attempt == conversation,
            f"interject wait belongs to an unrelated Conversation: {setup_attempt}",
        )
    wait_outcome = {"kind": "wait", "wait": {"wait_id": wait["wait_condition_id"]}}
    expected_outcomes = {
        conversation["attempt_id"]: (
            turn_settlement({"kind": "completed"})
            if autonomous_setup else
            turn_settlement(wait_outcome, {"kind": "handoff", "work_item_id": work_item_id})
        ),
    }
    if autonomous_setup:
        expected_outcomes[setup_attempt["attempt_id"]] = turn_settlement(
            wait_outcome, {"kind": "wait"}
        )
    outcome_by_id = {
        row["outcome_id"]: execution_outcome(row)
        for row in snapshot["execution_protocol_outcomes"]
        if row["agent_id"] == harness.agent_id
    }
    for row in snapshot["execution_protocol_attempts"]:
        if row["agent_id"] == harness.agent_id and row["attempt_id"] in expected_outcomes:
            require(
                outcome_by_id[row["terminal_outcome_id"]]["outcome"]
                == expected_outcomes[row["attempt_id"]],
                f"interject setup did not commit its exact wait/handoff: {row}",
            )
    resume = next(
        attempt for attempt in attempts
        if attempt.get("source", {}).get("identity", {}).get("kind") == "triggered_wait"
    )
    resumed_turn = turns.get(resume.get("turn_id"), {})
    require(
        resume["source_message_id"] == resume_message_id
        and resume["source"]["identity"] == {
            "kind": "triggered_wait",
            "wait_id": wait["wait_condition_id"],
            "trigger_message_id": resume_message_id,
        }
        and resumed_turn.get("owner_kind") == "work_item"
        and resumed_turn.get("owner_id") == work_item_id
        and resumed_turn.get("current_work_item_id") == work_item_id
        and resumed_turn.get("trigger_message_id") == resume_message_id
        and setup["turn_index"] < resumed_turn["turn_index"],
        f"interject resume is not the exact ordered A wait activation: {resume}",
    )
    events = harness.events("scheduler-interject-setup-lineage")
    wait_events = [
        event for event in events
        if event["type"] == "tool_executed"
        and event["payload"].get("tool_name") == "WaitFor"
    ]
    require(len(wait_events) == 1, f"interject expected one setup WaitFor: {wait_events}")
    payload = wait_events[0]["payload"]
    require(
        payload.get("status") in {"success", "deferred"}
        and payload.get("turn_id") == setup["turn_id"]
        and payload.get("work_item_id") == work_item_id
        and payload.get("input", {}).get("work_item_id", work_item_id) == work_item_id
        and payload.get("input", {}).get("wake") == "operator_input",
        f"interject WaitFor is not associated with the canonical setup: {payload}",
    )
    if payload["status"] == "deferred":
        briefs = [
            json.loads(row["payload_json"]) for row in snapshot["briefs"]
            if row["agent_id"] == harness.agent_id
            and row["turn_id"] == setup["turn_id"] and row["kind"] == "result"
        ]
        require(
            payload["input"].get("delivery") == "final"
            and len(briefs) == 1
            and briefs[0].get("turn_id") == setup["turn_id"]
            and briefs[0].get("work_item_id") == work_item_id
            and bool((briefs[0].get("text") or "").strip()),
            f"interject deferred WaitFor has no committed exact Result brief: {briefs}",
        )
    seed_tools = [
        event for event in events
        if event["type"] == "tool_executed"
        and event["payload"].get("turn_id") == seed["turn_id"]
        and event["payload"].get("tool_name") in {"CreateWorkItem", "PickWorkItem"}
    ]
    require(
        not autonomous_setup or not any(
            event["type"] == "tool_executed"
            and event["payload"].get("turn_id") == setup["turn_id"]
            and event["payload"].get("tool_name") in {"CreateWorkItem", "PickWorkItem"}
            for event in events
        ),
        "interject autonomous setup repeated CreateWorkItem/PickWorkItem",
    )
    require(
        [event["payload"]["tool_name"] for event in seed_tools]
        == ["CreateWorkItem", "PickWorkItem"]
        and all(
            event["payload"].get("status") == "success"
            and event["payload"].get("work_item_id") == work_item_id
            for event in seed_tools
        )
        and seed_tools[1]["payload"]["input"].get("work_item_id") == work_item_id
        and seed_tools[0]["event_seq"] < seed_tools[1]["event_seq"]
        < wait_events[0]["event_seq"],
        f"interject Create/Pick/WaitFor setup order mismatch: {seed_tools}",
    )
    return setup["turn_id"], resumed_turn["turn_id"]


def run_scheduler_operator_interject_during_wait_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    """SCHED-E2E-011: operator interject during operator wait creates new WorkItem."""
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_a_marker = f"SCHEDULER-INTERJECT-A-{marker}"
    completion_a = f"SCHEDULER-INTERJECT-COMPLETE-A-{marker}"
    objective_b_marker = f"SCHEDULER-INTERJECT-B-{marker}"
    completion_b = f"SCHEDULER-INTERJECT-COMPLETE-B-{marker}"
    objective_a = (
        f"{objective_a_marker}. Complete this WorkItem only after the operator "
        "sends a message. On the resume turn, call GetWorkItem, update both "
        "existing todos to completed, then emit a concise completion result "
        f"containing {completion_a} immediately followed by "
        "CompleteWorkItem for the exact current item. Do not wait for more "
        "operator input."
    )
    objective_b = (
        f"{objective_b_marker}. Complete this WorkItem only after the Runtime "
        "resumes it through an autonomous work_queue SystemTick. On that "
        "autonomous turn, inspect the exact current item with ListWorkItems "
        "using filter current and optionally GetWorkItem, update both existing "
        f"todos to completed, then emit a concise completion result containing "
        f"{completion_b} immediately followed by CompleteWorkItem for that "
        "exact item. Do not wait for more operator input."
    )
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-interject-create",
        phase["prompt"].format(
            case_id=case["id"],
            objective_a=json.dumps(objective_a, ensure_ascii=False),
            completion_a=completion_a,
        ),
    )
    waiting = harness.wait_work_item_scheduling_state(
        objective_marker=objective_a_marker,
        expected_scheduling_state="waiting_operator",
        label="scheduler-interject-waiting",
    )
    harness.wait_agent_asleep()
    interject_text = (
        f"Scheduler Docker E2E case {case['id']} interject. Create exactly one "
        f"WorkItem whose objective is "
        f"{json.dumps(objective_b, ensure_ascii=False)}, "
        f"with plan_status ready and exactly these todos: interject-b-seed "
        f"completed, interject-b-complete pending. The expected completion "
        f"marker is {completion_b}. Do not PickWorkItem, WaitFor, or "
        "CompleteWorkItem in this turn. After CreateWorkItem succeeds, end "
        "with a concise acknowledgement."
    )
    harness.prompt("scheduler-interject-b-create", interject_text)
    item_b = harness.wait_work_item(
        objective_marker=objective_b_marker,
        expected_state="completed",
        label="scheduler-interject-b-completed",
    )
    harness.prompt(
        "scheduler-interject-resume",
        f"The operator is resuming WorkItem {marker}. Proceed with the "
        "completion steps described in the objective.",
        work_item_id=waiting["id"],
    )
    item_a = harness.wait_work_item(
        objective_marker=objective_a_marker,
        expected_state="completed",
        label="scheduler-interject-a-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-interject-create",
        baseline,
        ["CreateWorkItem", "PickWorkItem"],
        forbidden + ["GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"],
        message_id=harness.prompt_scope("scheduler-interject-create")["message_id"],
    )
    harness.assert_tools(
        "scheduler-interject-b-create",
        baseline,
        ["CreateWorkItem"],
        forbidden + ["PickWorkItem", "WaitFor", "CompleteWorkItem"],
        message_id=harness.prompt_scope("scheduler-interject-b-create")["message_id"],
    )
    work_item_a_id = item_a["id"]
    work_item_b_id = item_b["id"]
    require(item_a["state"] == "completed", f"WorkItem A not completed: {item_a}")
    require(item_b["state"] == "completed", f"WorkItem B not completed: {item_b}")
    require(work_item_a_id != work_item_b_id, "WorkItem A and B share the same id")
    for item, letter, completion, brief_label in (
        (item_a, "A", completion_a, "scheduler-interject-result-a"),
        (item_b, "B", completion_b, "scheduler-interject-result-b"),
    ):
        brief_id = item.get("result_brief_id")
        require(
            isinstance(brief_id, str) and brief_id,
            f"WorkItem {letter} omitted result brief: {item}",
        )
        brief = harness.brief(brief_id, brief_label)
        require(
            brief.get("work_item_id") == item["id"]
            and completion in (brief.get("text") or ""),
            f"WorkItem {letter} brief mismatch: {brief}",
        )
    snapshot = harness.runtime_db_snapshot("scheduler-interject")
    setup_turn_id, resume_turn_id = require_scheduler_interject_setup(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        create_message_id=harness.prompt_scope("scheduler-interject-create")["message_id"],
        resume_message_id=harness.prompt_scope("scheduler-interject-resume")["message_id"],
    )
    harness.assert_tools(
        "scheduler-interject-a-setup",
        baseline,
        [],
        forbidden + ["GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"],
        turn_ids={setup_turn_id},
    )
    b_turn_ids = {
        row["turn_id"]
        for row in snapshot["turn_records"]
        if row["current_work_item_id"] == work_item_b_id
    }
    harness.assert_tools(
        "scheduler-interject-a-resume",
        baseline,
        ["GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"],
        forbidden + ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        turn_ids={resume_turn_id},
    )
    harness.assert_tools(
        "scheduler-interject-b-autonomous",
        baseline,
        ["ListWorkItems", "UpdateWorkItem", "CompleteWorkItem"],
        forbidden + ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        turn_ids=b_turn_ids,
    )
    # A's setup wait was bound above; B has its independent continuation.
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_b_id,
        expected_source_kinds=("work_item_continuation",),
        conversation_message_ids={
            harness.prompt_scope("scheduler-interject-b-create")["message_id"]
        },
    )
    waits = require_scheduler_wait_terminal(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        wait_kind="operator",
    )
    require_scheduler_engine_wait_resolution(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        wait_ids={wait["wait_condition_id"] for wait in waits},
    )
    require_execution_work_items_terminal(
        snapshot,
        agent_id=harness.agent_id,
        work_item_ids={work_item_a_id, work_item_b_id},
        label="interject",
    )
    harness.restart()
    restarted_items = harness.work_items("scheduler-interject-after-restart")
    for wid, brief_id in (
        (work_item_a_id, item_a.get("result_brief_id")),
        (work_item_b_id, item_b.get("result_brief_id")),
    ):
        restarted = next(item for item in restarted_items if item["id"] == wid)
        require(
            restarted["state"] == "completed"
            and restarted.get("result_brief_id") == brief_id,
            f"interject WorkItem did not survive restart: {restarted}",
        )


def run_scheduler_compaction_continuity_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    """SCHED-E2E-012: WorkItem survives compaction and restart."""
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_marker = f"SCHEDULER-COMPACTION-{marker}"
    completion_marker = f"SCHEDULER-COMPACTION-COMPLETE-{marker}"
    objective = (
        f"{objective_marker}. Complete this WorkItem only after the operator "
        "sends a message. On the resume turn, call GetWorkItem, update both "
        "existing todos to completed, then emit a concise completion result "
        f"containing {completion_marker} immediately followed by "
        "CompleteWorkItem for the exact current item. Do not wait for more "
        "operator input."
    )
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-compaction-create",
        phase["prompt"].format(
            case_id=case["id"],
            objective=json.dumps(objective, ensure_ascii=False),
            completion_marker=completion_marker,
        ),
    )
    waiting = harness.wait_work_item_scheduling_state(
        objective_marker=objective_marker,
        expected_scheduling_state="waiting_operator",
        label="scheduler-compaction-waiting",
    )
    stimulus_snapshot = harness.runtime_db_snapshot("scheduler-compaction-stimulus")
    require_turn_local_compaction(
        stimulus_snapshot,
        label="scheduler-compaction",
    )
    harness.wait_agent_asleep()
    harness.prompt(
        "scheduler-compaction-resume",
        f"The operator is resuming WorkItem {marker}. Proceed with the "
        "completion steps described in the objective.",
        work_item_id=waiting["id"],
    )
    item = harness.wait_work_item(
        objective_marker=objective_marker,
        expected_state="completed",
        label="scheduler-compaction-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-compaction-create",
        baseline,
        ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        forbidden + ["GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"],
        message_id=harness.prompt_scope("scheduler-compaction-create")["message_id"],
    )
    work_item_id = item["id"]
    require(item["state"] == "completed", f"WorkItem not completed: {item}")
    require(
        item["id"] == waiting["id"], "compaction wait-resume changed WorkItem identity"
    )
    result_brief_id = item.get("result_brief_id")
    require(
        isinstance(result_brief_id, str) and result_brief_id,
        f"compaction WorkItem omitted result brief: {item}",
    )
    result_brief = harness.brief(result_brief_id, "scheduler-compaction-result")
    require(
        result_brief.get("work_item_id") == work_item_id
        and completion_marker in (result_brief.get("text") or ""),
        f"compaction completion brief mismatch: {result_brief}",
    )
    snapshot = harness.runtime_db_snapshot("scheduler-compaction")
    resume_turn_ids = {
        row["turn_id"]
        for row in snapshot["turn_records"]
        if row["current_work_item_id"] == work_item_id
    }
    stimulus_turn_ids = {
        row["turn_id"]
        for row in snapshot["turn_records"]
        if row["turn_id"] not in resume_turn_ids
    }
    harness.assert_tools(
        "scheduler-compaction-stimulus",
        baseline,
        ["ExecCommand"],
        forbidden,
        turn_ids=stimulus_turn_ids,
    )
    harness.assert_tools(
        "scheduler-compaction-resume",
        baseline,
        [
            name
            for name in required
            if name in {"GetWorkItem", "UpdateWorkItem", "CompleteWorkItem"}
        ],
        forbidden + ["CreateWorkItem", "PickWorkItem", "WaitFor"],
        turn_ids=resume_turn_ids,
    )
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_id,
        expected_source_kinds=("triggered_wait",),
        conversation_message_ids={
            harness.prompt_scope("scheduler-compaction-create")["message_id"]
        },
    )
    require_turn_local_compaction(
        snapshot,
        label="scheduler-compaction",
    )
    waits = require_scheduler_wait_terminal(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_kind="operator",
    )
    require_scheduler_engine_wait_resolution(
        harness,
        snapshot,
        work_item_id=work_item_id,
        wait_ids={wait["wait_condition_id"] for wait in waits},
    )
    harness.restart()
    restarted_items = harness.work_items("scheduler-compaction-after-restart")
    restarted = next(item for item in restarted_items if item["id"] == work_item_id)
    require(
        restarted["state"] == "completed"
        and restarted.get("result_brief_id") == result_brief_id,
        f"compaction WorkItem did not survive restart: {restarted}",
    )


def run_scheduler_worktree_isolation_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    """SCHED-E2E-013: agent creates and removes a worktree through model tools."""
    harness.initialize_workspace()
    harness.start()
    attached = harness.request(
        "POST",
        harness.agent_path("workspace/attach", control=True),
        {"path": "/acceptance/repo"},
    )
    write_json(harness.evidence / "scheduler-worktree-attach.json", attached)
    workspace_id = attached["workspace_id"]
    branch = f"e2e-worktree-{secrets.token_hex(4)}"
    marker = secrets.token_hex(4)
    objective_marker = f"SCHEDULER-WORKTREE-{marker}"
    completion_marker = f"SCHEDULER-WORKTREE-COMPLETE-{marker}"
    objective = (
        f"{objective_marker}. Create a linked worktree from base_ref main with "
        f"branch {branch}, activate it, verify it is active with "
        "GetWorkspaceState, switch back to the canonical workspace, remove the "
        "worktree, and verify removal. Then complete this WorkItem."
    )
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-worktree-lifecycle",
        phase["prompt"].format(
            case_id=case["id"],
            objective=json.dumps(objective, ensure_ascii=False),
            branch=branch,
            workspace_id=workspace_id,
            completion_marker=completion_marker,
        ),
    )
    item = harness.wait_work_item(
        objective_marker=objective_marker,
        expected_state="completed",
        label="scheduler-worktree-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-worktree-lifecycle",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("scheduler-worktree-lifecycle")["message_id"],
    )
    work_item_id = item["id"]
    require(item["state"] == "completed", f"WorkItem not completed: {item}")
    result_brief_id = item.get("result_brief_id")
    require(
        isinstance(result_brief_id, str) and result_brief_id,
        f"worktree WorkItem omitted result brief: {item}",
    )
    result_brief = harness.brief(result_brief_id, "scheduler-worktree-result")
    require(
        result_brief.get("work_item_id") == work_item_id
        and completion_marker in (result_brief.get("text") or ""),
        f"worktree completion brief mismatch: {result_brief}",
    )
    git_state = harness.docker(
        "exec",
        harness.container,
        "bash",
        "-lc",
        "set -euo pipefail; "
        "git -C /acceptance/repo status --porcelain; "
        "printf '%s\n' '--- worktrees ---'; "
        "git -C /acceptance/repo worktree list --porcelain",
    ).stdout
    (harness.evidence / "scheduler-worktree-git.txt").write_text(git_state)
    status, worktrees = git_state.split("--- worktrees ---\n", 1)
    require(not status.strip(), f"canonical repository is dirty:\n{status}")
    require(
        worktrees.count("worktree ") == 1,
        f"managed worktree was not removed cleanly:\n{worktrees}",
    )
    snapshot = harness.runtime_db_snapshot("scheduler-worktree")
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_id,
        expected_source_kinds=(),
        conversation_message_ids={
            harness.prompt_scope("scheduler-worktree-lifecycle")["message_id"]
        },
    )
    harness.restart()
    restarted_items = harness.work_items("scheduler-worktree-after-restart")
    restarted = next(item for item in restarted_items if item["id"] == work_item_id)
    require(
        restarted["state"] == "completed"
        and restarted.get("result_brief_id") == result_brief_id,
        f"worktree WorkItem did not survive restart: {restarted}",
    )


def run_scheduler_spawn_agent_supervision_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    """SCHED-E2E-014: agent invokes a new subagent and completes parent WorkItem.

    Issue #4577 (path 2): a tolerated retryable storage busy on a required tool
    leaves no successful tool event, so the case is retried within explicit
    attempt and window caps instead of failing on a transient read. The retried
    attempt still has to produce the real success events.
    """
    run_case_with_storage_busy_retry(
        harness,
        "scheduler-spawn-agent-supervision",
        lambda: _run_scheduler_spawn_agent_supervision_attempt(harness, case),
        max_attempts=SPAWN_STORAGE_BUSY_RETRY_MAX_ATTEMPTS,
        max_window_seconds=SPAWN_STORAGE_BUSY_RETRY_MAX_WINDOW_SECONDS,
    )


def _run_scheduler_spawn_agent_supervision_attempt(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_marker = f"SCHEDULER-SPAWN-{marker}"
    completion_marker = f"SCHEDULER-SPAWN-COMPLETE-{marker}"
    child_marker = f"SCHEDULER-SPAWN-CHILD-{marker}"
    objective = (
        f"{objective_marker}. Invoke a new supervised subagent, inspect its task "
        "status, and complete this WorkItem."
    )
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-spawn-and-complete",
        phase["prompt"].format(
            case_id=case["id"],
            objective=json.dumps(objective, ensure_ascii=False),
            child_marker=child_marker,
            completion_marker=completion_marker,
        ),
    )
    item = harness.wait_work_item(
        objective_marker=objective_marker,
        expected_state="completed",
        label="scheduler-spawn-completed",
    )
    required, forbidden = phase_tools(phase)
    create_events = harness.assert_tools(
        "scheduler-spawn-and-complete",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("scheduler-spawn-and-complete")["message_id"],
        # Issue #4577 (path 2, operator 2026-11-26T03:07Z): tolerate bounded
        # retryable storage busy tool failures (domain=storage, retryable=true)
        # instead of the unconditional zero-tool-failure assertion. Anything
        # beyond the caps, or any other tool failure, still fails this case.
        storage_busy_tolerance=StorageBusyTolerance(
            max_events=SPAWN_STORAGE_BUSY_TOLERANCE_MAX_EVENTS,
            max_window_seconds=SPAWN_STORAGE_BUSY_TOLERANCE_MAX_WINDOW_SECONDS,
        ),
    )
    work_item_id = item["id"]
    require(item["state"] == "completed", f"WorkItem not completed: {item}")
    result_brief_id = item.get("result_brief_id")
    require(
        isinstance(result_brief_id, str) and result_brief_id,
        f"spawn WorkItem omitted result brief: {item}",
    )
    result_brief = harness.brief(result_brief_id, "scheduler-spawn-result")
    require(
        result_brief.get("work_item_id") == work_item_id
        and completion_marker in (result_brief.get("text") or ""),
        f"spawn completion brief mismatch: {result_brief}",
    )
    invoke_event = next(
        event
        for event in create_events
        if event["payload"].get("tool_name") == "InvokeAgent"
    )
    invoke_detail = harness.tool_detail(invoke_event, "scheduler-spawn")
    invoke_result = result_value(invoke_detail)
    require(
        isinstance(invoke_result.get("agent_id"), str) and invoke_result["agent_id"],
        f"InvokeAgent result missing agent_id: {invoke_result}",
    )
    task_handle = invoke_result.get("task_handle") or {}
    task_id = task_handle.get("task_id")
    require(
        isinstance(task_id, str) and task_id,
        f"InvokeAgent result missing task_id: {invoke_result}",
    )
    snapshot = harness.runtime_db_snapshot("scheduler-spawn")
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_id,
        expected_source_kinds=(),
        conversation_message_ids={
            harness.prompt_scope("scheduler-spawn-and-complete")["message_id"]
        },
    )
    harness.restart()
    restarted_items = harness.work_items("scheduler-spawn-after-restart")
    restarted = next(item for item in restarted_items if item["id"] == work_item_id)
    require(
        restarted["state"] == "completed"
        and restarted.get("result_brief_id") == result_brief_id,
        f"spawn WorkItem did not survive restart: {restarted}",
    )


def run_scheduler_checkpoint_replay_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    """SCHED-E2E-015: multiple WorkItems survive restart and converge."""
    harness.initialize_workspace()
    harness.start()
    marker = secrets.token_hex(4)
    objective_a_marker = f"SCHEDULER-REPLAY-A-{marker}"
    completion_a = f"SCHEDULER-REPLAY-COMPLETE-A-{marker}"
    objective_b_marker = f"SCHEDULER-REPLAY-B-{marker}"
    completion_b = f"SCHEDULER-REPLAY-COMPLETE-B-{marker}"
    callback = harness.reset_callback("scheduler-replay-callback")
    objective_a = (
        f"{objective_a_marker}. Complete this WorkItem only after an external "
        "inbox wake arrives. When the inbox wake arrives, call PickWorkItem "
        "with clear_blocker=true and a reason to resume this item. On the "
        "resumed turn, call GetWorkItem, update both existing todos to "
        f"completed, then emit a concise completion result containing "
        f"{completion_a} immediately followed by CompleteWorkItem for the "
        "exact current item. Do not wait for more operator input."
    )
    objective_b = (
        f"{objective_b_marker}. Complete this WorkItem only after the Runtime "
        "resumes it through an autonomous work_queue SystemTick. On that "
        "autonomous turn, inspect the exact current item with ListWorkItems "
        "using filter current and optionally GetWorkItem, update both existing "
        f"todos to completed, then emit a concise completion result containing "
        f"{completion_b} immediately followed by CompleteWorkItem for that "
        "exact item. Do not wait for more operator input."
    )
    phase = case["phases"][0]
    baseline, _ = harness.prompt(
        "scheduler-replay-create",
        phase["prompt"].format(
            case_id=case["id"],
            objective_a=json.dumps(objective_a, ensure_ascii=False),
            objective_b=json.dumps(objective_b, ensure_ascii=False),
            completion_a=completion_a,
            completion_b=completion_b,
        ),
    )
    waiting_a = harness.wait_work_item_scheduling_state(
        objective_marker=objective_a_marker,
        expected_scheduling_state="waiting_external",
        label="scheduler-replay-waiting-a",
    )
    item_b = harness.wait_work_item(
        objective_marker=objective_b_marker,
        expected_state="completed",
        label="scheduler-replay-b-completed",
    )
    before_restart_snapshot = harness.runtime_db_snapshot(
        "scheduler-replay-before-restart"
    )
    harness.restart()
    restarted_items = harness.work_items("scheduler-replay-after-restart")
    restarted_a = next(
        item for item in restarted_items if item["id"] == waiting_a["id"]
    )
    restarted_b = next(item for item in restarted_items if item["id"] == item_b["id"])
    require(
        restarted_a.get("scheduling_state") == "waiting_external",
        f"WorkItem A did not survive restart in waiting state: {restarted_a}",
    )
    require(
        restarted_b["state"] == "completed"
        and restarted_b.get("result_brief_id") == item_b.get("result_brief_id"),
        f"WorkItem B did not survive restart: {restarted_b}",
    )
    harness.wait_agent_asleep()
    harness.fire_callback(
        "scheduler-replay-wake",
        callback["trigger_url"],
        {"case_id": case["id"], "marker": marker},
    )
    item_a = harness.wait_work_item(
        objective_marker=objective_a_marker,
        expected_state="completed",
        label="scheduler-replay-a-completed",
    )
    required, forbidden = phase_tools(phase)
    harness.assert_tools(
        "scheduler-replay-create",
        baseline,
        required,
        forbidden,
        message_id=harness.prompt_scope("scheduler-replay-create")["message_id"],
    )
    work_item_a_id = item_a["id"]
    work_item_b_id = item_b["id"]
    require(item_a["state"] == "completed", f"WorkItem A not completed: {item_a}")
    require(item_b["state"] == "completed", f"WorkItem B not completed: {item_b}")
    require(work_item_a_id != work_item_b_id, "WorkItem A and B share the same id")
    for item, letter, completion, brief_label in (
        (item_a, "A", completion_a, "scheduler-replay-result-a"),
        (item_b, "B", completion_b, "scheduler-replay-result-b"),
    ):
        brief_id = item.get("result_brief_id")
        require(
            isinstance(brief_id, str) and brief_id,
            f"WorkItem {letter} omitted result brief: {item}",
        )
        brief = harness.brief(brief_id, brief_label)
        require(
            brief.get("work_item_id") == item["id"]
            and completion in (brief.get("text") or ""),
            f"WorkItem {letter} brief mismatch: {brief}",
        )
    snapshot = harness.runtime_db_snapshot("scheduler-replay")
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        expected_source_kinds=(
            "work_item_continuation",
            "work_item_continuation",
        ),
        conversation_message_ids={
            harness.prompt_scope("scheduler-replay-create")["message_id"]
        },
    )
    require_scheduler_engine_activation_chain(
        harness,
        snapshot,
        work_item_id=work_item_b_id,
        expected_source_kinds=("work_item_continuation",),
        conversation_message_ids={
            harness.prompt_scope("scheduler-replay-create")["message_id"]
        },
    )
    waits = require_scheduler_wait_terminal(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        wait_kind="external",
        expected_status="cancelled",
        require_callback_trigger=True,
        callback_external_trigger_id=callback["external_trigger_id"],
    )
    require_scheduler_engine_wait_resolution(
        harness,
        snapshot,
        work_item_id=work_item_a_id,
        wait_ids={wait["wait_condition_id"] for wait in waits},
        expected_statuses={"cancelled"},
    )
    require_checkpoint_restart_activation_lineage(
        before_restart_snapshot,
        snapshot,
        work_item_id=work_item_a_id,
        wait_id=waits[0]["wait_condition_id"],
    )
    require_execution_work_items_terminal(
        snapshot,
        agent_id=harness.agent_id,
        work_item_ids={work_item_a_id, work_item_b_id},
        label="replay",
    )


def wait_live_check(check: Any, deadline: float, description: str) -> Any:
    """Poll an observable gate, never infer completion from a model's prose."""
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.25)
    raise TimeoutError(f"live acceptance timed out waiting for {description}")


def live_events(harness: CaseHarness, after_seq: int) -> list[dict[str, Any]]:
    events = harness.event_batch("live-observation", after_seq=after_seq)["events"]
    require(
        not [
            event for event in events
            if event["type"] in {"runtime_error", "tool_execution_failed"}
            or event.get("payload", {}).get("tool_name") == "TaskOutput"
        ],
        "live acceptance encountered a runtime/tool failure or forbidden TaskOutput",
    )
    return events


def wait_live_turn(
    harness: CaseHarness, after_seq: int, message_id: str, deadline: float
) -> list[dict[str, Any]]:
    def completed() -> list[dict[str, Any]] | None:
        events = live_events(harness, after_seq)
        turns = {
            event["payload"]["turn_id"]
            for event in events
            if event["type"] == "turn_started"
            and event["payload"].get("message_id") == message_id
        }
        terminals = [
            event for event in events
            if event["type"] == "turn_terminal"
            and event["payload"].get("turn_id") in turns
        ]
        if not terminals:
            return None
        require(
            len(turns) == len(terminals) == 1
            and terminals[0]["payload"]["kind"] == "completed",
            f"live input did not complete exactly one turn: {terminals}",
        )
        return events

    return wait_live_check(completed, deadline, f"terminal for {message_id}")


def live_snapshot(harness: CaseHarness, label: str) -> dict[str, Any]:
    """Add current-schema evidence without changing old-release snapshot readers."""
    snapshot = harness.runtime_db_snapshot(label)
    database = harness.evidence / f"{label}-runtime-state" / "runtime.sqlite"
    connection = sqlite3.connect(f"file:{database}?mode=ro", uri=True)
    try:
        connection.row_factory = sqlite3.Row
        for table in (
            "tasks", "task_result_settlements", "agent_message_deliveries",
            "transcript_entries", "task_result_recovery_admissions",
        ):
            snapshot[table] = sqlite_rows(connection, f"SELECT * FROM {table}")
    finally:
        connection.close()
    write_json(harness.evidence / f"{label}-live-db.json", snapshot)
    return snapshot


def bounded_command_read(path: str) -> str:
    return (
        f"p={shlex.quote(path)}; n=$(wc -c < \"$p\" | tr -d ' '); "
        "h=$(head -c 1024 -- \"$p\" | wc -c | tr -d ' '); "
        "t=$(tail -c 1024 -- \"$p\" | wc -c | tr -d ' '); "
        "e=$(dd if=\"$p\" bs=1 skip=\"$n\" count=1 2>/dev/null | wc -c | tr -d ' '); "
        "printf '{\"path\":%s,\"size\":%s,\"head_bytes\":%s,"
        "\"tail_bytes\":%s,\"eof\":%s}\\n' "
        f"{shlex.quote(json.dumps(path))} "
        '"$n" "$h" "$t" "$(test "$e" -eq 0 && echo true || echo false)"'
    )


def gated_output_command(gate: str) -> str:
    return (
        "head -c 524288 /dev/zero | tr '\\000' x; exec 1>&- 2>&-; "
        f"for i in $(seq 1 4500); do test ! -e {shlex.quote(gate)} "
        "|| exit 0; sleep 0.1; done; exit 93"
    )


def require_live_command_waiting_report(
    snapshot: dict[str, Any], *, agent_id: str, task_id: str,
    parent_turn_id: str, waiting_marker: str,
) -> None:
    require(
        bool(parent_turn_id) and bool(waiting_marker.strip()),
        "command waiting report requires a parent turn and non-empty marker",
    )
    waits = [
        row for row in snapshot["wait_conditions"]
        if row["agent_id"] == agent_id and row["subject_ref"] == task_id
    ]
    require(
        len(waits) == 1 and waits[0]["status"] == "active"
        and waits[0]["kind"] == "task"
        and waits[0]["last_turn_id"] == parent_turn_id
        and waits[0]["work_item_id"] is None
        and not [row for row in snapshot["task_result_settlements"]
                 if row["task_id"] == task_id],
        f"command exact wait was not active before gate release: {waits}",
    )
    reports = [
        (row, json.loads(row["payload_json"])) for row in snapshot["briefs"]
    ]
    matching = [
        (row, brief) for row, brief in reports
        if waiting_marker in (brief.get("text") or "")
    ]
    require(
        len(matching) == 1
        and matching[0][0]["agent_id"] == matching[0][1].get("agent_id") == agent_id
        and matching[0][0]["turn_id"] == matching[0][1].get("turn_id")
        == parent_turn_id
        and matching[0][0]["kind"] == matching[0][1].get("kind") == "result"
        and matching[0][0]["evidence_id"] == matching[0][1].get("id")
        and matching[0][1].get("text", "").strip() == waiting_marker,
        f"missing unique parent-turn waiting Result brief: {matching}",
    )


def require_live_task_reentry(
    snapshot: dict[str, Any], *, agent_id: str, task_id: str, parent_turn_id: str,
    captured: dict[str, Any] | None = None, require_completion: bool = True,
) -> dict[str, Any]:
    from .task_result_oracle import require_task_reentry

    return require_task_reentry(
        snapshot, agent_id=agent_id, task_id=task_id,
        parent_turn_id=parent_turn_id, captured=captured,
        require_completion=require_completion,
    )


def run_live_command_observation_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    harness.initialize_workspace()
    harness.start()
    deadline = time.monotonic() + case["timeout_seconds"]
    marker = secrets.token_hex(4)
    waiting_marker = f"COMMAND-WAITING-{marker}"
    gate = harness.workspace_parent / f".command-release-{marker}"
    remote_gate = f"/acceptance/{gate.name}"
    command = gated_output_command(remote_gate)
    cursor = harness.event_cursor()
    try:
        harness.request(
            "POST", harness.agent_path("prompt", control=True),
            {"text": case["phases"][0]["prompt"].format(
                command=command,
                read_command=bounded_command_read("CONFIRMED_OUTPUT_PATH"),
                waiting_marker=waiting_marker,
                completion_marker=f"COMMAND-REENTERED-{marker}",
            )},
        )

        def waiting() -> dict[str, Any] | None:
            for event in live_events(harness, cursor):
                if event["type"] == "tool_executed" and (
                    event["payload"].get("tool_name") == "WaitFor"
                ):
                    detail = harness.tool_detail(event, "command-wait")
                    if detail.get("status") == "success":
                        return detail
            return None

        wait_detail = wait_live_check(waiting, deadline, "committed task wait")
        wait = result_value(wait_detail)
        task_id = wait.get("resource")
        require(
            wait.get("wake") == "task_result"
            and wait.get("continuation") == "yield_and_wait" and task_id
            and wait_detail["input"].get("delivery") == "final",
            f"WaitFor did not actually yield for the running command: {wait}",
        )
        before = live_snapshot(harness, "command-before-release")
        require_live_command_waiting_report(
            before, agent_id=harness.agent_id, task_id=task_id,
            parent_turn_id=wait_detail["turn_id"], waiting_marker=waiting_marker,
        )
        details = [
            harness.tool_detail(event, "command-before-release")
            for event in live_events(harness, cursor)
            if event["type"] == "tool_executed"
        ]
        statuses = [
            result_value(detail)["task"] for detail in details
            if detail["tool_name"] == "TaskStatus"
            and result_value(detail).get("task", {}).get("task_id") == task_id
        ]
        require(
            len(statuses) == 2 and all(s["status"] == "running" for s in statuses),
            f"EOF was not bracketed by running TaskStatus receipts: {statuses}",
        )
        path = statuses[0].get("command", {}).get("output_path")
        require(
            isinstance(path, str) and path.startswith("/")
            and statuses[1]["command"]["output_path"] == path,
            f"TaskStatus did not confirm a stable absolute output path: {statuses}",
        )
        reads = [
            detail for detail in details
            if detail["tool_name"] == "ExecCommand"
            and detail["input"].get("cmd") == bounded_command_read(path)
        ]
        require(len(reads) == 1, "missing exact bounded read of confirmed output path")
        status_positions = [
            index for index, detail in enumerate(details)
            if detail["tool_name"] == "TaskStatus"
        ]
        require(
            status_positions[0] < details.index(reads[0]) < status_positions[1],
            "running TaskStatus receipts did not bracket the bounded EOF read",
        )
        read_result = result_value(reads[0])
        observed = json.loads(
            exec_command_stdout(harness, read_result, "bounded-running-output") or "{}"
        )
        require(
            read_result.get("exit_status") == 0 and observed.get("path") == path
            and observed.get("size", 0) >= 524288
            and observed.get("head_bytes") == observed.get("tail_bytes") == 1024
            and observed.get("eof") is True,
            f"bounded running-output EOF evidence is invalid: {read_result}",
        )
        promoted = [
            result_value(detail) for detail in details
            if detail["tool_name"] == "ExecCommand"
            and detail["input"].get("cmd") == command
        ]
        require(
            len(promoted) == 1
            and promoted[0].get("task_handle", {}).get("task_id") == task_id
            and promoted[0].get("initial_output_truncated") is True,
            f"large output command did not promote with bounded preview: {promoted}",
        )
        gate.touch()

        def reentry_started() -> str | None:
            for event in live_events(harness, cursor):
                if event["type"] == "turn_started" and (
                    event["payload"].get("message_kind") == "task_result"
                ):
                    return event["payload"]["message_id"]
            return None

        message_id = wait_live_check(reentry_started, deadline, "task-result re-entry")
        wait_live_turn(harness, cursor, message_id, deadline)
        after = live_snapshot(harness, "command-after-reentry")
        task = require_live_task_reentry(
            after, agent_id=harness.agent_id, task_id=task_id,
            parent_turn_id=wait_detail["turn_id"],
        )
        terminal = harness.request("GET", harness.agent_path(f"tasks/{task_id}"))
        capture = terminal.get("command", {}).get("output_capture") or {}
        require(
            task["status"] == terminal["status"] == "completed"
            and terminal["command"].get("exit_status") == 0
            and terminal["command"].get("output_path") == path
            and capture.get("emitted_bytes", 0) >= 524288
            and 0 < capture.get("retained_bytes", 0)
            <= capture.get("retention_limit_bytes", 0),
            f"terminal command state/exit/path mismatch: {terminal}",
        )
        all_details = [
            harness.tool_detail(event, "command-final")
            for event in live_events(harness, cursor)
            if event["type"] == "tool_executed"
        ]
        require(
            [detail["tool_name"] for detail in all_details[:-1]] == [
                "ExecCommand", "TaskStatus", "ExecCommand", "TaskStatus",
                "WaitFor",
            ],
            "command observation did not preserve its exact pre-terminal tool sequence",
        )
        from .task_result_oracle import require_terminal_task_receipt

        settlement = next(
            row for row in after["task_result_settlements"] if row["task_id"] == task_id
        )
        receipt = require_terminal_task_receipt(
            all_details[-1], task_id=task_id, result_message_id=settlement["message_id"],
            activation_id=settlement["activation_id"],
        )
        require(
            all_details[-1]["tool_name"] != "TaskStatus" or receipt["task"] == terminal,
            "model did not verify the same terminal task after genuine re-entry",
        )
    finally:
        gate.touch()
        gate.unlink(missing_ok=True)


def require_live_agent_tail(harness: CaseHarness, *, deadline: float) -> None:
    def remaining_timeout() -> float:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("live acceptance timed out observing agent tail")
        return min(DOCKER_CONTROL_TIMEOUT_SECONDS, remaining)

    cursor: str | None = None
    for follow in (False, True):
        args = [
            "holon", "tail", "--agent", harness.agent_id, "--include-progress",
            "--limit", "2", "--max-bytes", "4096", "--max-events", "8",
            "--timeout-ms", "200",
        ]
        if follow:
            args.extend(["--follow", "--cursor", cursor])
        result = harness.docker(
            "exec", harness.container, *args, check=False,
            timeout=remaining_timeout(),
        )
        label = "agent-tail-follow" if follow else "agent-tail-snapshot"
        write_json(harness.evidence / f"{label}.json", {
            "exit_status": result.returncode,
            "stdout": result.stdout, "stderr": result.stderr,
        })
        require(result.returncode == 0, f"{label} failed: {result.stderr}")
        records = [json.loads(line) for line in result.stdout.splitlines()]
        require(
            0 < len(result.stdout.encode()) <= 4096 and records
            and records[-1].get("type") == "end"
            and records[-1].get("stop_reason") in {"snapshot", "timeout", "budget"}
            and isinstance(records[-1].get("cursor"), str)
            and all(
                record.get("scope") == "agent"
                and record.get("agent_id") == harness.agent_id
                and "task_id" not in record
                for record in records
            ),
            f"{label} violated bounded agent-only observation: {records}",
        )
        cursor = records[-1]["cursor"]
    null = harness.docker(
        "exec", harness.container, "sh", "-c",
        'holon tail --agent "$1" --include-progress --max-bytes 4096 >/dev/null',
        "sh", harness.agent_id, check=False, timeout=remaining_timeout(),
    )
    write_json(harness.evidence / "agent-tail-null-device.json", {
        "exit_status": null.returncode, "stderr": null.stderr,
    })
    require(null.returncode == 0, f"tail to /dev/null failed: {null.stderr}")


def require_live_input_batch(
    snapshot: dict[str, Any], *, recipient: str, sender: str, message_ids: list[str],
    reply_details: list[dict[str, Any]],
) -> None:
    require(
        [detail["input"].get("reply_context_id") for detail in reply_details]
        == message_ids
        and all(detail["input"].get("agent_id") == sender for detail in reply_details),
        "replies did not select every original route in receive order",
    )
    turns = [
        json.loads(row["payload_json"]) for row in snapshot["turn_records"]
        if row["agent_id"] == recipient and row["trigger_message_id"] == message_ids[0]
    ]
    require(len(turns) == 1, f"ordinary burst did not have one anchor turn: {turns}")
    turn = turns[0]
    initial = turn.get("idle_input_batch") or {}
    live = turn.get("live_input_batches") or []
    initial_items = initial.get("items", [])
    live_items = [item for batch in live for item in batch["items"]]
    require(
        [item["message_id"] for item in initial_items] == message_ids[:2]
        and [item["message_id"] for item in live_items] == message_ids[2:]
        and turn["input_message_ids"] == message_ids
        and (turn.get("trigger") or {}).get("message_id") == message_ids[0]
        and initial.get("sender_agent_id") == sender
        and initial.get("rendered_bytes", 0) <= 24576
        and 1 <= len(live) <= 4
        and sum(batch["rendered_bytes"] for batch in live) <= 98304
        and initial.get("activation_id")
        and all(
            batch["safe_point"]["provider_round"] > 1
            and batch["safe_point"]["activation_id"]
            == batch["activation_id"] == initial["activation_id"]
            for batch in live
        ),
        f"initial/live batching, ordering, safe-point or budgets mismatch: {turn}",
    )
    originals = {
        row["message_id"]: json.loads(row["payload_json"])
        for row in snapshot["messages"] if row["message_id"] in message_ids
    }
    require(len(originals) == 4, "original ordinary messages were lost")
    receive_order = [
        original["id"] for original in sorted(
            originals.values(), key=lambda original: original["message_seq"]
        )
    ]
    require(receive_order == message_ids, f"receive order changed: {receive_order}")
    for item, detail in zip(initial_items + live_items, reply_details):
        message_id = item["message_id"]
        original = originals[message_id]
        marker = original["body"]["text"].split(":", 1)[0]
        expected_ack = f"ACK {marker}"
        require(
            marker.startswith("BATCH-")
            and detail["input"].get("message") == expected_ack,
            f"reply tool input did not acknowledge original {message_id}: {detail}",
        )
        provenance_line = next(
            line for line in item["rendered"].splitlines()
            if line.startswith("  provenance: ")
        )
        provenance = json.loads(provenance_line.removeprefix("  provenance: "))
        require(
            item["source_ref"] == f"message:{message_id}"
            and item["rendered"].endswith(original["body"]["text"] + "\n")
            and original.get("work_item_id") is None
            and original["authority_class"] == "runtime_instruction"
            and original["routing_context"]["sender_agent_id"] == sender
            and original["routing_context"]["recipient_agent_id"] == recipient
            and provenance.get("source_refs") == original.get("source_refs", {})
            and all(provenance.get(key) == original.get(key) for key in (
                "id", "created_at", "origin", "authority_class", "priority",
                "delivery_surface", "admission_context", "routing_context",
                "correlation_id", "causation_id",
            )),
            f"original identity/provenance was not preserved: {item}",
        )
        incoming = [
            row for row in snapshot["transcript_entries"]
            if row["message_id"] == message_id and row["kind"] == "incoming_message"
            and row["agent_id"] == recipient
        ]
        deliveries = [
            row for row in snapshot["agent_message_deliveries"]
            if row["message_id"] == message_id
        ]
        consumed = [
            row for row in snapshot["queue_entries"]
            if row["message_id"] == message_id
            and row["status"] in {"processed", "interjected"}
        ]
        require(
            len(incoming) == len(deliveries) == len(consumed) == 1
            # The anchor's ingress transcript precedes turn creation. Followers
            # instead persist their exact canonical attachment turn atomically.
            and (
                incoming[0]["turn_id"] == turn["turn_id"]
                or (message_id == message_ids[0] and incoming[0]["turn_id"] is None)
            )
            and consumed[0]["status"]
            == ("processed" if message_id == message_ids[0] else "interjected")
            and deliveries[0]["state"] == "consumed",
            f"input was not consumed exactly once in the batched turn: {message_id}",
        )
        replies = [
            json.loads(row["payload_json"]) for row in snapshot["messages"]
            if row["agent_id"] == sender
            and (json.loads(row["payload_json"]).get("routing_context") or {}).get(
                "in_reply_to_message_id"
            ) == message_id
        ]
        require(
            len(replies) == 1
            and replies[0]["routing_context"]["sender_agent_id"] == recipient
            and replies[0]["routing_context"]["recipient_agent_id"] == sender
            and replies[0]["routing_context"].get("correlation_id")
            == original["routing_context"].get("correlation_id"),
            f"original reply route was lost or duplicated: {replies}",
        )
        require(
            (replies[0].get("body") or {}).get("text") == expected_ack,
            f"canonical reply did not acknowledge original {message_id}: {replies}",
        )
    require(
        not [row for row in snapshot["turn_records"]
             if row["agent_id"] == recipient
             and row["trigger_message_id"] in message_ids[1:]],
        "a batched follower was activated a second time",
    )


def run_live_input_batch_case(harness: CaseHarness, case: dict[str, Any]) -> None:
    harness.initialize_workspace()
    harness.start()
    deadline = time.monotonic() + case["timeout_seconds"]
    marker = secrets.token_hex(4)
    sender = copy.copy(harness)
    sender.agent_id = f"batch-sender-{marker}"
    harness.request(
        "POST", sender.agent_path("create", control=True), {},
        expected_status=(200, 202),
    )
    sender.wait_default_bootstrap_turn_settled()
    gates = [
        harness.workspace_parent / f".{stage}-{marker}"
        for stage in ("initial-release", "initial-ready", "live-release", "live-ready")
    ]
    initial_release, initial_ready, live_release, live_ready = gates

    def command(release: Path, ready: Path) -> str:
        return (
            f"touch /acceptance/{ready.name}; "
            f"for i in $(seq 1 4500); do test ! -e /acceptance/{release.name} "
            "|| exit 0; sleep 0.1; done; exit 94"
        )

    cursor = harness.event_cursor()
    message_ids: list[str] = []
    try:
        setup = harness.request(
            "POST", harness.agent_path("prompt", control=True),
            {"text": case["phases"][0]["prompt"].format(
                sender_id=sender.agent_id,
                initial_command=command(initial_release, initial_ready),
                live_command=command(live_release, live_ready),
            )},
        )
        wait_live_check(initial_ready.is_file, deadline, "initial foreground gate")
        for stage in range(2):
            sender.timeout_seconds = max(1, int(deadline - time.monotonic()))
            label = f"batch-send-{stage}"
            sender_cursor = sender.event_cursor()
            objective_marker = f"BATCH-SEND-{marker}-{stage}"
            created = sender.request(
                "POST", sender.agent_path("work-items", control=True),
                {"objective": f"{objective_marker}. On the autonomous work_queue turn, "
                f"send exactly two ordinary messages sequentially to agent "
                f"{harness.agent_id} with SendAgentMessage. First message text: "
                f"'BATCH-{marker}-{stage * 2 + 1}: value={stage * 2 + 1}'. "
                f"Second: 'BATCH-{marker}-{stage * 2 + 2}: correction value="
                f"{stage * 2 + 2}'. Do not use InvokeAgent or forward. "
                "Do not create another WorkItem. After both sends, CompleteWorkItem "
                "for this exact item with a concise report. Any later acknowledgements "
                "are informational: do not reply to them or send further messages.",
                "plan_status": "ready"},
            )
            sender.wait_work_item(
                objective_marker=objective_marker, expected_state="completed",
                label=label,
            )
            events = live_events(sender, sender_cursor)
            sends = [
                sender.tool_detail(event, label) for event in events
                if event["type"] == "tool_executed"
                and event["payload"].get("tool_name") == "SendAgentMessage"
            ]
            require(len(sends) == 2, f"sender did not send exactly two inputs: {sends}")
            for detail in sends:
                result = result_value(detail)
                require(
                    result.get("outcome") == "accepted"
                    and detail["work_item_id"] == created["id"],
                    f"send rejected or was not in the autonomous sender WorkItem: {detail}",
                )
                message_ids.append(result["message_id"])
            if stage == 0:
                queued = live_snapshot(harness, "batch-initial-queued")
                require(
                    all(any(row["message_id"] == mid and row["status"] == "queued"
                            for row in queued["queue_entries"]) for mid in message_ids),
                    "initial messages were not both queued behind the foreground gate",
                )
                initial_release.touch()
                wait_live_turn(harness, cursor, setup["message_id"], deadline)
                wait_live_check(live_ready.is_file, deadline, "ordinary-turn safe-point gate")
        queued = live_snapshot(harness, "batch-live-queued")
        require(
            all(any(row["message_id"] == mid and row["status"] == "queued"
                    for row in queued["queue_entries"]) for mid in message_ids[2:]),
            "live inputs were not queued while the ordinary turn was in its tool gate",
        )
        live_release.touch()
        events = wait_live_turn(harness, cursor, message_ids[0], deadline)
        sends = [
            harness.tool_detail(event, "batch-reply")
            for event in events
            if event["type"] == "tool_executed"
            and event["payload"].get("tool_name") == "SendAgentMessage"
        ]
        require_live_input_batch(
            live_snapshot(harness, "batch-completed"),
            recipient=harness.agent_id, sender=sender.agent_id, message_ids=message_ids,
            reply_details=sends,
        )
        require_live_agent_tail(harness, deadline=deadline)
    finally:
        for gate in (initial_release, live_release):
            gate.touch()
        for gate in gates:
            gate.unlink(missing_ok=True)


def run_scheduler_timer_admission_recovery_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    from .timer_admission import run_case

    run_case(harness, case)


def run_scheduler_timer_online_admission_case(
    harness: CaseHarness, case: dict[str, Any]
) -> None:
    from .timer_admission import run_case

    run_case(harness, case, restart_before_first_dispatch=False)


CASE_RUNNERS = {
    "runtime-auth-model-delivery": run_runtime_case,
    "runtime-agent-lifecycle": run_runtime_agent_lifecycle_case,
    "runtime-shared-credential-delete": run_runtime_shared_credential_delete_case,
    "runtime-upgrade-v030": run_runtime_upgrade_previous_release_case,
    "runtime-upgrade-interrupted-schema47": (
        run_runtime_upgrade_interrupted_schema47_case
    ),
    "memory-agent-home-persistence": run_memory_case,
    "workspace-restart-lifecycle": run_workspace_case,
    "workitem-wait-restart-complete": run_workitem_case,
    "runtime-bootstrap-first-task": run_runtime_bootstrap_first_task_case,
    "scheduler-task-wait-resume": run_scheduler_task_wait_resume_case,
    "scheduler-provider-failure-work-queue-retry": (
        run_scheduler_provider_failure_retry_case
    ),
    "scheduler-multi-workitem-scheduling": run_scheduler_multi_workitem_case,
    "scheduler-external-wait-resume": run_scheduler_external_wait_resume_case,
    "scheduler-operator-wait-resume": run_scheduler_operator_wait_resume_case,
    "scheduler-concurrent-claim-fencing": run_scheduler_concurrent_claim_fencing_case,
    "scheduler-operator-interject-during-wait": run_scheduler_operator_interject_during_wait_case,
    "scheduler-compaction-continuity": run_scheduler_compaction_continuity_case,
    "scheduler-worktree-isolation": run_scheduler_worktree_isolation_case,
    "scheduler-spawn-agent-supervision": run_scheduler_spawn_agent_supervision_case,
    "scheduler-checkpoint-replay": run_scheduler_checkpoint_replay_case,
    "scheduler-timer-admission-recovery": run_scheduler_timer_admission_recovery_case,
    "scheduler-timer-online-admission": run_scheduler_timer_online_admission_case,
    "live-command-output-reentry": run_live_command_observation_case,
    "live-input-batch-safe-point": run_live_input_batch_case,
}


def validate_manifest(manifest: dict[str, Any]) -> None:
    require(manifest.get("version") == 2, "manifest version must be 2")
    fixture_corpus_revision = manifest.get("scheduler_fixture_corpus_revision")
    require(
        isinstance(fixture_corpus_revision, str) and fixture_corpus_revision,
        "scheduler_fixture_corpus_revision must be non-empty",
    )
    cases = manifest.get("cases")
    require(isinstance(cases, list) and cases, "manifest cases must be non-empty")
    profiles = manifest.get("profiles", {})
    require(isinstance(profiles, dict), "manifest profiles must be an object")
    for profile_id, profile in profiles.items():
        require(
            isinstance(profile_id, str) and profile_id,
            "profile id must be non-empty",
        )
        require(isinstance(profile, dict), f"profile {profile_id} must be an object")
        require(
            profile.get("provider_mode", "live") in {"live", "stub"},
            f"profile {profile_id} has invalid provider_mode",
        )
        require(
            profile.get("gate_kind", "required") in {"required", "live_canary"},
            f"profile {profile_id} has invalid gate_kind",
        )
        require(
            profile.get("tool_assertion_mode", "strict") in {"strict", "observe"},
            f"profile {profile_id} has invalid tool_assertion_mode",
        )
        if profile.get("gate_kind") == "live_canary":
            require(
                profile.get("provider_mode", "live") == "live",
                f"profile {profile_id} live canary must use live provider mode",
            )
            require(
                profile.get("tool_assertion_mode") == "observe",
                f"profile {profile_id} live canary must observe tool assertions",
            )
        required = profile.get("required_coverage_ids", [])
        require(
            isinstance(required, list)
            and len(required) == len(set(required))
            and all(isinstance(value, str) and value for value in required),
            f"profile {profile_id} required_coverage_ids must be unique strings",
        )
        case_ids = profile.get("case_ids", [])
        require(
            isinstance(case_ids, list)
            and len(case_ids) == len(set(case_ids))
            and all(isinstance(value, str) and value for value in case_ids),
            f"profile {profile_id} case_ids must be unique strings",
        )
    strict_live_case_ids = {
        case_id
        for profile in profiles.values()
        if profile.get("provider_mode", "live") == "live"
        and profile.get("tool_assertion_mode", "strict") == "strict"
        for case_id in profile.get("case_ids", [])
    }
    seen: set[str] = set()
    for case in cases:
        case_id = case.get("id")
        require(isinstance(case_id, str) and case_id, "case id must be non-empty")
        require(case_id not in seen, f"duplicate case id: {case_id}")
        seen.add(case_id)
        require(case_id in CASE_RUNNERS, f"case has no registered runner: {case_id}")
        require(
            case.get("tier") in {"core", "extended", "published"},
            f"{case_id} has invalid tier",
        )
        require(
            isinstance(case.get("tags"), list),
            f"{case_id} tags must be a list",
        )
        require(
            isinstance(case.get("timeout_seconds"), int)
            and case["timeout_seconds"] > 0,
            f"{case_id} timeout_seconds must be positive",
        )
        if "requires_model" in case:
            require(
                isinstance(case["requires_model"], bool),
                f"{case_id} requires_model must be boolean",
            )
        if "requires_previous_image" in case:
            require(
                isinstance(case["requires_previous_image"], bool),
                f"{case_id} requires_previous_image must be boolean",
            )
        if "tool_assertion_mode" in case:
            require(
                case["tool_assertion_mode"] in {"strict", "observe"},
                f"{case_id} has invalid tool_assertion_mode",
            )
        result_schema_revision_snapshot = case.get(
            "result_schema_revision_snapshot"
        )
        require(
            result_schema_revision_snapshot is None
            or (
                isinstance(result_schema_revision_snapshot, str)
                and result_schema_revision_snapshot
                and "/" not in result_schema_revision_snapshot
            ),
            f"{case_id} result_schema_revision_snapshot must be a file label",
        )
        coverage_ids = case.get("coverage_ids", [])
        require(
            isinstance(coverage_ids, list)
            and len(coverage_ids) == len(set(coverage_ids))
            and all(isinstance(value, str) and value for value in coverage_ids),
            f"{case_id} coverage_ids must be unique strings",
        )
        provider_mode = case.get("provider_mode", "live")
        require(
            provider_mode in {"live", "stub"},
            f"{case_id} has invalid provider_mode",
        )
        if provider_mode == "stub":
            require(
                isinstance(case.get("stub_scenario"), str) and case["stub_scenario"],
                f"{case_id} stub provider mode requires stub_scenario",
            )
        # Tool assertions gate a case only where they are strict. Observe-mode
        # cases (live canaries) record a shell-hidden tool instead of failing,
        # and a replay-compat scenario without its own live ``provider_mode``
        # is gated through a stub profile unless a strict live profile runs it.
        strict_tool_assertions = (
            case.get("tool_assertion_mode", "strict") == "strict"
            and (
                "provider_mode" in case
                or not case.get("stub_scenario")
                or case_id in strict_live_case_ids
            )
        )
        credential_delivery = case.get("credential_delivery", "env")
        require(
            credential_delivery in {"env", "api"},
            f"{case_id} has invalid credential_delivery",
        )
        if credential_delivery == "api":
            require(
                provider_mode == "live"
                and case.get("requires_model", True) is True,
                f"{case_id} api credential delivery requires the real model",
            )
        runtime_env = case.get("runtime_env", {})
        require(
            isinstance(runtime_env, dict), f"{case_id} runtime_env must be an object"
        )
        require(
            "HOLON_SCHEDULER" not in runtime_env,
            f"{case_id} must not configure the retired HOLON_SCHEDULER selector",
        )
        require(
            all(
                isinstance(name, str)
                and name.startswith("HOLON_")
                and isinstance(value, str)
                for name, value in runtime_env.items()
            ),
            f"{case_id} runtime_env must contain HOLON_ string entries",
        )
        model_runtime_override = case.get("model_runtime_override", {})
        require(
            isinstance(model_runtime_override, dict)
            and all(
                name
                in {
                    "prompt_budget_estimated_tokens",
                    "compaction_trigger_estimated_tokens",
                    "compaction_keep_recent_estimated_tokens",
                }
                and isinstance(value, int)
                and value > 0
                for name, value in model_runtime_override.items()
            ),
            f"{case_id} model_runtime_override must contain positive supported integers",
        )
        prompt_budget = model_runtime_override.get("prompt_budget_estimated_tokens")
        compaction_trigger = model_runtime_override.get(
            "compaction_trigger_estimated_tokens"
        )
        keep_recent = model_runtime_override.get(
            "compaction_keep_recent_estimated_tokens"
        )
        require(
            prompt_budget is None
            or compaction_trigger is None
            or compaction_trigger <= prompt_budget,
            f"{case_id} compaction trigger exceeds prompt budget",
        )
        require(
            compaction_trigger is None
            or keep_recent is None
            or keep_recent <= compaction_trigger,
            f"{case_id} compaction keep-recent exceeds trigger",
        )
        phases = case.get("phases")
        require(isinstance(phases, list) and phases, f"{case_id} needs phases")
        phase_ids: set[str] = set()
        for phase in phases:
            phase_id = phase.get("id")
            require(
                isinstance(phase_id, str) and phase_id,
                f"{case_id} phase id must be non-empty",
            )
            require(
                phase_id not in phase_ids,
                f"{case_id} has duplicate phase {phase_id}",
            )
            phase_ids.add(phase_id)
            require(
                isinstance(phase.get("prompt"), str) and phase["prompt"],
                f"{case_id}/{phase_id} prompt must be non-empty",
            )
            required, forbidden = phase_tools(phase)
            require(
                all(isinstance(name, str) and name for name in required + forbidden),
                f"{case_id}/{phase_id} tool names must be non-empty strings",
            )
            require(
                not set(required).intersection(forbidden),
                f"{case_id}/{phase_id} has required/forbidden tool overlap",
            )
            if (
                provider_mode == "live"
                and case.get("requires_model", True)
                and strict_tool_assertions
            ):
                unexposed = sorted(
                    set(required).intersection(LIVE_SHELL_UNEXPOSED_MODEL_TOOLS)
                )
                require(
                    not unexposed,
                    f"{case_id}/{phase_id} live real-model case requires "
                    f"shell-hidden or unexposed model tools {unexposed}; use "
                    "the equivalent holon CLI via ExecCommand or mark "
                    "provider_mode='stub' for replay-compat scenarios",
                )
    known_case_ids = {case["id"] for case in cases}
    cases_by_id = {case["id"]: case for case in cases}
    known_coverage_ids = {
        coverage_id for case in cases for coverage_id in case.get("coverage_ids", [])
    }
    for profile_id, profile in profiles.items():
        profile_case_ids = profile.get("case_ids", [])
        unknown = sorted(set(profile_case_ids) - known_case_ids)
        require(not unknown, f"profile {profile_id} has unknown cases: {unknown}")
        unknown_coverage = sorted(
            set(profile.get("required_coverage_ids", [])) - known_coverage_ids
        )
        require(
            not unknown_coverage,
            f"profile {profile_id} has unknown coverage ids: {unknown_coverage}",
        )
        if profile.get("provider_mode", "live") == "stub":
            missing_stub_scenarios = sorted(
                case_id
                for case_id in profile_case_ids
                if not cases_by_id[case_id].get("stub_scenario")
            )
            require(
                not missing_stub_scenarios,
                f"profile {profile_id} cases require stub_scenario: "
                f"{missing_stub_scenarios}",
            )
        else:
            stub_cases_in_live_profile = sorted(
                case_id
                for case_id in profile_case_ids
                if cases_by_id[case_id].get("provider_mode", "live") == "stub"
            )
            require(
                not stub_cases_in_live_profile,
                f"live profile {profile_id} cannot include stub-only cases: "
                f"{stub_cases_in_live_profile}",
            )


def select_cases(
    manifest: dict[str, Any],
    *,
    requested: list[str] | None,
    suite: str,
    tags: list[str],
) -> list[dict[str, Any]]:
    cases = manifest["cases"]
    if requested:
        unknown = sorted(set(requested) - {case["id"] for case in cases})
        require(not unknown, f"unknown cases: {', '.join(unknown)}")
        selected = [case for case in cases if case["id"] in requested]
    else:
        selected = [case for case in cases if case["tier"] == suite]
    if tags:
        selected = [
            case for case in selected if set(tags).issubset(set(case.get("tags", [])))
        ]
    require(selected, "case selection is empty")
    return selected


def resolve_profile(manifest: dict[str, Any], profile_id: str | None) -> dict[str, Any]:
    if profile_id is None:
        return {
            "gate_kind": "suite",
            "provider_mode": "live",
            "tool_assertion_mode": "strict",
            "required_coverage_ids": [],
        }
    profiles = manifest.get("profiles", {})
    require(profile_id in profiles, f"unknown profile: {profile_id}")
    return profiles[profile_id]


def expand_case_matrix(
    cases: list[dict[str, Any]], *, scheduler_matrix: bool
) -> list[tuple[dict[str, Any], str | None]]:
    return [
        (case, engine)
        for case in cases
        for engine in (
            SCHEDULER_ENGINES
            if scheduler_matrix and "scheduler" in case.get("tags", [])
            else (None,)
        )
    ]


def parse_env_file(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    for line in path.read_text().splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        name, value = stripped.split("=", 1)
        values[name.strip()] = value.strip().strip("'\"")
    return values


def secret_scan(evidence_root: Path, secrets_to_find: list[str]) -> dict[str, Any]:
    findings: list[dict[str, str]] = []
    for path in sorted(evidence_root.rglob("*")):
        if not path.is_file() or path.name == "secret-scan.json":
            continue
        try:
            text = path.read_text(errors="replace")
        except OSError:
            continue
        relative = str(path.relative_to(evidence_root))
        for index, value in enumerate(secrets_to_find):
            if len(value) >= 8 and value in text:
                findings.append({"path": relative, "kind": f"secret-value-{index + 1}"})
        if BEARER_SECRET_PATTERN.search(text):
            findings.append({"path": relative, "kind": "bearer-header"})
        if CALLBACK_CAPABILITY_SCAN_PATTERN.search(text):
            findings.append({"path": relative, "kind": "callback-capability"})
    result = {
        "schema_version": EVIDENCE_SCHEMA_VERSION,
        "status": "pass" if not findings else "fail",
        "findings": findings,
    }
    write_json(evidence_root / "secret-scan.json", result)
    if findings:
        quarantine_secret_findings(evidence_root, findings)
    return result


def quarantine_secret_findings(
    evidence_root: Path, findings: list[dict[str, str]]
) -> None:
    by_path: dict[str, set[str]] = {}
    for finding in findings:
        by_path.setdefault(finding["path"], set()).add(finding["kind"])
    for relative, kinds in by_path.items():
        path = evidence_root / relative
        try:
            if path.is_file():
                path.write_text(
                    "Evidence file quarantined because the secret scan reported "
                    f"{', '.join(sorted(kinds))}. See secret-scan.json for metadata.\n"
                )
        except OSError:
            continue


MEMORY_SNIPPET_HIGHLIGHT_RE = re.compile(r"\[([^\[\]]+)\]")
MEMORY_SNIPPET_SENTINELS = ("\ue000", "\ue001")
MEMORY_CJK_RUN_RE = re.compile(r"[\u3400-\u9fff]{2,}")
MEMORY_CJK_BIGRAM_LEAK_RE = re.compile(
    r"(?<![\u3400-\u9fff])([\u3400-\u9fff])([\u3400-\u9fff]) \2([\u3400-\u9fff])(?![\u3400-\u9fff])"
)


def unhighlight_memory_snippet(snippet: str) -> str:
    """Strip FTS5 `[term]` match highlights while keeping surrounding text."""
    return MEMORY_SNIPPET_HIGHLIGHT_RE.sub(r"\1", snippet)


def memory_search_result_matches_marker(
    result: dict[str, Any], marker: str
) -> bool:
    if not isinstance(result, dict):
        return False
    snippet = result.get("snippet")
    if isinstance(snippet, str) and marker in unhighlight_memory_snippet(snippet):
        return True
    return marker in json.dumps(result, ensure_ascii=False)


def has_cjk_bigram_leak(text: str, marker: str = "") -> bool:
    if MEMORY_CJK_BIGRAM_LEAK_RE.search(text):
        return True
    if marker:
        for run in MEMORY_CJK_RUN_RE.findall(marker):
            first_bigram = run[:2]
            if re.search(
                rf"{re.escape(marker)}\s+{re.escape(first_bigram)}(?:\s|$)", text
            ):
                return True
    return False


def memory_value(result: dict[str, Any]) -> dict[str, Any]:
    memory = result.get("memory")
    return memory if isinstance(memory, dict) else result


def image_identity(image: str) -> dict[str, Any]:
    result = run(
        ["docker", "image", "inspect", image, "--format", "{{json .}}"],
        check=False,
    )
    if result.returncode != 0:
        return {"ref": image, "id": None, "repo_digests": []}
    inspected = json.loads(result.stdout)
    return {
        "ref": image,
        "id": inspected.get("Id"),
        "repo_digests": inspected.get("RepoDigests") or [],
    }


def collect_case_metrics(evidence: Path) -> dict[str, Any]:
    tool_counts: dict[str, int] = {}
    behavioral_variances: list[dict[str, Any]] = []
    provider_rounds = 0
    provider_attempts = 0
    seen_event_seqs: set[int] = set()
    token_usage = {"input_tokens": 0, "output_tokens": 0, "total_tokens": 0}
    for path in evidence.glob("*-events.json"):
        try:
            events = json.loads(path.read_text()).get("events", [])
        except (OSError, json.JSONDecodeError):
            continue
        for event in events:
            event_seq = event.get("event_seq")
            if isinstance(event_seq, int):
                if event_seq in seen_event_seqs:
                    continue
                seen_event_seqs.add(event_seq)
            event_type = event.get("type")
            if event_type == "tool_executed":
                name = event.get("payload", {}).get("tool_name", "unknown")
                tool_counts[name] = tool_counts.get(name, 0) + 1
            if event_type == "provider_round_completed":
                provider_rounds += 1
                payload = event.get("payload", {})
                # Public event payloads strip attempt timelines, so public
                # evidence reports zero attempts; counts only reflect
                # evidence that still carries timelines.
                provider_attempts += len(
                    (payload.get("provider_attempt_timeline") or {}).get("attempts")
                    or []
                )
                usage = payload.get("token_usage") or {}
                for key in token_usage:
                    token_usage[key] += int(usage.get(key) or 0)
    for path in evidence.glob("*-tool-observation.json"):
        try:
            observation = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError):
            continue
        missing = list(observation.get("missing") or [])
        forbidden_actual = list(observation.get("forbidden_actual") or [])
        if missing or forbidden_actual:
            behavioral_variances.append(
                {
                    "scope": path.name.removesuffix("-tool-observation.json"),
                    "missing_tools": missing,
                    "forbidden_tools_used": forbidden_actual,
                }
            )
    return {
        "tool_counts": tool_counts,
        "behavioral_variances": behavioral_variances,
        "provider_rounds": provider_rounds,
        "provider_attempts": provider_attempts,
        "provider_retries": max(0, provider_attempts - provider_rounds),
        "token_usage": token_usage,
    }


def collect_case_schema_revision(
    evidence: Path,
    result_snapshot: str | None = None,
) -> int | None:
    if result_snapshot is not None:
        path = evidence / f"{result_snapshot}-runtime-db.json"
        require(
            path.is_file(),
            f"result schema revision snapshot is missing for case "
            f"{evidence.name}: {path.name}",
        )
        try:
            value = json.loads(path.read_text()).get("schema_revision")
        except (OSError, json.JSONDecodeError) as error:
            raise AssertionError(
                f"result schema revision snapshot is invalid for case "
                f"{evidence.name}: {path.name}: {error}"
            ) from error
        require(
            isinstance(value, int),
            f"result schema revision snapshot has no revision for case "
            f"{evidence.name}: {path.name}",
        )
        return value

    revisions = set()
    for path in evidence.glob("*-runtime-db.json"):
        try:
            value = json.loads(path.read_text()).get("schema_revision")
        except (OSError, json.JSONDecodeError):
            continue
        if isinstance(value, int):
            revisions.add(value)
    require(
        len(revisions) <= 1,
        f"runtime schema revision changed during case {evidence.name}: {revisions}",
    )
    return next(iter(revisions), None)


def scheduler_acceptance_report(
    *,
    run_record: dict[str, Any],
    case_results: list[dict[str, Any]],
    fixture_corpus_revision: str,
    required_coverage_ids: set[str],
) -> dict[str, Any]:
    scheduler_results = [
        result
        for result in case_results
        if result.get("scheduler_engine") in SCHEDULER_ENGINES
    ]
    expected_cases = set(required_coverage_ids)
    engines = []
    all_revisions = set()
    diagnostics = []
    missing_schema_revision_cases = sorted(
        result["id"]
        for result in scheduler_results
        if result.get("schema_revision") is None
    )
    if missing_schema_revision_cases:
        diagnostics.append(
            {
                "code": "missing_schema_revision_cases",
                "cases": missing_schema_revision_cases,
                "case_timeouts": sorted(
                    result["id"]
                    for result in scheduler_results
                    if result["id"] in missing_schema_revision_cases
                    and result.get("failure_kind") == "case_timeout"
                ),
                "evidence_collection_failures": sorted(
                    result["id"]
                    for result in scheduler_results
                    if result["id"] in missing_schema_revision_cases
                    and result.get("evidence_collection_error")
                ),
            }
        )
    for engine in SCHEDULER_ENGINES:
        results = [
            result
            for result in scheduler_results
            if result["scheduler_engine"] == engine
        ]
        coverage_counts: dict[str, int] = {}
        for result in results:
            for coverage_id in result.get("coverage_ids", [result["base_id"]]):
                coverage_counts[coverage_id] = coverage_counts.get(coverage_id, 0) + 1
        actual_cases = set(coverage_counts)
        matrix_complete = actual_cases == expected_cases and all(
            count == 1 for count in coverage_counts.values()
        )
        revisions = {
            result["schema_revision"]
            for result in results
            if result.get("schema_revision") is not None
        }
        schema_complete = len(revisions) == 1 and all(
            result.get("schema_revision") in revisions for result in results
        )
        if not matrix_complete:
            diagnostics.append(
                {
                    "code": "engine_case_matrix_incomplete",
                    "engine": engine,
                    "missing_cases": sorted(expected_cases - actual_cases),
                    "extra_cases": sorted(actual_cases - expected_cases),
                }
            )
        if not schema_complete:
            diagnostics.append(
                {
                    "code": "engine_schema_revision_invalid",
                    "engine": engine,
                    "schema_revisions": sorted(revisions),
                    "missing_cases": sorted(
                        result["id"]
                        for result in results
                        if result.get("schema_revision") is None
                    ),
                }
            )
        all_revisions.update(revisions)
        engines.append(
            {
                "engine": engine,
                "status": (
                    "pass"
                    if results
                    and matrix_complete
                    and schema_complete
                    and all(result["status"] == "pass" for result in results)
                    else "fail"
                ),
                "schema_revision": next(iter(revisions), None),
                "cases": [
                    {
                        "id": result["base_id"],
                        "status": result["status"],
                        "evidence_id": result["id"],
                    }
                    for result in results
                ],
            }
        )
    if len(all_revisions) > 1:
        diagnostics.append(
            {
                "code": "scheduler_schema_revision_mismatch",
                "schema_revisions": sorted(all_revisions),
            }
        )
    return {
        "schema_version": SCHEDULER_ACCEPTANCE_REPORT_SCHEMA_VERSION,
        "status": (
            "pass"
            if scheduler_results
            and not diagnostics
            and all(engine["status"] == "pass" for engine in engines)
            else "fail"
        ),
        "git_sha": run_record["git_sha"],
        "runtime_schema_revision": (
            next(iter(all_revisions)) if len(all_revisions) == 1 else None
        ),
        "image": run_record["image"],
        "image_digest": run_record["image_digest"],
        "fixture_corpus_revision": fixture_corpus_revision,
        "manifest_sha256": run_record["manifest_sha256"],
        "missing_schema_revision_cases": missing_schema_revision_cases,
        "engines": engines,
        "diagnostics": diagnostics,
    }


def scheduler_coverage_report(
    *,
    run_record: dict[str, Any],
    case_results: list[dict[str, Any]],
    required_coverage_ids: set[str],
    secret_scan_status: str,
) -> dict[str, Any]:
    observed: dict[str, list[str]] = {}
    for result in case_results:
        for coverage_id in result.get("coverage_ids", []):
            observed.setdefault(coverage_id, []).append(result["id"])
    missing = sorted(required_coverage_ids - observed.keys())
    invalid_counts = {
        coverage_id: evidence_ids
        for coverage_id, evidence_ids in sorted(observed.items())
        if coverage_id in required_coverage_ids
        and len(evidence_ids) != len(SCHEDULER_ENGINES)
    }
    failed = sorted(
        result["id"] for result in case_results if result["status"] != "pass"
    )
    return {
        "schema_version": SCHEDULER_COVERAGE_REPORT_SCHEMA_VERSION,
        "status": (
            "pass"
            if not missing
            and not invalid_counts
            and not failed
            and secret_scan_status == "pass"
            else "fail"
        ),
        "git_sha": run_record["git_sha"],
        "image_digest": run_record["image_digest"],
        "manifest_sha256": run_record["manifest_sha256"],
        "profile": run_record["profile"],
        "engines": list(SCHEDULER_ENGINES),
        "required_coverage_ids": sorted(required_coverage_ids),
        "observed": observed,
        "missing_coverage_ids": missing,
        "duplicate_or_incomplete_coverage_ids": invalid_counts,
        "unexpected_coverage_ids": sorted(observed.keys() - required_coverage_ids),
        "failed_evidence_ids": failed,
        "secret_scan": secret_scan_status,
    }


def scheduler_live_canary_report(
    *,
    run_record: dict[str, Any],
    case_results: list[dict[str, Any]],
    scheduler_acceptance_status: str,
    scheduler_coverage_status: str,
    secret_scan_status: str,
) -> dict[str, Any]:
    scheduler_results = [
        result
        for result in case_results
        if result.get("scheduler_engine") in SCHEDULER_ENGINES
    ]
    return {
        "schema_version": SCHEDULER_LIVE_CANARY_REPORT_SCHEMA_VERSION,
        "status": (
            "pass"
            if scheduler_results
            and all(result["status"] == "pass" for result in scheduler_results)
            and scheduler_acceptance_status == "pass"
            and scheduler_coverage_status == "pass"
            and secret_scan_status == "pass"
            else "fail"
        ),
        "git_sha": run_record["git_sha"],
        "image_digest": run_record["image_digest"],
        "manifest_sha256": run_record["manifest_sha256"],
        "profile": run_record["profile"],
        "provider_mode": run_record["provider_mode"],
        "model_route": run_record["model_route"],
        "tool_assertion_mode": run_record["tool_assertion_mode"],
        "scheduler_acceptance": scheduler_acceptance_status,
        "scheduler_coverage": scheduler_coverage_status,
        "secret_scan": secret_scan_status,
        "provider_rounds": sum(
            int(result.get("provider_rounds") or 0) for result in scheduler_results
        ),
        "provider_attempts": sum(
            int(result.get("provider_attempts") or 0) for result in scheduler_results
        ),
        "provider_retries": sum(
            int(result.get("provider_retries") or 0) for result in scheduler_results
        ),
        "behavioral_variances": [
            {
                "case_id": result["id"],
                **variance,
            }
            for result in scheduler_results
            for variance in result.get("behavioral_variances", [])
        ],
        "cases": [
            {
                "id": result["id"],
                "base_id": result["base_id"],
                "scheduler_engine": result["scheduler_engine"],
                "status": result["status"],
                "error": result["error"],
                "provider_rounds": result.get("provider_rounds", 0),
                "provider_attempts": result.get("provider_attempts", 0),
                "provider_retries": result.get("provider_retries", 0),
                "tool_counts": result.get("tool_counts", {}),
                "behavioral_variances": result.get("behavioral_variances", []),
            }
            for result in scheduler_results
        ],
    }


def write_junit(path: Path, cases: list[dict[str, Any]], duration: float) -> None:
    suite = ElementTree.Element(
        "testsuite",
        {
            "name": "holon-docker-e2e",
            "tests": str(len(cases)),
            "failures": str(sum(case["status"] != "pass" for case in cases)),
            "time": f"{duration:.3f}",
        },
    )
    for case in cases:
        node = ElementTree.SubElement(
            suite,
            "testcase",
            {
                "classname": f"docker-e2e.{case['tier']}",
                "name": case["id"],
                "time": f"{case['duration_seconds']:.3f}",
            },
        )
        if case["status"] != "pass":
            failure = ElementTree.SubElement(
                node, "failure", {"message": case["error"]}
            )
            failure.text = case["error"]
    ElementTree.indent(suite)
    ElementTree.ElementTree(suite).write(path, encoding="unicode", xml_declaration=True)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--image", default="holon:dev")
    parser.add_argument("--image-digest")
    parser.add_argument("--previous-image")
    parser.add_argument("--model")
    parser.add_argument(
        "--suite", choices=["core", "extended", "published"], default="core"
    )
    parser.add_argument("--case", action="append", dest="cases")
    parser.add_argument("--tag", action="append", default=[])
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--profile")
    parser.add_argument("--env-file", type=Path)
    parser.add_argument("--config-file", type=Path)
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--evidence-dir", type=Path)
    parser.add_argument("--keep-on-failure", action="store_true")
    parser.add_argument("--timeout", type=int)
    parser.add_argument("--scheduler-matrix", action="store_true")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--validate-manifest", action="store_true")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    manifest = json.loads(args.manifest.read_text())
    validate_manifest(manifest)
    profile = resolve_profile(manifest, args.profile)
    if args.validate_manifest:
        print(f"valid manifest: {args.manifest}")
        return 0
    if args.list:
        for case in manifest["cases"]:
            tags = ",".join(case.get("tags", []))
            print(f"{case['id']}\t{case['tier']}\t{tags}")
        return 0

    require(shutil.which("docker") is not None, "docker is required")
    selected = select_cases(
        manifest,
        requested=args.cases or profile.get("case_ids") or None,
        suite=args.suite,
        tags=args.tag,
    )
    if any(case.get("requires_previous_image") for case in selected):
        require(
            bool(args.previous_image),
            "selected upgrade case requires --previous-image",
        )
    if args.scheduler_matrix:
        require(
            any("scheduler" in case.get("tags", []) for case in selected),
            "--scheduler-matrix requires at least one scheduler-tagged case",
        )
    requires_model = any(
        case.get("requires_model", True)
        and case.get("provider_mode", profile.get("provider_mode", "live")) == "live"
        for case in selected
    )
    model = args.model or first_env(
        "HOLON_E2E_MODEL", "HOLON_LIVE_MODEL", default=DEFAULT_MODEL
    )
    raw_names = first_env("HOLON_E2E_CREDENTIAL_ENVS", "HOLON_LIVE_CREDENTIAL_ENVS")
    credential_envs = [name.strip() for name in raw_names.split(",") if name.strip()]
    env_file, config_file = provider_file_paths(args.env_file, args.config_file)
    runtime_config = load_runtime_config(config_file)
    if requires_model and not credential_envs and env_file is None:
        inferred = inferred_credential_env(model)
        require(
            inferred is not None,
            "set HOLON_E2E_CREDENTIAL_ENVS or HOLON_E2E_PROVIDER_ENV_FILE "
            f"for model {model}",
        )
        credential_envs = [inferred]
    if requires_model:
        for name in credential_envs:
            require(
                name in os.environ, f"required credential environment {name} is unset"
            )
    else:
        credential_envs = []
        env_file = None

    secret_values = [os.environ[name] for name in credential_envs]
    if env_file is not None:
        require(env_file.is_file(), f"env file does not exist: {env_file}")
        mode = stat.S_IMODE(env_file.stat().st_mode)
        require(mode & 0o077 == 0, "env file must not be accessible by group or others")
        secret_values.extend(parse_env_file(env_file).values())

    image = args.image_digest or args.image
    if args.image_digest:
        require(
            "@sha256:" in args.image_digest,
            "--image-digest must be an immutable ref containing @sha256:",
        )
    if not args.skip_build:
        require(not args.image_digest, "cannot build when --image-digest is supplied")
        run(["docker", "build", "--tag", image, str(ROOT)], capture=False)

    timestamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    evidence_root = (
        args.evidence_dir.resolve()
        if args.evidence_dir
        else ROOT / "target/docker-e2e" / timestamp
    )
    evidence_root.mkdir(parents=True, exist_ok=True)
    started_at = utc_now()
    started_monotonic = time.monotonic()
    git_sha = run(["git", "rev-parse", "HEAD"]).stdout.strip()
    identity = image_identity(image)
    image_digest = args.image_digest or next(
        iter(identity.get("repo_digests") or []), None
    )
    run_record = {
        "schema_version": EVIDENCE_SCHEMA_VERSION,
        "started_at": started_at,
        "git_sha": git_sha,
        "image": identity,
        "image_digest": image_digest,
        "previous_image": args.previous_image,
        "model_route": model,
        "suite": args.suite,
        "cases": [case["id"] for case in selected],
        "credential_env_names": credential_envs,
        "env_file_used": env_file is not None,
        "config_file_used": config_file is not None,
        "manifest_sha256": hashlib.sha256(args.manifest.read_bytes()).hexdigest(),
        "scheduler_matrix": args.scheduler_matrix,
        "profile": args.profile,
        "gate_kind": profile.get("gate_kind", "suite"),
        "provider_mode": profile.get("provider_mode", "live"),
        "tool_assertion_mode": profile.get("tool_assertion_mode", "strict"),
    }
    write_json(evidence_root / "run.json", run_record)

    timeout_override = args.timeout or first_env(
        "HOLON_E2E_TIMEOUT_SECONDS", "HOLON_LIVE_TIMEOUT_SECONDS"
    )
    keep_on_failure = args.keep_on_failure or env_flag(
        "HOLON_E2E_KEEP", "HOLON_LIVE_KEEP"
    )
    case_results: list[dict[str, Any]] = []
    control_tokens: list[str] = []
    expanded_cases = expand_case_matrix(
        selected,
        scheduler_matrix=args.scheduler_matrix,
    )
    if any(
        case.get("provider_mode", profile.get("provider_mode", "live")) == "stub"
        for case, _ in expanded_cases
    ):
        run(
            [
                "docker",
                "build",
                "--tag",
                OPENAI_STUB_IMAGE,
                str(OPENAI_STUB_ROOT),
            ],
            capture=False,
        )
    for case, scheduler_engine in expanded_cases:
        case_id = case["id"]
        evidence_id = (
            f"{case_id}-{scheduler_engine}" if scheduler_engine is not None else case_id
        )
        case_started = time.monotonic()
        engine_suffix = (
            f" using scheduler={scheduler_engine}" if scheduler_engine else ""
        )
        print(f"Running {case_id} with {model}{engine_suffix}")
        runtime_env = dict(case.get("runtime_env", {}))
        harness = CaseHarness(
            case_id=evidence_id,
            image=image,
            model=model,
            requires_model=case.get("requires_model", True),
            credential_envs=credential_envs,
            env_file=env_file,
            runtime_config=runtime_config,
            runtime_env=runtime_env,
            evidence_root=evidence_root,
            timeout_seconds=(
                int(timeout_override)
                if timeout_override
                else int(case["timeout_seconds"])
            ),
            keep=False,
            provider_mode=case.get(
                "provider_mode", profile.get("provider_mode", "live")
            ),
            stub_scenario=case.get("stub_scenario", profile.get("stub_scenario")),
            model_runtime_override=case.get("model_runtime_override"),
            tool_assertion_mode=profile.get("tool_assertion_mode", "strict"),
            previous_image=args.previous_image,
            credential_delivery=case.get("credential_delivery", "env"),
            bootstrap_agent_id=case.get("bootstrap_agent_id", "main"),
        )
        control_tokens.append(harness.token)
        # Pre-initialised so an interrupted case (SIGINT) still reaches the
        # ``finally`` cleanup and ownership audit with a defined status.
        status = "fail"
        error_text = "case did not complete"
        failure_kind: str | None = None
        evidence_collection_error = ""
        daemon_diagnostics: dict[str, Any] | None = None
        try:
            CASE_RUNNERS[case_id](harness, case)
            harness.assert_stub_complete()
            harness.capture_context("final")
            status = "pass"
            print(f"PASS {case_id}")
        except Exception as error:
            status = "fail"
            failing_request = harness.last_request_error
            container_state: dict[str, Any] | None = None
            try:
                container_state = harness.inspect_container_state("failure")
            except Exception:
                pass
            error_text = redact_evidence(
                f"{type(error).__name__}: {error}", secret_values + control_tokens
            )
            if isinstance(error, TimeoutError):
                failure_kind = "case_timeout"
            elif isinstance(error, BootstrapProviderFailure):
                failure_kind = error.failure_kind
            (harness.evidence / "failure.txt").write_text(error_text + "\n")
            try:
                harness.capture_context("failure")
            except Exception:
                pass
            try:
                harness.runtime_db_snapshot("failure-final")
            except Exception as snapshot_error:
                evidence_collection_error = redact_evidence(
                    f"{type(snapshot_error).__name__}: {snapshot_error}",
                    secret_values + control_tokens,
                )
                write_json(
                    harness.evidence / "failure-evidence-collection.json",
                    {
                        "status": "failed",
                        "runtime_db_snapshot_error": evidence_collection_error,
                    },
                )
            try:
                harness.capture_logs()
            except Exception:
                pass
            daemon_diagnostics = collect_daemon_failure_diagnostics(
                harness.evidence,
                container_state=container_state,
                request_error=failing_request,
                secrets_to_redact=secret_values + control_tokens,
            )
            write_json(harness.evidence / "failure-diagnostics.json", daemon_diagnostics)
            if daemon_diagnostics.get("summary"):
                (harness.evidence / "failure.txt").write_text(
                    error_text + "\n" + daemon_diagnostics["summary"] + "\n"
                )
            print(f"FAIL {case_id}: {error_text}", file=sys.stderr)
            if daemon_diagnostics.get("summary"):
                print(
                    f"DIAG {case_id}: {daemon_diagnostics['summary']}",
                    file=sys.stderr,
                )
        except BaseException as error:
            # SIGINT (and other BaseException) paths still run the ``finally``
            # cleanup and ownership audit, then re-raise so the runner exits
            # non-zero without starting further cases.
            status = "fail"
            error_text = redact_evidence(
                f"{type(error).__name__}: {error}", secret_values + control_tokens
            )
            failure_kind = "case_interrupted"
            (harness.evidence / "failure.txt").write_text(error_text + "\n")
            raise
        finally:
            harness.keep = keep_on_failure and status == "fail"
            cleanup_result = redact_evidence(
                harness.cleanup(), secret_values + control_tokens
            )
            if cleanup_result["status"] == "fail":
                status = "fail"
                cleanup_error = "; ".join(cleanup_result["errors"])
                error_text = (
                    f"{error_text}; cleanup failed: {cleanup_error}"
                    if error_text
                    else f"cleanup failed: {cleanup_error}"
                )
        result = {
            "id": evidence_id,
            "base_id": case_id,
            "scheduler_engine": scheduler_engine,
            "tier": case["tier"],
            "tags": case.get("tags", []),
            "status": status,
            "error": error_text,
            "failure_kind": failure_kind,
            "daemon_diagnostics": daemon_diagnostics,
            "evidence_collection_error": evidence_collection_error,
            "duration_seconds": round(time.monotonic() - case_started, 3),
            "cleanup": cleanup_result["status"],
            "cleanup_errors": cleanup_result["errors"],
            "schema_revision": collect_case_schema_revision(
                harness.evidence,
                case.get("result_schema_revision_snapshot"),
            ),
            "coverage_ids": case.get("coverage_ids", []),
            **collect_case_metrics(harness.evidence),
        }
        write_json(harness.evidence / "case.json", result)
        case_results.append(result)

    scan = secret_scan(evidence_root, secret_values + control_tokens)
    duration = time.monotonic() - started_monotonic
    if scan["status"] != "pass":
        case_results.append(
            {
                "id": "secret-scan",
                "tier": "core",
                "tags": ["security"],
                "status": "fail",
                "error": f"evidence contains {len(scan['findings'])} secret finding(s)",
                "duration_seconds": 0.0,
                "cleanup": "not-applicable",
                "tool_counts": {},
                "behavioral_variances": [],
                "provider_rounds": 0,
                "provider_attempts": 0,
                "provider_retries": 0,
                "token_usage": {
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "total_tokens": 0,
                },
            }
        )
    summary = {
        **run_record,
        "finished_at": utc_now(),
        "duration_seconds": round(duration, 3),
        "status": (
            "pass" if all(case["status"] == "pass" for case in case_results) else "fail"
        ),
        "case_results": case_results,
        "secret_scan": scan["status"],
    }
    write_json(evidence_root / "summary.json", summary)
    report_failures: list[str] = []
    if args.scheduler_matrix:
        required_coverage_ids = set(profile.get("required_coverage_ids", []))
        if not required_coverage_ids:
            required_coverage_ids = {
                coverage_id
                for case in selected
                for coverage_id in case.get("coverage_ids", [])
            }
        coverage_report = scheduler_coverage_report(
            run_record=run_record,
            case_results=case_results,
            required_coverage_ids=required_coverage_ids,
            secret_scan_status=scan["status"],
        )
        write_json(evidence_root / "scheduler-coverage-report.json", coverage_report)
        if coverage_report["status"] != "pass":
            report_failures.append("scheduler-coverage-report: fail")
        report = scheduler_acceptance_report(
            run_record=run_record,
            case_results=case_results,
            fixture_corpus_revision=manifest["scheduler_fixture_corpus_revision"],
            required_coverage_ids=required_coverage_ids,
        )
        write_json(evidence_root / "scheduler-acceptance-report.json", report)
        if report["status"] != "pass":
            report_failures.append("scheduler-acceptance-report: fail")
        if profile.get("gate_kind") == "live_canary":
            canary_report = scheduler_live_canary_report(
                run_record=run_record,
                case_results=case_results,
                scheduler_acceptance_status=report["status"],
                scheduler_coverage_status=coverage_report["status"],
                secret_scan_status=scan["status"],
            )
            write_json(
                evidence_root / "scheduler-live-canary-report.json",
                canary_report,
            )
            if canary_report["status"] != "pass":
                report_failures.append("scheduler-live-canary-report: fail")
    write_junit(evidence_root / "junit.xml", case_results, duration)

    print(f"Evidence: {evidence_root}")
    failures = [
        f"{case['id']}: {case['error']}"
        for case in case_results
        if case["status"] != "pass"
    ] + report_failures
    if failures:
        print("\n".join(failures), file=sys.stderr)
        return 1
    return 0
