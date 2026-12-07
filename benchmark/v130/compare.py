#!/usr/bin/env python3
"""Compare raw, timing-only and candidate v130 binaries on synthetic v129 data.

The schema-1 JSON manifest contains versions [{label, bin, expect_sha256,
expect_git_sha}] and tiers [{name, fixture}], with paths relative to the
manifest. Each fixture is a generate.py output directory. Reports are
results.json, report.md and per-round stdout/stderr logs.

Each round copies the verified database into a fresh private home. The
offline interval starts at the shared storage preparation log timestamp
and ends at the first observed HTTP 200 /health with startup.phase=ready.
Only timing and candidate require phase and backup logs; all three require
the whole v130 migration timing. Incomplete rounds never enter medians.

Use only trusted binaries. The runner isolates home/config and probes
loopback, but does not itself enforce filesystem or network sandboxing.
"""

from __future__ import annotations

import argparse
import hashlib
import ipaddress
import json
import math
import os
import platform
import re
import shlex
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

RUNNER_VERSION = "1"
SCHEMA = 1
DEFAULT_LISTEN_HOST = "127.0.0.1"
EXPECTED_BACKFILL_PHASES = (
    "tombstone_backfill",
    "scope_backfill",
    "recovery_outcome_backfill",
)
PHASE_FINISHED_MESSAGE = "v130 backfill phase finished"
BACKUP_TIMINGS_MESSAGE = "runtime schema backup timings"
STARTUP_PHASE_MESSAGE = "startup phase"
STORAGE_START_MESSAGE = "starting pre-server runtime preparation"
MIGRATION_STARTED_MESSAGE = "starting runtime database migration"
MIGRATION_FINISHED_MESSAGE = "finished runtime database migration"
MIGRATION_FAILED_MESSAGE = "runtime database migration failed"
LISTEN_LINE_PREFIX = "Holon listening on "
DEFAULT_RUST_LOG = "info"


class CompareError(Exception):
    """Base error for this runner."""


class ManifestError(CompareError):
    """Manifest is invalid or unsafe."""


class BinaryVerificationError(CompareError):
    """A binary does not match its declared receipt (sha256 / git sha)."""



class RoundDeadline(CompareError):
    """The active round hit its deadline."""


class InsufficientSpaceError(CompareError):
    """Temp-space floor violated; continuing would bias the comparison."""


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def human_bytes(value: float) -> str:
    size = float(value)
    for unit in ("B", "KiB", "MiB", "GiB", "TiB"):
        if size < 1024.0 or unit == "TiB":
            return f"{size:.1f}{unit}"
        size /= 1024.0
    return f"{size:.1f}TiB"


_FIELD_RE_CACHE: Dict[str, "re.Pattern[str]"] = {}


def _field_re(name: str) -> "re.Pattern[str]":
    regex = _FIELD_RE_CACHE.get(name)
    if regex is None:
        regex = re.compile(
            r"(?<![A-Za-z0-9_])" + re.escape(name) + r'=(?:"([^"]*)"|(\S+))'
        )
        _FIELD_RE_CACHE[name] = regex
    return regex


def _field(line: str, name: str) -> Optional[str]:
    match = _field_re(name).search(line)
    if match is None:
        return None
    return match.group(1) if match.group(1) is not None else match.group(2)


def _int_field(line: str, name: str) -> Optional[int]:
    raw = _field(line, name)
    if raw is None:
        return None
    try:
        return int(raw)
    except ValueError:
        return None


def parse_log_text(text: str) -> Dict[str, List[Dict[str, Any]]]:
    """Extract measurement-contract events from daemon stderr text."""
    events: Dict[str, List[Dict[str, Any]]] = {
        "startup_phase": [],
        "storage_start": [],
        "backfill_finished": [],
        "backup_timings": [],
        "migration": [],
    }
    for line in text.splitlines():
        if STORAGE_START_MESSAGE in line and "holon::daemon::lifecycle" in line:
            try:
                stamp = datetime.fromisoformat(line.split()[0].replace("Z", "+00:00"))
                if stamp.tzinfo is not None:
                    events["storage_start"].append(stamp.isoformat())
            except ValueError:
                pass
        elif PHASE_FINISHED_MESSAGE in line:
            events["backfill_finished"].append(
                {"phase": _field(line, "phase"),
                 "elapsed_ms": _int_field(line, "elapsed_ms")}
            )
        elif BACKUP_TIMINGS_MESSAGE in line:
            events["backup_timings"].append(
                {"generation_ms": _int_field(line, "generation_ms"),
                 "validation_ms": _int_field(line, "validation_ms"),
                 "elapsed_ms": _int_field(line, "elapsed_ms")}
            )
        elif STARTUP_PHASE_MESSAGE in line:
            state = _field(line, "state")
            if state == "counters":
                continue
            events["startup_phase"].append(
                {"phase": _field(line, "phase"), "state": state,
                 "outcome": _field(line, "outcome"),
                 "elapsed_ms": _int_field(line, "elapsed_ms")}
            )
        else:
            outcome = None
            if MIGRATION_STARTED_MESSAGE in line:
                outcome = "started"
            elif MIGRATION_FINISHED_MESSAGE in line:
                outcome = "finished"
            elif MIGRATION_FAILED_MESSAGE in line:
                outcome = "failed"
            if outcome is not None:
                events["migration"].append(
                    {"outcome": outcome,
                     "version": _int_field(line, "migration_version"),
                     "name": _field(line, "migration_name"),
                     "duration_ms": _int_field(line, "duration_ms")}
                )
    return events


def summarize_log_events(events: Dict[str, List[Dict[str, Any]]]) -> Dict[str, Any]:
    startup = events.get("startup_phase", [])
    sp_started = any(
        e.get("phase") == "storage_prepare" and e.get("state") == "started"
        for e in startup
    )
    sp_finished = [
        e for e in startup
        if e.get("phase") == "storage_prepare" and e.get("state") == "finished"
    ]
    backfill: Dict[str, Optional[int]] = {}
    for event in events.get("backfill_finished", []):
        if event.get("phase") is not None and event.get("elapsed_ms") is not None:
            backfill[event["phase"]] = event["elapsed_ms"]
    backup = events["backup_timings"][-1] if events.get("backup_timings") else None
    migrations = [
        {"version": e.get("version"), "name": e.get("name"),
         "duration_ms": e.get("duration_ms")}
        for e in events.get("migration", []) if e.get("outcome") == "finished"
    ]
    return {
        "storage_prepare_started_signal": bool(events.get("storage_start")) or sp_started,
        "storage_start_wall_at": next(iter(events.get("storage_start", [])), None),
        "v130_ms": next((m["duration_ms"] for m in migrations if m["version"] == 130), None),
        "storage_prepare_elapsed_ms": (
            sp_finished[-1].get("elapsed_ms") if sp_finished else None
        ),
        "backfill_ms": {
            phase: backfill.get(phase)
            for phase in EXPECTED_BACKFILL_PHASES
            if phase in backfill
        },
        "extra_backfill_phases": sorted(
            {p for p in backfill if p not in EXPECTED_BACKFILL_PHASES}
        ),
        "missing_backfill_phases": [
            phase for phase in EXPECTED_BACKFILL_PHASES if phase not in backfill
        ],
        "backup_timings": backup,
        "migrations_finished": migrations,
    }


_VERSION_GIT_SHA_RE = re.compile(r"\(([0-9a-f]{7,40})(-dirty)?\)")
_VERSION_CMD_CANDIDATES: Tuple[Tuple[str, ...], ...] = (
    ("version",),
    ("--version",),
    ("-V",),
)


def parse_embedded_git_sha(text: str) -> Tuple[Optional[str], bool]:
    """Parse "<pkg> (<git-sha>[-dirty])" produced by build.rs HOLON_VERSION."""
    match = _VERSION_GIT_SHA_RE.search(text)
    if match is None:
        return None, False
    return match.group(1), match.group(2) is not None


def probe_binary(
    label: str,
    bin_path: Path,
    expect_sha256: Optional[str] = None,
    expect_git_sha: Optional[str] = None,
) -> Dict[str, Any]:
    """Record the binary receipt (sha256 + embedded version) and enforce it."""
    if not bin_path.is_file():
        raise BinaryVerificationError(f"[{label}] binary not found: {bin_path}")
    if not os.access(bin_path, os.X_OK):
        raise BinaryVerificationError(f"[{label}] binary not executable: {bin_path}")
    file_sha = sha256_file(bin_path)
    if expect_sha256 is not None and expect_sha256 != file_sha:
        raise BinaryVerificationError(
            f"[{label}] sha256 mismatch: expected {expect_sha256}, found {file_sha}"
        )
    version_cmd: Optional[List[str]] = None
    version_raw = ""
    for candidate in _VERSION_CMD_CANDIDATES:
        try:
            completed = subprocess.run(
                [str(bin_path), *candidate],
                capture_output=True,
                text=True,
                timeout=30,
                env={"PATH": os.environ.get("PATH", "")},
                check=False,
            )
        except (OSError, subprocess.TimeoutExpired):
            continue
        if completed.returncode == 0 and (completed.stdout or completed.stderr):
            version_cmd = list(candidate)
            version_raw = (completed.stdout or completed.stderr).strip()
            break
    git_sha, git_dirty = parse_embedded_git_sha(version_raw)
    problems = []
    if expect_git_sha is not None and git_dirty:
        problems.append("embedded build is dirty; expected a clean source revision")
    if expect_git_sha is not None and expect_git_sha != git_sha:
        problems.append(
            f"embedded git sha mismatch: expected {expect_git_sha}, found {git_sha}"
        )
    if problems:
        raise BinaryVerificationError(f"[{label}] " + "; ".join(problems))
    return {
        "label": label,
        "path": str(bin_path),
        "sha256": file_sha,
        "version_cmd": version_cmd,
        "product_version_raw": version_raw,
        "git_sha": git_sha,
        "git_dirty": git_dirty,
        "expect_sha256": expect_sha256,
        "expect_git_sha": expect_git_sha,
    }


def _read_first_line(path: str) -> Optional[str]:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            return handle.readline().strip()
    except OSError:
        return None


def snapshot_environment() -> Dict[str, Any]:
    snapshot = {
        "captured_at": utc_now_iso(),
        "platform": platform.platform(),
        "uname": " ".join(platform.uname()),
        "cpu_count": os.cpu_count(),
        "python": sys.version.split()[0],
        "runner_version": RUNNER_VERSION,
    }
    meminfo = _read_first_line("/proc/meminfo")
    if meminfo:
        snapshot["meminfo_head"] = meminfo
    loadavg = _read_first_line("/proc/loadavg")
    if loadavg:
        snapshot["loadavg_head"] = loadavg
    return snapshot


def assert_synthetic_home(home: Path) -> None:
    """Refuse fixtures that resolve to (or under) the real Holon home."""
    home = home.resolve()
    guarded: List[Tuple[str, Path]] = []
    user_home = os.environ.get("HOME") or str(Path.home())
    guarded.append(("$HOME", Path(user_home)))
    guarded.append(("~/.holon", Path(user_home) / ".holon"))
    holon_home = os.environ.get("HOLON_HOME")
    if holon_home:
        guarded.append(("$HOLON_HOME", Path(holon_home)))
    for label, guard in guarded:
        try:
            guard = guard.resolve()
        except OSError:
            continue
        if home == guard:
            raise ManifestError(
                f"fixture home {home} resolves to the real {label} {guard}; "
                "refusing to run against a real home"
            )
        if label != "$HOME" and (guard in home.parents or home in guard.parents):
            raise ManifestError(
                f"fixture home {home} sits under the real Holon home {guard}; "
                "refusing to run against a real home"
            )


@dataclass(frozen=True)
class VersionSpec:
    label: str
    bin: Path
    expect_sha256: Optional[str] = None
    expect_git_sha: Optional[str] = None


@dataclass(frozen=True)
class Tier:
    name: str
    fixture: Path
    home_subdir: Optional[str] = None

    @property
    def home(self) -> Path:
        if self.home_subdir:
            return self.fixture / self.home_subdir
        return self.fixture


@dataclass
class ManifestData:
    path: Path
    versions: List[VersionSpec]
    tiers: List[Tier]
    rounds: int
    per_round_timeout_s: float
    stop_timeout_s: float
    probe_interval_s: float
    http_timeout_s: float
    rust_log: str
    min_free_mb: Optional[int]
    copy_headroom_factor: float


def load_manifest(path: Path, allow_fewer_rounds: bool = False) -> ManifestData:
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except OSError as error:
        raise ManifestError(f"cannot read manifest {path}: {error}") from error
    except json.JSONDecodeError as error:
        raise ManifestError(f"manifest {path} is not valid JSON: {error}") from error
    if not isinstance(raw, dict) or raw.get("schema") != SCHEMA:
        raise ManifestError(f"manifest {path}: expected schema {SCHEMA}")
    base = path.resolve().parent

    versions_raw = raw.get("versions")
    if not isinstance(versions_raw, list) or not versions_raw:
        raise ManifestError("manifest: 'versions' must be a non-empty list")
    versions: List[VersionSpec] = []
    labels = set()
    for item in versions_raw:
        if not isinstance(item, dict) or not item.get("label") or not item.get("bin"):
            raise ManifestError(f"manifest: version needs label and bin: {item!r}")
        label = str(item["label"])
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", label):
            raise ManifestError(f"manifest: unsafe version label {label!r}")
        if label in labels:
            raise ManifestError(f"manifest: duplicate version label {label!r}")
        labels.add(label)
        bin_path = Path(str(item["bin"]))
        if not bin_path.is_absolute():
            bin_path = base / bin_path
        versions.append(
            VersionSpec(
                label=label,
                bin=bin_path.resolve(),
                expect_sha256=item.get("expect_sha256"),
                expect_git_sha=item.get("expect_git_sha"),
            )
        )

    tiers_raw = raw.get("tiers")
    if not isinstance(tiers_raw, list) or not tiers_raw:
        raise ManifestError("manifest: 'tiers' must be a non-empty list")
    tiers: List[Tier] = []
    names = set()
    for item in tiers_raw:
        if not isinstance(item, dict) or not item.get("name") or not item.get("fixture"):
            raise ManifestError(f"manifest: tier needs name and fixture: {item!r}")
        name = str(item["name"])
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", name):
            raise ManifestError(f"manifest: unsafe tier name {name!r}")
        if name in names:
            raise ManifestError(f"manifest: duplicate tier name {name!r}")
        names.add(name)
        fixture = Path(str(item["fixture"]))
        if not fixture.is_absolute():
            fixture = base / fixture
        fixture = fixture.resolve()
        if not fixture.is_dir():
            raise ManifestError(
                f"manifest: tier {name!r} fixture is not a directory: {fixture}"
            )
        tier = Tier(name=name, fixture=fixture, home_subdir=item.get("home_subdir"))
        if tier.home != tier.home.resolve() or fixture not in (tier.home, *tier.home.parents):
            raise ManifestError(f"manifest: tier {name!r} home escapes fixture or uses a symlink")
        if not tier.home.is_dir():
            raise ManifestError(f"manifest: tier {name!r} home dir missing: {tier.home}")
        assert_synthetic_home(tier.home)
        tiers.append(tier)

    rounds = int(raw.get("rounds", 3))
    if rounds < 1 or (rounds < 3 and not allow_fewer_rounds):
        raise ManifestError(
            f"manifest: rounds must be >= 3 (found {rounds}); "
            "the comparison needs interleaved repeats"
        )

    def _positive(key: str, default: float) -> float:
        value = raw.get(key, default)
        if value is None:
            value = default
        value = float(value)
        if not math.isfinite(value) or value <= 0:
            raise ManifestError(f"manifest: {key} must be positive, found {value}")
        return value

    min_free_mb = raw.get("min_free_mb")
    if min_free_mb is not None:
        min_free_mb = int(min_free_mb)
    factor = float(raw.get("copy_headroom_factor", 6.0))
    if not math.isfinite(factor) or factor < 1.0:
        raise ManifestError("manifest: copy_headroom_factor must be >= 1.0")
    return ManifestData(
        path=path.resolve(),
        versions=versions,
        tiers=tiers,
        rounds=rounds,
        per_round_timeout_s=_positive("per_round_timeout_s", 1800.0),
        stop_timeout_s=_positive("stop_timeout_s", 30.0),
        probe_interval_s=_positive("probe_interval_s", 0.25),
        http_timeout_s=_positive("http_timeout_s", 5.0),
        rust_log=str(raw.get("rust_log", DEFAULT_RUST_LOG)),
        min_free_mb=min_free_mb,
        copy_headroom_factor=factor,
    )


def verify_fixture(tier: Tier) -> Dict[str, Any]:
    # Copy only the receipt-bound synthetic DB, not neighboring state or config.
    receipt = tier.fixture / "manifest.json"
    database = tier.home / "state/runtime.sqlite"
    try:
        if any(part.is_symlink() for part in (receipt, database.parent, database)):
            raise ValueError("symlinks are forbidden in fixture receipt and DB paths")
        if not receipt.is_file() or not database.is_file():
            raise ValueError("fixture needs manifest.json and state/runtime.sqlite")
        data = json.loads(receipt.read_text(encoding="utf-8"))
        if not isinstance(data, dict) or not (
            data.get("manifest_version") == 1
            and data.get("synthetic") is True
            and data.get("schema_version") == 129
            and data.get("database") == "state/runtime.sqlite"
            and data.get("database_bytes") == database.stat().st_size
            and data.get("database_sha256") == sha256_file(database)
        ):
            raise ValueError("invalid synthetic v129 receipt or database digest mismatch")
        if any(database.with_name(database.name + suffix).exists()
               for suffix in ("-wal", "-shm", "-journal")):
            raise ValueError("fixture database must have no SQLite sidecars")
        return data
    except (OSError, ValueError) as error:
        raise ManifestError(f"tier {tier.name}: {error}") from error


@dataclass(frozen=True)
class RunSpec:
    round_index: int
    version: VersionSpec
    tier: Tier
    round_id: str


def build_plan(
    versions: List[VersionSpec], tiers: List[Tier], rounds: int
) -> List[RunSpec]:
    """Round-major, tier-major, version-minor interleave."""
    plan: List[RunSpec] = []
    for round_index in range(1, rounds + 1):
        for tier in tiers:
            for version in versions:
                raw_id = f"r{round_index:02d}.{tier.name}.{version.label}"
                safe_id = re.sub(r"[^A-Za-z0-9._-]+", "_", raw_id)
                plan.append(RunSpec(round_index, version, tier, safe_id))
    return plan


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind((DEFAULT_LISTEN_HOST, 0))
        return int(sock.getsockname()[1])


def is_loopback_host(host: str) -> bool:
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def parse_listen_addr(line: str) -> str:
    """Parse a 'Holon listening on <addr>' stdout line, loopback only."""
    text = line.strip()
    if LISTEN_LINE_PREFIX not in text:
        raise CompareError(f"no {LISTEN_LINE_PREFIX!r} in stdout line: {text!r}")
    addr = text.split(LISTEN_LINE_PREFIX, 1)[1].strip()
    host, sep, port = addr.rpartition(":")
    if not sep or not host or not port.isdigit():
        raise CompareError(f"unparsable listen address: {addr!r}")
    if not is_loopback_host(host.strip("[]")):
        raise CompareError(f"refusing non-loopback listen address: {addr!r}")
    return addr


def check_free_space(
    tmp_root: Path,
    required_bytes: int,
    min_free_bytes: int,
    usage_fn: Callable[[Path], Any] = shutil.disk_usage,
) -> Tuple[int, int]:
    """Return (free, required); raise when below the enforced floor."""
    _total, _used, free = usage_fn(tmp_root)
    floor = max(required_bytes, min_free_bytes)
    if free < floor:
        raise InsufficientSpaceError(
            f"insufficient temp space at {tmp_root}: free {human_bytes(free)} < "
            f"required {human_bytes(floor)} (round requirement "
            f"{human_bytes(required_bytes)}, configured minimum "
            f"{human_bytes(min_free_bytes)}); refusing to run a biased round"
        )
    return int(free), floor


def required_bytes_for(fixture_bytes: int, headroom_factor: float) -> int:
    return max(512 * 1024 * 1024, math.ceil(fixture_bytes * headroom_factor))


def copy_fixture(src: Path, dest: Path, expected_digest: str, check: Callable[[], None]) -> Dict[str, Any]:
    started = time.monotonic()
    dst = dest / "state/runtime.sqlite"
    dst.parent.mkdir()
    digest = hashlib.sha256()
    with (src / "state/runtime.sqlite").open("rb") as reader, dst.open("xb") as writer:
        while True:
            check()
            block = reader.read(1024 * 1024)
            if not block:
                break
            writer.write(block)
            digest.update(block)
    if digest.hexdigest() != expected_digest:
        raise CompareError("fixture changed since receipt verification")
    check()
    return {"files": 1, "bytes": dst.stat().st_size, "sha256": digest.hexdigest(),
            "copy_ms": int((time.monotonic() - started) * 1000)}


def stop_process_group(proc: subprocess.Popen, stop_timeout_s: float) -> Dict[str, Any]:
    started = time.monotonic()
    method = "already-exited"
    exit_code = proc.poll()
    if exit_code is None:
        method = "sigterm"
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
        except (ProcessLookupError, PermissionError):
            try:
                proc.terminate()
            except ProcessLookupError:
                pass
        try:
            exit_code = proc.wait(timeout=stop_timeout_s)
        except subprocess.TimeoutExpired:
            method = "sigkill"
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            try:
                exit_code = proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                exit_code = None
    return {
        "stop_method": method,
        "stop_ms": int((time.monotonic() - started) * 1000),
        "exit_code": exit_code,
    }


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())


def poll_health(addr: str, http_timeout_s: float) -> Dict[str, Any]:
    """One GET /health; never raises, never uses proxies."""
    result: Dict[str, Any] = {
        "status_code": None,
        "phase": None,
        "healthy": None,
        "error": None,
    }
    try:
        with _OPENER.open(f"http://{addr}/health", timeout=http_timeout_s) as response:
            body = json.loads(response.read(65537).decode("utf-8", "replace"))
            result["status_code"] = int(response.status)
            result["phase"] = (body.get("startup") or {}).get("phase")
            result["healthy"] = body.get("healthy")
    except urllib.error.HTTPError as error:
        result["status_code"] = int(error.code)
        result["error"] = f"HTTPError: {error.code}"
    except (OSError, ValueError, AttributeError) as error:
        result["error"] = f"{type(error).__name__}: {error}"
    return result


def wait_until_ready(
    addr: str,
    deadline_monotonic: float,
    probe_interval_s: float,
    http_timeout_s: float,
    process_alive: Callable[[], bool],
) -> Dict[str, Any]:
    """Poll GET /health until HTTP 200 with startup.phase == 'ready'."""
    polls = 0
    first_response_monotonic: Optional[float] = None
    transitions: List[str] = []
    last_phase: Optional[str] = None
    last_error: Optional[str] = None
    ready_at: Optional[float] = None
    while True:
        if time.monotonic() >= deadline_monotonic:
            break
        if not process_alive():
            break
        result = poll_health(addr, min(http_timeout_s, 0.25, deadline_monotonic - time.monotonic()))
        if time.monotonic() >= deadline_monotonic or not process_alive():
            break
        polls += 1
        if first_response_monotonic is None and result["status_code"] is not None:
            first_response_monotonic = time.monotonic()
        if result["phase"] != last_phase:
            if result["phase"] is not None:
                transitions.append(str(result["phase"]))
            last_phase = result["phase"]
        last_error = result["error"]
        if result["status_code"] == 200 and result["phase"] == "ready":
            ready_at = time.monotonic()
            break
        time.sleep(max(0, min(probe_interval_s, 0.25, deadline_monotonic - time.monotonic())))
    return {
        "ready": ready_at is not None,
        "ready_monotonic": ready_at,
        "polls": polls,
        "first_response_monotonic": first_response_monotonic,
        "phase_transitions": transitions,
        "last_phase": last_phase,
        "last_error": last_error,
    }


def wait_for_listen_addr(
    stdout_lines: List[str],
    deadline_monotonic: float,
    process_alive: Callable[[], bool],
) -> Optional[str]:
    """Wait for the daemon's 'Holon listening on <addr>' stdout line."""
    while time.monotonic() < deadline_monotonic:
        for line in list(stdout_lines):
            if LISTEN_LINE_PREFIX in line:
                return parse_listen_addr(line)
        if not process_alive():
            return None
        time.sleep(0.05)
    return None


def _drain_stream(stream: Any, sink: List[str]) -> None:
    try:
        for raw in stream:
            sink.append(raw if isinstance(raw, str) else raw.decode("utf-8", "replace"))
    except (ValueError, OSError):
        pass


def _read_loadavg() -> Optional[str]:
    return _read_first_line("/proc/loadavg")


def _is_under(child: Path, parent: Path) -> bool:
    try:
        child.resolve().relative_to(parent.resolve())
        return True
    except (ValueError, OSError):
        return False


@dataclass
class RoundContext:
    tmp_root: Path
    out_dir: Path
    per_round_timeout_s: float
    stop_timeout_s: float
    probe_interval_s: float
    http_timeout_s: float
    rust_log: str
    keep_on_failure: bool
    listen_host: str
    copy_headroom_factor: float
    min_free_bytes: int
    fixture_receipts: Dict[str, Dict[str, Any]] = field(default_factory=dict)
    total_deadline: float = math.inf
    live_procs: set = field(default_factory=set)


def execute_round(spec: RunSpec, ctx: RoundContext) -> Dict[str, Any]:
    version = spec.version
    tier = spec.tier
    record: Dict[str, Any] = {
        "round_id": spec.round_id,
        "round": spec.round_index,
        "version": version.label,
        "tier": tier.name,
        "bin_path": str(version.bin),
        "fixture": str(tier.home),
        "status": "error",
        "error": None,
        "total_ready_ms": None,
        "total_ready_ms_lower_bound": None,
        "is_lower_bound": False,
    }
    round_deadline = min(time.monotonic() + ctx.per_round_timeout_s, ctx.total_deadline)

    receipt = ctx.fixture_receipts[tier.name]
    fixture_bytes = receipt["database_bytes"]
    record["fixture_bytes"] = fixture_bytes
    required = required_bytes_for(fixture_bytes, ctx.copy_headroom_factor)
    free_before, floor = check_free_space(ctx.tmp_root, required + ctx.min_free_bytes, 0)
    # Charge all growth on the temp filesystem, including concurrent writers.
    # Use an idle filesystem; this is a sampled guard, not a filesystem quota.
    round_floor = max(ctx.min_free_bytes, free_before - required)
    min_observed_free = free_before

    def check_budget() -> None:
        nonlocal min_observed_free
        if time.monotonic() >= round_deadline:
            raise RoundDeadline("active round deadline exceeded")
        free, _ = check_free_space(ctx.tmp_root, round_floor, ctx.min_free_bytes)
        min_observed_free = min(min_observed_free, free)

    run_dir = Path(tempfile.mkdtemp(prefix=f"{spec.round_id}.", dir=str(ctx.tmp_root)))
    proc: Optional[subprocess.Popen] = None
    threads: List[threading.Thread] = []
    stdout_lines: List[str] = []
    stderr_lines: List[str] = []
    try:
        home_dir = run_dir / "home"
        child_home = run_dir / "child-home"
        child_tmp = run_dir / "tmp"
        for path in (home_dir, child_home, child_tmp):
            path.mkdir(parents=True)
        record["copy"] = copy_fixture(tier.home, home_dir, receipt["database_sha256"], check_budget)
        token = run_dir / "control.token"
        token.touch(mode=0o600)
        token.write_text("synthetic-v130-benchmark-not-a-credential\n", encoding="utf-8")
        ui = run_dir / "ui"
        ui.mkdir()
        (ui / "index.html").write_text("<!doctype html><title>Synthetic benchmark</title>", encoding="utf-8")
        port = pick_free_port()
        argv = [str(version.bin), "serve", "--listen", f"{ctx.listen_host}:{port}",
                "--token-file", token.name, "--web-dist", ui.name, "--desktop-integration=false"]
        env = {
            "PATH": os.environ.get("PATH", ""),
            "HOME": str(child_home),
            "HOLON_HOME": str(home_dir),
            "HOLON_MODEL": "openai/gpt-5.4",
            "OPENAI_BASE_URL": "http://127.0.0.1:1",
            "OPENAI_API_KEY": "v130-synthetic-placeholder-not-a-credential",
            "XDG_CONFIG_HOME": str(child_home / "config"),
            "XDG_DATA_HOME": str(child_home / "data"),
            "XDG_CACHE_HOME": str(child_home / "cache"),
            "TMPDIR": str(child_tmp),
            "RUST_LOG": ctx.rust_log,
            "LC_ALL": "C.UTF-8",
            "TZ": "UTC",
            "NO_COLOR": "1",
        }
        record["argv"] = argv
        record["env_keys"] = sorted(env.keys())
        record["provider"] = {
            "model": env["HOLON_MODEL"],
            "base_url": env["OPENAI_BASE_URL"],
            "api_key_source": "fixed synthetic placeholder (no inherited credentials)",
        }
        record["listen_addr_reserved"] = f"{ctx.listen_host}:{port}"
        record["loadavg_before"] = _read_loadavg()
        check_budget()
        spawn_monotonic = time.monotonic()
        record["spawn_wall_at"] = utc_now_iso()
        proc = subprocess.Popen(
            argv,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            start_new_session=True,
            cwd=str(run_dir),
        )
        ctx.live_procs.add(proc)
        threads = [
            threading.Thread(target=_drain_stream, args=(proc.stdout, stdout_lines), daemon=True),
            threading.Thread(target=_drain_stream, args=(proc.stderr, stderr_lines), daemon=True),
        ]
        for thread in threads:
            thread.start()
        def alive_with_budget() -> bool:
            check_budget()
            return proc.poll() is None

        reserved_addr = f"{ctx.listen_host}:{port}"
        parsed_addr = wait_for_listen_addr(stdout_lines, round_deadline, alive_with_budget)
        if parsed_addr is None:
            check_budget()
            raise CompareError(f"daemon exited before binding {reserved_addr}: {proc.poll()}")
        if parsed_addr != reserved_addr:
            raise CompareError(f"daemon bound {parsed_addr}, expected {reserved_addr}")
        record["listen_addr"] = parsed_addr
        probe = wait_until_ready(
            parsed_addr, round_deadline, ctx.probe_interval_s, ctx.http_timeout_s, alive_with_budget,
        )
        probe_view = {
            "ready": probe["ready"],
            "polls": probe["polls"],
            "phase_transitions": probe["phase_transitions"],
            "last_phase": probe["last_phase"],
            "last_error": probe["last_error"],
        }
        if probe["first_response_monotonic"] is not None:
            probe_view["first_response_ms"] = int(
                (probe["first_response_monotonic"] - spawn_monotonic) * 1000
            )
        record["probe"] = probe_view
        if probe["ready"]:
            check_budget()
            record["status"] = "ok"
            record["spawn_to_ready_ms"] = int(
                (probe["ready_monotonic"] - spawn_monotonic) * 1000
            )
            record["ready_wall_at"] = utc_now_iso()
        elif proc.poll() is not None:
            record["status"] = "failed_before_ready"
            record["error"] = (
                f"daemon exited with code {proc.returncode} before /health reported ready"
            )
        else:
            record["status"] = "timeout"
            record["cutoff_wall_at"] = utc_now_iso()
        record["stop"] = stop_process_group(proc, ctx.stop_timeout_s)
        record["exit_code"] = record["stop"]["exit_code"]
        record["loadavg_after"] = _read_loadavg()
    except (RoundDeadline, InsufficientSpaceError, KeyboardInterrupt) as error:
        record["status"] = ("timeout" if isinstance(error, RoundDeadline) else
                            "space_exhausted" if isinstance(error, InsufficientSpaceError) else "interrupted")
        record["error"] = str(error) or "interrupted by operator"
        if proc is not None:
            record["cutoff_wall_at"] = utc_now_iso()
    except Exception as error:  # noqa: BLE001
        record["status"] = "error"
        record["error"] = f"{type(error).__name__}: {error}"
    finally:
        if proc is not None:
            if proc.poll() is None:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError, OSError):
                    pass
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    pass
            ctx.live_procs.discard(proc)
        for thread in threads:
            thread.join(timeout=5)
        if proc is not None and not any(thread.is_alive() for thread in threads):
            for stream in (proc.stdout, proc.stderr):
                if stream is not None:
                    stream.close()
        stdout_text = "".join(stdout_lines)
        stderr_text = "".join(stderr_lines)
        try:
            events = parse_log_text(stderr_text)
            record["log_summary"] = summary = summarize_log_events(events)
            storage_start = summary["storage_start_wall_at"]
            end = record.get("ready_wall_at") or record.get("cutoff_wall_at")
            if storage_start and end:
                elapsed = (datetime.fromisoformat(end.replace("Z", "+00:00"))
                           - datetime.fromisoformat(storage_start)).total_seconds() * 1000
                if elapsed >= 0:
                    if record["status"] == "ok":
                        record["total_ready_ms"] = round(elapsed, 3)
                    elif record.get("cutoff_wall_at"):
                        record["total_ready_ms_lower_bound"] = round(elapsed, 3)
                        record["is_lower_bound"] = True
            if record["status"] == "ok":
                missing = []
                if record["total_ready_ms"] is None or summary["v130_ms"] is None:
                    missing.append("shared storage_prepare start or v130 migration finish")
                if version.label in {"timing", "candidate"}:
                    missing.extend(summary["missing_backfill_phases"])
                    if any((summary["backup_timings"] or {}).get(key) is None
                           for key in ("elapsed_ms", "generation_ms", "validation_ms")):
                        missing.append("backup timings")
                if missing:
                    record["status"] = "incomplete_measurement"
                    record["error"] = "missing measurements: " + ", ".join(missing)
            record["log_line_counts"] = {
                "stdout": len(stdout_lines),
                "stderr": len(stderr_lines),
            }
            round_dir = ctx.out_dir / "rounds" / spec.round_id
            round_dir.mkdir(parents=True, exist_ok=True)
            (round_dir / "stdout.log").write_text(stdout_text, encoding="utf-8")
            (round_dir / "stderr.log").write_text(stderr_text, encoding="utf-8")
            _total, _used, free_after = shutil.disk_usage(ctx.tmp_root)
            record["temp_space"] = {
                "free_before": int(free_before),
                "preflight_required_bytes": floor,
                "round_budget_bytes": required,
                "active_floor_bytes": round_floor,
                "min_observed_free_bytes": min_observed_free,
                "free_after": int(free_after),
            }
        except Exception as error:  # noqa: BLE001
            record["status"] = "evidence_error"
            record["error"] = f"evidence capture failed: {error}"
        if ctx.keep_on_failure and record.get("status") != "ok":
            record["run_dir_retained"] = str(run_dir)
        elif _is_under(run_dir, ctx.tmp_root):
            shutil.rmtree(run_dir, ignore_errors=True)
            record["run_dir_retained"] = False
    return record


def _stats(values: List[float]) -> Optional[Dict[str, Any]]:
    if not values:
        return None
    ordered = sorted(values)
    summary: Dict[str, Any] = {
        "count": len(ordered),
        "raw_ms": ordered,
        "median_ms": statistics.median(ordered),
        "min_ms": ordered[0],
        "max_ms": ordered[-1],
        "mean_ms": statistics.mean(ordered),
    }
    if len(ordered) > 1:
        summary["pstdev_ms"] = statistics.pstdev(ordered)
    return summary


def summarize_rounds(
    records: List[Dict[str, Any]],
    versions: List[VersionSpec],
    tiers: List[Tier],
) -> Dict[str, Dict[str, Any]]:
    summary: Dict[str, Dict[str, Any]] = {}
    for tier in tiers:
        for version in versions:
            key = f"{version.label}|{tier.name}"
            group = [
                r for r in records
                if r.get("version") == version.label and r.get("tier") == tier.name
            ]
            ok = [r for r in group if r.get("status") == "ok"]
            total = _stats(
                [r["total_ready_ms"] for r in ok if r.get("total_ready_ms") is not None]
            )
            sp = _stats(
                [
                    r["log_summary"]["storage_prepare_elapsed_ms"]
                    for r in ok
                    if (r.get("log_summary") or {}).get("storage_prepare_elapsed_ms")
                    is not None
                ]
            )
            backfill: Dict[str, Any] = {}
            for phase in EXPECTED_BACKFILL_PHASES:
                backfill[phase] = _stats(
                    [
                        r["log_summary"]["backfill_ms"][phase]
                        for r in ok
                        if phase in (r.get("log_summary") or {}).get("backfill_ms", {})
                    ]
                )
            backup = _stats(
                [
                    r["log_summary"]["backup_timings"]["elapsed_ms"]
                    for r in ok
                    if ((r.get("log_summary") or {}).get("backup_timings") or {}).get("elapsed_ms") is not None
                ]
            )
            incomplete = [
                {
                    "round_id": r.get("round_id"),
                    "status": r.get("status"),
                    "error": r.get("error"),
                    "total_ready_ms_lower_bound": r.get("total_ready_ms_lower_bound"),
                }
                for r in group
                if r.get("status") != "ok"
            ]
            warnings: List[str] = []
            missing_signal = [
                r.get("round_id")
                for r in ok
                if not (r.get("log_summary") or {}).get("storage_prepare_started_signal")
            ]
            if missing_signal:
                warnings.append(
                    f"storage_prepare start signal missing in rounds: {missing_signal}"
                )
            if ok:
                no_segments = [
                    r.get("round_id")
                    for r in ok
                    if (r.get("log_summary") or {}).get("missing_backfill_phases")
                    and not (r.get("log_summary") or {}).get("backfill_ms")
                ]
                partial = {
                    r.get("round_id"): (r.get("log_summary") or {}).get(
                        "missing_backfill_phases"
                    )
                    for r in ok
                    if (r.get("log_summary") or {}).get("backfill_ms")
                    and (r.get("log_summary") or {}).get("missing_backfill_phases")
                }
                if no_segments:
                    warnings.append(
                        "no backfill phase segments found in rounds "
                        f"{no_segments} (expected for a baseline without segmentation)"
                    )
                if partial:
                    warnings.append(f"partially missing backfill phases: {partial}")
            summary[key] = {
                "rounds_total": len(group),
                "rounds_completed": len(ok),
                "incomplete": incomplete,
                "total_ready_ms": total,
                "v130_ms": _stats([r["log_summary"]["v130_ms"] for r in ok]),
                "backup_generation_ms": _stats([r["log_summary"]["backup_timings"]["generation_ms"] for r in ok
                    if (r["log_summary"].get("backup_timings") or {}).get("generation_ms") is not None]),
                "backup_validation_ms": _stats([r["log_summary"]["backup_timings"]["validation_ms"] for r in ok
                    if (r["log_summary"].get("backup_timings") or {}).get("validation_ms") is not None]),
                "storage_prepare_ms": sp,
                "backfill_ms": backfill,
                "backup_elapsed_ms": backup,
                "warnings": warnings,
            }
    return summary


def write_results(out_dir: Path, payload: Dict[str, Any]) -> Path:
    path = out_dir / "results.json"
    path.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    return path


def _fmt_ms(stats: Optional[Dict[str, Any]]) -> str:
    if stats is None:
        return "n/a"
    return f"{stats['median_ms']:.0f}"


def write_report_md(out_dir: Path, payload: Dict[str, Any]) -> Path:
    run = payload["run"]
    lines: List[str] = [
        f"# Holon v130 comparison run {run['id']}",
        "",
        f"- started: {run['started_at']}  finished: {run.get('finished_at')}",
        f"- manifest: {run['manifest']['path']} (sha256 {run['manifest']['sha256']})",
        f"- repository HEAD at run time: {run.get('git_head') or 'unknown'}",
        "",
        "## Binaries",
        "",
        "| label | sha256 | version (embedded) | git sha |",
        "| --- | --- | --- | --- |",
    ]
    for record in payload["binaries"].values():
        dirty = "-dirty" if record.get("git_dirty") else ""
        lines.append(
            f"| {record['label']} | `{record['sha256']}` "
            f"| {record['product_version_raw'] or 'n/a'} "
            f"| {record.get('git_sha') or 'n/a'}{dirty} |"
        )
    lines += [
        "",
        "## Results (milliseconds; medians over completed rounds only)",
        "",
        "| version | tier | rounds | offline-to-ready | v130 whole | storage_prepare | "
        + " | ".join(EXPECTED_BACKFILL_PHASES)
        + " | backup generation | backup validation | backup total |",
        "| --- | --- | --- | --- | --- | --- "
        + " | --- " * len(EXPECTED_BACKFILL_PHASES)
        + "| --- | --- | --- |",
    ]
    for key, group in payload["summary"].items():
        version, tier = key.split("|", 1)
        incomplete_note = (
            f" (+{len(group['incomplete'])} incomplete)" if group["incomplete"] else ""
        )
        backfill_cells = " | ".join(
            _fmt_ms(group["backfill_ms"].get(phase)) for phase in EXPECTED_BACKFILL_PHASES
        )
        lines.append(
            f"| {version} | {tier} | {group['rounds_completed']}/{group['rounds_total']}"
            f"{incomplete_note} | {_fmt_ms(group['total_ready_ms'])} "
            f"| {_fmt_ms(group['v130_ms'])} "
            f"| {_fmt_ms(group['storage_prepare_ms'])} | {backfill_cells} "
            f"| {_fmt_ms(group['backup_generation_ms'])} "
            f"| {_fmt_ms(group['backup_validation_ms'])} "
            f"| {_fmt_ms(group['backup_elapsed_ms'])} |"
        )
    lines.append("")
    any_incomplete = [
        entry for g in payload["summary"].values() for entry in g["incomplete"]
    ]
    if any_incomplete:
        lines += [
            "### Incomplete rounds (recorded, excluded from medians)",
            "",
        ]
        for entry in any_incomplete:
            bound = entry.get("total_ready_ms_lower_bound")
            bound_note = f"; elapsed >= {bound} ms is a lower bound" if bound else ""
            error = f"; {entry['error']}" if entry.get("error") else ""
            lines.append(f"- {entry['round_id']}: {entry['status']}{bound_note}{error}")
        lines.append("")
    warnings = {k: g["warnings"] for k, g in payload["summary"].items() if g["warnings"]}
    if warnings:
        lines += ["### Warnings", ""]
        for key, group_warnings in warnings.items():
            for warning in group_warnings:
                lines.append(f"- {key}: {warning}")
        lines.append("")
    env = payload["environment"]
    lines += [
        "## Environment",
        "",
        f"- platform: {env['platform']}",
        f"- cpus: {env['cpu_count']}",
        f"- {env.get('meminfo_head') or 'memory: n/a'}",
        f"- runner: compare.py v{RUNNER_VERSION} on python {env['python']}",
        "",
        "## Reproduce",
        "",
        "```",
        shlex.join(["python3", *run["argv"]]),
        "```",
        "",
    ]
    path = out_dir / "report.md"
    path.write_text("\n".join(lines), encoding="utf-8")
    return path


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="compare.py",
        description=(
            "Holon #4954 v130 bounded-parallel backfill comparison runner; "
            "see the module docstring for the manifest and output contracts"
        ),
    )
    parser.add_argument("--manifest", required=True, type=Path,
                        help="manifest JSON path (schema 1)")
    parser.add_argument("--out", type=Path, default=None,
                        help="output dir (default benchmark/v130/results/<run-id>)")
    parser.add_argument("--tmp-root", type=Path, default=None,
                        help="temp root for per-round fixture copies")
    parser.add_argument("--rounds", type=int, default=None,
                        help="override manifest rounds (still >= 3 by default)")
    parser.add_argument("--per-round-timeout-s", type=float, default=None,
                        help="override manifest per-round copy/start/probe deadline")
    parser.add_argument("--max-total-time-s", type=float, default=21600.0,
                        help="hard budget for the whole run (default 6h)")
    parser.add_argument("--rust-log", default=None,
                        help="override RUST_LOG for the child (default 'info')")
    parser.add_argument("--min-free-mb", type=int, default=None,
                        help="hard floor of free temp space in MiB")
    parser.add_argument("--only-version", action="append", default=None,
                        help="restrict to a manifest version label (repeatable)")
    parser.add_argument("--only-tier", action="append", default=None,
                        help="restrict to a manifest tier name (repeatable)")
    parser.add_argument("--keep-on-failure", action="store_true",
                        help="keep the temp copy of failed rounds for debugging")
    parser.add_argument("--allow-fewer-rounds", action="store_true",
                        help="permit rounds < 3 (smoke tests only)")
    parser.add_argument("--dry-run", action="store_true",
                        help="validate manifest/binaries and print the plan only")
    return parser.parse_args(argv)


def _git_head_best_effort() -> Optional[str]:
    try:
        completed = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            capture_output=True, text=True, timeout=10, check=False,
        )
        if completed.returncode == 0:
            return completed.stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        pass
    return None


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)
    started_wall = utc_now_iso()
    try:
        manifest = load_manifest(args.manifest, allow_fewer_rounds=args.allow_fewer_rounds)
    except (ManifestError, ValueError, TypeError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    versions = manifest.versions
    if args.only_version:
        wanted = set(args.only_version)
        missing = wanted - {v.label for v in versions}
        if missing:
            print(
                f"error: --only-version labels not in manifest: {sorted(missing)}",
                file=sys.stderr,
            )
            return 2
        versions = [v for v in versions if v.label in wanted]
    tiers = manifest.tiers
    if args.only_tier:
        wanted = set(args.only_tier)
        missing = wanted - {t.name for t in tiers}
        if missing:
            print(
                f"error: --only-tier names not in manifest: {sorted(missing)}",
                file=sys.stderr,
            )
            return 2
        tiers = [t for t in tiers if t.name in wanted]
    rounds = args.rounds if args.rounds is not None else manifest.rounds
    if rounds < 1 or (rounds < 3 and not args.allow_fewer_rounds):
        print(
            "error: rounds must be >= 3 for a real comparison "
            "(or pass --allow-fewer-rounds for smoke tests)",
            file=sys.stderr,
        )
        return 2
    per_round_timeout_s = (
        args.per_round_timeout_s
        if args.per_round_timeout_s is not None
        else manifest.per_round_timeout_s
    )
    rust_log = args.rust_log or manifest.rust_log
    min_free_mb = args.min_free_mb if args.min_free_mb is not None else (manifest.min_free_mb or 256)
    if (not math.isfinite(per_round_timeout_s) or per_round_timeout_s <= 0
        or not math.isfinite(args.max_total_time_s) or args.max_total_time_s <= 0
        or min_free_mb <= 0):
        print("error: time budgets and min_free_mb must be finite and positive", file=sys.stderr)
        return 2
    if not args.allow_fewer_rounds and ({v.label for v in versions} != {"raw", "timing", "candidate"}):
        print("error: comparison requires raw, timing, candidate; use --allow-fewer-rounds for smoke runs", file=sys.stderr)
        return 2
    try:
        fixture_receipts = {t.name: verify_fixture(t) for t in tiers}
    except ManifestError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    binaries: Dict[str, Dict[str, Any]] = {}
    try:
        for version in versions:
            if not (isinstance(version.expect_sha256, str) and re.fullmatch(r"[0-9a-f]{64}", version.expect_sha256)
                    and isinstance(version.expect_git_sha, str) and re.fullmatch(r"[0-9a-f]{7,40}", version.expect_git_sha)):
                raise BinaryVerificationError(f"[{version.label}] expect_sha256 and embedded expect_git_sha are required")
            binaries[version.label] = probe_binary(
                version.label,
                version.bin,
                version.expect_sha256,
                version.expect_git_sha,
            )
        if len({r["git_sha"] for r in binaries.values()}) != len(versions):
            raise BinaryVerificationError("expected a distinct source revision per version")
    except BinaryVerificationError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    plan = build_plan(versions, tiers, rounds)
    tmp_root = (
        args.tmp_root or Path(tempfile.gettempdir()) / "holon-v130-compare"
    ).resolve()
    if args.dry_run:
        print(
            f"dry run: {len(plan)} rounds = "
            f"{len(versions)} versions x {len(tiers)} tiers x {rounds} rounds"
        )
        for spec in plan:
            total_bytes = fixture_receipts[spec.tier.name]["database_bytes"]
            print(f"  {spec.round_id}: bin={spec.version.bin} fixture={spec.tier.home} ({human_bytes(total_bytes)})")
        estimated = max(
            required_bytes_for(fixture_receipts[t.name]["database_bytes"], manifest.copy_headroom_factor)
            for t in tiers
        ) + min_free_mb * 1024 * 1024
        print(f"tmp root: {tmp_root}")
        print(f"per-round temp requirement (max tier): ~{human_bytes(estimated)}")
        print(f"per-round timeout: {per_round_timeout_s}s; "
              f"total budget: {args.max_total_time_s}s")
        for record in binaries.values():
            print(
                f"binary {record['label']}: sha256={record['sha256']} "
                f"version={record['product_version_raw']!r} "
                f"git_sha={record['git_sha']}"
            )
        print("dry run: no daemon was started and no measurement was taken")
        return 0

    run_id = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_dir = (args.out or Path("benchmark/v130/results") / run_id).resolve()
    try:
        assert_synthetic_home(out_dir)
        assert_synthetic_home(tmp_root)
        for path in (out_dir, tmp_root):
            if any(_is_under(path, t.fixture) or path == t.fixture for t in tiers):
                raise ManifestError(f"run paths must not be inside input fixture: {path}")
        out_dir.mkdir(parents=True, exist_ok=False)
        tmp_root.mkdir(parents=True, exist_ok=True)
    except (OSError, ManifestError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    ctx = RoundContext(
        tmp_root=tmp_root,
        out_dir=out_dir,
        per_round_timeout_s=per_round_timeout_s,
        stop_timeout_s=manifest.stop_timeout_s,
        probe_interval_s=manifest.probe_interval_s,
        http_timeout_s=manifest.http_timeout_s,
        rust_log=rust_log,
        keep_on_failure=args.keep_on_failure,
        listen_host=DEFAULT_LISTEN_HOST,
        copy_headroom_factor=manifest.copy_headroom_factor,
        min_free_bytes=min_free_mb * 1024 * 1024,
        fixture_receipts=fixture_receipts,
        total_deadline=time.monotonic() + args.max_total_time_s,
    )
    records: List[Dict[str, Any]] = []
    aborted_reason: Optional[str] = None
    try:
        for spec in plan:
            if time.monotonic() >= ctx.total_deadline:
                aborted_reason = (
                    f"total time budget exhausted before {spec.round_id}"
                )
                break
            try:
                record = execute_round(spec, ctx)
            except InsufficientSpaceError as error:
                aborted_reason = str(error)
                break
            records.append(record)
            log_summary = record.get("log_summary") or {}
            bits = [f"{record['round_id']}: {record['status']}"]
            if record.get("total_ready_ms") is not None:
                bits.append(f"total={record['total_ready_ms']}ms")
            if log_summary.get("storage_prepare_elapsed_ms") is not None:
                bits.append(
                    f"storage_prepare={log_summary['storage_prepare_elapsed_ms']}ms"
                )
            if record.get("is_lower_bound"):
                bits.append(f"lower_bound={record['total_ready_ms_lower_bound']}ms")
            if record.get("error"):
                bits.append(f"error={record['error']}")
            print(" ".join(bits), flush=True)
            if record["status"] in {"timeout", "space_exhausted", "interrupted"}:
                aborted_reason = record["error"] or f"active round deadline exceeded: {spec.round_id}"
                break
    except KeyboardInterrupt:
        aborted_reason = "interrupted by operator; partial results written"
        print(
            "interrupted: stopping child processes and writing partial results",
            file=sys.stderr,
        )
    finally:
        for proc in list(ctx.live_procs):
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError, OSError):
                pass
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
        ctx.live_procs.clear()
    if aborted_reason:
        for skipped in plan[len(records):]:
            records.append(
                {
                    "round_id": skipped.round_id,
                    "round": skipped.round_index,
                    "version": skipped.version.label,
                    "tier": skipped.tier.name,
                    "status": "skipped",
                    "error": aborted_reason,
                    "total_ready_ms": None,
                    "total_ready_ms_lower_bound": None,
                    "is_lower_bound": False,
                }
            )
    payload = {
        "schema": SCHEMA,
        "runner_version": RUNNER_VERSION,
        "run": {
            "id": run_id,
            "started_at": started_wall,
            "finished_at": utc_now_iso(),
            "argv": list(sys.argv),
            "cwd": os.getcwd(),
            "git_head": _git_head_best_effort(),
            "manifest": {
                "path": str(manifest.path),
                "sha256": sha256_file(manifest.path),
            },
        },
        "environment": snapshot_environment(),
        "config": {
            "versions": [str(v.bin) for v in versions],
            "tiers": [{"name": t.name, "fixture": str(t.home), "receipt": fixture_receipts[t.name]} for t in tiers],
            "rounds": rounds,
            "per_round_timeout_s": per_round_timeout_s,
            "stop_timeout_s": manifest.stop_timeout_s,
            "probe_interval_s": manifest.probe_interval_s,
            "http_timeout_s": manifest.http_timeout_s,
            "rust_log": rust_log,
            "verify_copy": "sha256 against generator receipt, during every fixture copy",
            "cache_policy": "same copy-before-start procedure, no OS cache flush",
            "listen_host": ctx.listen_host,
            "copy_headroom_factor": manifest.copy_headroom_factor,
            "min_free_bytes": ctx.min_free_bytes,
            "tmp_root": str(tmp_root),
            "keep_on_failure": args.keep_on_failure,
            "max_total_time_s": args.max_total_time_s,
            "aborted_reason": aborted_reason,
        },
        "contract": {
            "expected_backfill_phases": list(EXPECTED_BACKFILL_PHASES),
            "phase_finished_message": PHASE_FINISHED_MESSAGE,
            "backup_timings_message": BACKUP_TIMINGS_MESSAGE,
            "startup_phase_message": STARTUP_PHASE_MESSAGE,
            "health_probe": "single GET /health; success = HTTP 200 and "
            "startup.phase == ready",
            "total_ready_definition": "shared storage_prepare log timestamp to first observed ready /health response",
            "storage_prepare_signal": STORAGE_START_MESSAGE,
        },
        "binaries": binaries,
        "rounds": records,
        "summary": summarize_rounds(records, versions, tiers),
        "notes": [
            "Health timestamp is the first observed ready response, not the unobserved instant the service became ready.",
            "Timed-out rounds are excluded from medians; lower bounds require the shared start signal.",
        ],
    }
    results_path = write_results(out_dir, payload)
    report_path = write_report_md(out_dir, payload)
    print(f"results: {results_path}")
    print(f"report:  {report_path}")
    if aborted_reason:
        print(f"aborted: {aborted_reason}", file=sys.stderr)
    return int(any(record["status"] != "ok" for record in records))


if __name__ == "__main__":
    sys.exit(main())
