#!/usr/bin/env python3
"""Scheduled agy ACP probe: fixed inputs, no raw test output in Actions."""

from contextlib import contextmanager
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import selectors
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
PIN = "1.5.21"
PLATFORM = "linux_amd64"
MANIFEST = (
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app"
    f"/manifests/{PLATFORM}.json"
)
PACKAGE = (
    "https://storage.googleapis.com/antigravity-public/antigravity-cli/"
    "1.5.21-6662629461196800/linux-x64/cli_linux_x64.tar.gz"
)
SHA512 = (
    "bc704c0539f15dcf6f9b0661a68a2a5c18d63ef5e87061b677200e0c2f44cb93ab"
    "8920fd3db609cd54b061559620734955112fdc64900ddaa7c48ad621dc06ae"
)
# GitHub's Ubuntu runners make /opt writable, which fails the parent-chain check.
INSTALL = Path("/usr/lib/holon-acp-nightly")
SYSTEM_PATH = "/usr/bin:/bin"
NO_PRIVS = ["/usr/bin/setpriv", "--no-new-privs", "--"]
CRATE = ROOT / "crates/holon-runtime"
TEST = "runtime::acp::real_agy_smoke::real_agy_acp_smoke"
STAGES = {
    "preflight", "setup", "first_turn", "first_turn_assertions",
    "retire_first_peer", "second_turn", "resume_assertions", "cleanup",
}
STDERR_SAMPLE_BYTES = 4096
MAX_REPORTED_ARGS = 16
PREPARE_SECONDS = 45 * 60
INSTALL_SECONDS = 30
BUILD_SECONDS = 2400
HEARTBEAT_SECONDS = 60
MAX_CARGO_RECORD = 1024 * 1024
PREPARE_STEPS = (
    "Download and verify the locked agy package",
    "Install and check the isolated agy version",
    "Prepare the Rust toolchain",
    "Build and discover the exact ACP smoke test",
)
# A workflow-scoped cache of third-party Rust dependencies only. One exact
# key: an incomplete or foreign restore is discarded, never executed. Both
# cache actions read and write the same directory, which no build reads:
# actions/cache derives the entry version from the restore and save `path`
# lists and extracts archive entries where they were stored relative to the
# workspace, so differing lists never match and anything else would unpack
# into the build's own directories.
CACHE_PREFIX = "acp-nightly-rust-deps-v1"
CACHE_RESTORE_STEP = "Restore the ACP nightly Rust dependency cache"
CACHE_SAVE_STEP = "Save the ACP nightly Rust dependency cache"
CACHE_ACTION_SHA = "0057852bfaa89a56745cba8c7296529d2fc39830"  # actions/cache v4.3.0
CACHE_MANIFEST = "target/acp-nightly-cache.json"
# The save action archives this directory no build reads, after the build
# linked the dependency files into it; the restore action extracts there. Only
# an exact, complete restore is linked from it into the build's view; anything
# else never leaves it, so a miss or a partial restore builds cold without
# deleting anything in the checkout or the shared Cargo directories.
CACHE_RESTORE_DIR = "target/acp-nightly-restore"
CACHE_ENTRIES = ("registry", "git", "deps", "build", ".fingerprint", "acp-nightly-cache.json")
CACHE_RESTORE_PATHS = tuple(f"{CACHE_RESTORE_DIR}/{name}" for name in CACHE_ENTRIES)
CACHE_DIR_ENV = "ACP_NIGHTLY_CACHE_DIR"
CACHE_ENV = ("ACP_NIGHTLY_CACHE_KEY", "ACP_NIGHTLY_CACHE_HIT")
DEP_HASH = r"[0-9a-f]{16}"
CRATE_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
# Never copy stderr into the report, even after masking known environment values.
# A command can print credentials the script does not know about.
STDERR_CAUSES = (
    (b"a password is required", "sudo_password_required"),
    (b"a terminal is required", "sudo_terminal_required"),
    (b"not in the sudoers", "sudo_not_authorized"),
    (b"not allowed to execute", "sudo_not_authorized"),
    (b"file exists", "file_exists"),
    (b"permission denied", "permission_denied"),
    (b"operation not permitted", "operation_not_permitted"),
    (b"read-only file system", "read_only_filesystem"),
    (b"no such file or directory", "file_not_found"),
    (b"command not found", "command_not_found"),
    (b"not a directory", "not_a_directory"),
    (b"no space left on device", "no_space_left"),
    (b"could not resolve", "name_resolution_failed"),
    (b"failed to connect", "connection_failed"),
    (b"operation timed out", "operation_timed_out"),
    (b"ssl certificate problem", "tls_certificate_error"),
    (b"the requested url returned error", "http_error"),
    (b"could not compile", "compilation_failed"),
)


def version(value):
    return value if isinstance(value, str) and re.fullmatch(r"[0-9]{1,6}(?:\.[0-9]{1,6}){2}", value) else None


def report(sha, stage, verdict="FAIL", **fields):
    return {
        "sha": sha if re.fullmatch(r"[0-9a-f]{40}", sha) else None,
        "agy_expected": PIN, "agy_actual": None, "stage": stage,
        "verdict": verdict, "resume_ok": None, "cleanup_ok": None,
        "elapsed_ms": None, "model_calls": None, "failure": None, **fields,
    }


def render(summary):
    return json.dumps(summary, separators=(",", ":"))


def finish(summary):
    line = render(summary)
    print(line)
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a", encoding="utf-8") as out:
            out.write(f"### agy ACP nightly\n\n```json\n{line}\n```\n")
    return int(summary["verdict"] == "FAIL")


def output(name, value):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
        out.write(f"{name}={value}\n")


def scheduled(repo, ref, event, attempt):
    return (repo, ref, event, attempt) == ("holon-run/holon", "refs/heads/main", "schedule", "1")


def credential_result(sha, present):
    return None if present else report(sha, "credential", "SKIPPED_NO_CREDENTIAL", model_calls=0)


def verify_digest(path, expected):
    digest = hashlib.sha512()
    with path.open("rb") as data:
        while chunk := data.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest() == expected


def integrity_failure(sha, path, digest):
    return None if verify_digest(path, digest) else report(sha, "sha512", model_calls=0)


class CheckFailure(subprocess.SubprocessError):
    def __init__(self, diagnostic):
        super().__init__(diagnostic["kind"])
        self.diagnostic = diagnostic


class PrepareTimeout(Exception):
    pass


def remaining(deadline, cap=PREPARE_SECONDS):
    seconds = deadline - time.monotonic()
    if seconds <= 0:
        raise PrepareTimeout
    return min(seconds, cap)


@contextmanager
def prepare_watchdog(deadline):
    # All four step processes share the runner's monotonic clock. The alarm
    # also covers Python work such as verifying and unpacking the package.
    def expired(_signal, _frame):
        raise PrepareTimeout

    previous = signal.signal(signal.SIGALRM, expired)
    try:
        signal.setitimer(signal.ITIMER_REAL, remaining(deadline))
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


def public_argv(command):
    # Keep fixed command words and public paths; redact dynamic paths and values.
    public = {
        "sudo", "-n", "mkdir", "chmod", "install", "mv", "-o", "-g", "-m",
        "root", "0755", "0555", "curl", "--disable", "--fail", "--silent",
        "--show-error", "--proto", "=https", "--max-time", "--output", "8", "120",
        MANIFEST, PACKAGE, *NO_PRIVS, "--version", "rustup", "update", "stable",
        "--no-self-update", "cargo", "test", "--locked", "--manifest-path",
        "--lib", "--no-run", "--message-format=json", "--list", "--exact", TEST,
        "rustc", "-vV", "cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--manifest-path",
        str(INSTALL), str(INSTALL / "agy"), str(INSTALL / "acp_nightly_agy.sh"),
    }
    relative = {
        str(ROOT / "scripts/acp_nightly_agy.sh"): "scripts/acp_nightly_agy.sh",
        str(CRATE / "Cargo.toml"): "crates/holon-runtime/Cargo.toml",
        str(ROOT / "Cargo.lock"): "Cargo.lock",
    }
    return [arg if arg in public else relative.get(arg, "[redacted]")
            for arg in map(os.fspath, command[:MAX_REPORTED_ARGS])]


def command_failure(command, errors, exc):
    size = errors.seek(0, os.SEEK_END)
    errors.seek(0)
    truncated = size > STDERR_SAMPLE_BYTES
    if truncated:
        # Command setup errors tend to be first; build errors tend to be last.
        half = STDERR_SAMPLE_BYTES // 2
        first = errors.read(half)
        errors.seek(size - half)
        chunks = (first.lower(), errors.read(half).lower())
    else:
        chunks = (errors.read(STDERR_SAMPLE_BYTES).lower(),)
    diagnostic = {
        "argv": public_argv(command),
        "stderr_summary": next(
            (cause for pattern, cause in STDERR_CAUSES if any(pattern in chunk for chunk in chunks)),
            "unrecognized_redacted" if size else None,
        ),
        "stderr_truncated": truncated,
    }
    if isinstance(exc, subprocess.CalledProcessError):
        diagnostic.update(kind="command_exit", returncode=exc.returncode)
    elif isinstance(exc, subprocess.TimeoutExpired):
        diagnostic.update(kind="command_timeout")
    else:
        diagnostic.update(kind="command_start", errno=exc.errno)
    return CheckFailure(diagnostic)


def check(command, **kwargs):
    # Spool to a private, automatically closed file so a noisy child cannot
    # fill a pipe or make us load its whole stderr into memory.
    with tempfile.TemporaryFile() as errors:
        try:
            return subprocess.run(command, check=True, stderr=errors, **kwargs)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired, OSError) as exc:
            raise command_failure(command, errors, exc) from None


def curl(url, dest, timeout, deadline):
    check(["curl", "--disable", "--fail", "--silent", "--show-error", "--proto", "=https",
           "--max-time", str(timeout), "--output", str(dest), url],
          stdout=subprocess.DEVNULL, timeout=remaining(deadline, timeout))


def isolation_paths():
    return (INSTALL, *INSTALL.parents, INSTALL / "agy", INSTALL / "antigravity")


def isolation_problem():
    # The unprivileged probe cannot replace the entry point, its target or
    # their parents. no_new_privs also prevents regaining runner sudo access.
    if os.getuid() == 0:
        return "running_as_root", None
    for path in isolation_paths():
        if path.stat().st_uid != 0:
            return "not_root_owned", str(path)
        if os.access(path, os.W_OK):
            return "writable_by_runner", str(path)
    return None


def installed():
    return isolation_problem() is None


def clean_env(home):
    tmp = home / "tmp"
    tmp.mkdir()
    return {
        "HOME": str(home), "TMPDIR": str(tmp), "LC_ALL": "C",
        "PATH": f"{INSTALL}:{SYSTEM_PATH}",
        "XDG_CONFIG_HOME": str(home / "config"), "XDG_CACHE_HOME": str(home / "cache"),
        "XDG_DATA_HOME": str(home / "data"),
    }


def stage_install(package, scratch, deadline):
    binary = scratch / "antigravity"
    with tarfile.open(package, "r:gz") as archive:
        member = archive.getmember("antigravity")
        if not member.isfile() or not member.size:
            raise ValueError("unexpected archive member")
        with archive.extractfile(member) as src, binary.open("wb") as dest:
            while chunk := src.read(1024 * 1024):
                dest.write(chunk)
    for name, args in (
        ("mkdir", ["--", str(INSTALL)]),
        ("chmod", ["0755", str(INSTALL)]),
        ("install", ["-o", "root", "-g", "root", "-m", "0555",
                     str(binary), str(ROOT / "scripts/acp_nightly_agy.sh"), str(INSTALL)]),
        ("mv", [str(INSTALL / "acp_nightly_agy.sh"), str(INSTALL / "agy")]),
    ):
        timeout = remaining(deadline, INSTALL_SECONDS)
        try:
            check(["sudo", "-n", name, *args], stdout=subprocess.DEVNULL, timeout=timeout)
        except (CheckFailure, PrepareTimeout) as exc:
            if isinstance(exc, PrepareTimeout) or exc.diagnostic["kind"] == "command_timeout":
                raise CheckFailure({"kind": "command_timeout", "command": name}) from None
            raise


class CargoArtifacts:
    def __init__(self):
        self.pending = b""
        self.count = 0
        self.binaries = []

    def feed(self, chunk):
        # None means discard through the next newline; bound memory even
        # when a child writes an arbitrarily large non-JSON line.
        parts = chunk.split(b"\n")
        for index, line in enumerate(parts):
            if self.pending is not None and len(self.pending) + len(line) <= MAX_CARGO_RECORD:
                self.pending += line
            else:
                self.pending = None
            if index < len(parts) - 1:
                if self.pending:
                    self.record(self.pending)
                self.pending = b""

    def record(self, line):
        try:
            data = json.loads(line)
            if data.get("reason") != "compiler-artifact":
                return
            self.count += 1
            if (data.get("manifest_path") == str(CRATE / "Cargo.toml")
                    and data["target"]["kind"] == ["lib"] and data["profile"]["test"]
                    and isinstance(data["executable"], str) and data["executable"]
                    and len(self.binaries) < 2):
                self.binaries.append(Path(data["executable"]))
        except (AttributeError, KeyError, TypeError, ValueError, RecursionError):
            # Child output is never forwarded, even when it isn't Cargo JSON.
            pass


def build_progress(event, started, count):
    fields = {"elapsed_ms": int((time.monotonic() - started) * 1000), "artifacts": count}
    try:
        fields["free_disk_bytes"] = shutil.disk_usage(ROOT).free
    except OSError:
        pass
    try:
        pages = os.sysconf("SC_AVPHYS_PAGES")
        page_size = os.sysconf("SC_PAGE_SIZE")
        if pages >= 0 and page_size > 0:
            fields["available_memory_bytes"] = pages * page_size
    except (OSError, ValueError):
        pass
    print(f"acp-nightly build {event} {render(fields)}", file=sys.stderr, flush=True)


def compiled_test(deadline):
    command = ["cargo", "test", "--locked", "--manifest-path", str(CRATE / "Cargo.toml"),
               "--lib", "--no-run", "--message-format=json"]
    started = time.monotonic()
    stop = min(deadline, started + BUILD_SECONDS)
    next_heartbeat = started + HEARTBEAT_SECONDS
    artifacts = CargoArtifacts()
    build_progress("start", started, 0)
    try:
        with tempfile.TemporaryFile() as errors, selectors.DefaultSelector() as selector:
            try:
                remaining(stop)
                with subprocess.Popen(command, cwd=ROOT, stdout=subprocess.PIPE, stderr=errors,
                                      start_new_session=True) as process:
                    try:
                        selector.register(process.stdout, selectors.EVENT_READ)
                        while selector.get_map() or process.poll() is None:
                            now = time.monotonic()
                            if now >= stop:
                                raise subprocess.TimeoutExpired(command, BUILD_SECONDS)
                            if now >= next_heartbeat:
                                build_progress("heartbeat", started, artifacts.count)
                                next_heartbeat = time.monotonic() + HEARTBEAT_SECONDS
                            delay = max(0, min(stop, next_heartbeat) - time.monotonic())
                            if not selector.get_map():
                                try:
                                    process.wait(timeout=delay)
                                except subprocess.TimeoutExpired:
                                    pass
                                continue
                            for key, _ in selector.select(delay):
                                chunk = os.read(key.fd, 65536)
                                if chunk:
                                    artifacts.feed(chunk)
                                else:
                                    artifacts.feed(b"\n")
                                    selector.unregister(key.fileobj)
                        if time.monotonic() >= stop:
                            raise subprocess.TimeoutExpired(command, BUILD_SECONDS)
                    except BaseException:
                        # Do not leave rustc or a build script running after a deadline.
                        try:
                            os.killpg(process.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        raise
                    if process.returncode:
                        raise subprocess.CalledProcessError(process.returncode, command)
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired, OSError) as exc:
                raise command_failure(command, errors, exc) from None
    finally:
        build_progress("end", started, artifacts.count)
    if len(artifacts.binaries) != 1:
        raise CheckFailure({"kind": "libtest_count_mismatch"})
    return artifacts.binaries[0]


def cache_progress(event, **fields):
    print(f"acp-nightly cache {event} {render(fields)}", file=sys.stderr, flush=True)


def cache_key(deadline):
    # Platform, host, toolchain, compile configuration and lock file each
    # isolate the artifacts; a key never depends on the workspace sources.
    lines = check(["rustc", "-vV"], cwd=ROOT, stdout=subprocess.PIPE,
                  timeout=remaining(deadline, 15)).stdout.decode().splitlines()
    facts = dict(line.split(": ", 1) for line in lines if ": " in line)
    lock = hashlib.sha256((ROOT / "Cargo.lock").read_bytes()).hexdigest()[:16]
    debug = os.environ.get("CARGO_PROFILE_TEST_DEBUG", "")
    incremental = os.environ.get("CARGO_INCREMENTAL", "")
    if not (re.fullmatch(r"\d+\.\d+\.\d+(?:-[0-9a-z.]+)?", facts.get("release", ""))
            and re.fullmatch(r"[0-9a-f]{7,40}", facts.get("commit-hash", ""))
            and re.fullmatch(r"[A-Za-z0-9_.-]+", facts.get("host", ""))
            and re.fullmatch(r"[0-9a-z-]*", debug) and re.fullmatch(r"[0-9a-z-]*", incremental)):
        raise ValueError("unrecognized toolchain or configuration")
    environment = sorted((name, value) for name, value in os.environ.items()
                         if name.startswith("CARGO_PROFILE_")
                         or name in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS"))
    config = hashlib.sha256(render(environment).encode()).hexdigest()[:16]
    return (f"{CACHE_PREFIX}-{facts['host']}-rustc{facts['release']}-{facts['commit-hash'][:12]}"
            f"-lock{lock}-testdebug{debug or 'default'}-incremental{incremental or 'default'}-config{config}")


def cache_roots(root=ROOT, home=None):
    # Prefixes keep the manifest independent of the checkout and home paths.
    home = Path.home() if home is None else Path(home)
    return {"root": (root / "target/debug/deps", root / "target/debug/build", root / "target/debug/.fingerprint"),
            "home": (home / ".cargo/registry", home / ".cargo/git")}


def cache_base(prefix, root, home):
    if prefix == "root":
        return root
    if prefix == "home":
        return Path.home() if home is None else Path(home)
    raise ValueError("unknown manifest prefix")


def cache_staged(prefix, relative, area):
    # The restore area holds each cached directory at its top level.
    for name, base in (("deps", "target/debug/deps"), ("build", "target/debug/build"),
                       (".fingerprint", "target/debug/.fingerprint")):
        if prefix == "root" and relative.startswith(base + "/"):
            return area / name / relative.removeprefix(base + "/")
    for name, base in (("registry", ".cargo/registry"), ("git", ".cargo/git")):
        if prefix == "home" and relative.startswith(base + "/"):
            return area / name / relative.removeprefix(base + "/")
    return None


def cache_link(source, target):
    # Publish one verified file atomically; a failed link falls back to a copy.
    target.parent.mkdir(parents=True, exist_ok=True)
    partial = target.with_name(target.name + ".acp-nightly-partial")
    try:
        try:
            os.link(source, partial)
        except OSError:
            shutil.copy2(source, partial)
        os.replace(partial, target)
    except BaseException:
        try:
            partial.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def cache_restore(key, hit, staging, root=ROOT, home=None):
    """Link an exact, complete restore into the build's view.

    Return (files, bytes) only when every restored file is listed in the
    manifest with this key and the right size. Anything else stays in the
    restore area, which is then discarded; nothing is removed elsewhere.
    """
    if hit != "true":
        # Nothing was restored, so there is nothing partial to execute.
        shutil.rmtree((root / CACHE_RESTORE_DIR).resolve(), ignore_errors=True)
        return None
    area = (root / CACHE_RESTORE_DIR).resolve()
    if not staging or Path(staging).resolve() != area:
        # Content may have landed where the build reads it and cannot be told
        # apart from the checkout or the shared Cargo directories.
        raise CheckFailure({"kind": "cache_restore_unisolated"})
    manifest = area / Path(CACHE_MANIFEST).name
    try:
        verified = []
        if manifest.is_file():
            if not manifest.is_symlink():
                data = json.loads(manifest.read_text(encoding="utf-8"))
                files = data["files"]
                if data["key"] != key or not key or not isinstance(files, list) or not files:
                    raise ValueError("foreign manifest")
                for prefix, relative, size in files:
                    path = cache_staged(prefix, relative, area)
                    if (path is None or ".." in Path(relative).parts or type(size) is not int
                            or not path.is_file() or path.is_symlink() or path.stat().st_size != size):
                        raise ValueError("incomplete restore")
                    verified.append((path, cache_base(prefix, root, home) / relative, size))
        present = {Path(current) / name for current, _, names in os.walk(area) for name in names}
        if not verified or present != {path for path, _, _ in verified} | {manifest}:
            raise ValueError("incomplete restore")
    except (ValueError, TypeError, KeyError, AttributeError, OSError, RecursionError):
        shutil.rmtree(area, ignore_errors=True)
        return None
    try:
        for source, target, _ in verified:
            cache_link(source, target)
    except OSError as exc:
        # Neither clean nor complete: never build, save or probe on it.
        raise CheckFailure({"kind": "cache_restore_failed", "errno": exc.errno}) from None
    shutil.rmtree(area, ignore_errors=True)
    return len(verified), sum(size for _, _, size in verified)


def local_packages(root):
    # Path crates have no registry or git source; they are never cached.
    result = check(["cargo", "metadata", "--locked", "--offline", "--format-version", "1",
                    "--manifest-path", str(root / CRATE.relative_to(ROOT) / "Cargo.toml")],
                   cwd=root, stdout=subprocess.PIPE, timeout=120)
    packages = json.loads(result.stdout)["packages"]
    names = [package["name"] for package in packages if package.get("source") is None]
    if not names or not all(isinstance(name, str) and CRATE_NAME.fullmatch(name.replace("-", "_")) for name in names):
        raise ValueError("unrecognized local packages")
    return names


def prune_local(root, packages):
    # Local crate artifacts, including the discovered test executable, are never
    # cached; only third-party dependency artifacts remain.
    removed = 0
    for package in packages:
        for directory, pattern in (("deps", rf"(?:lib)?{re.escape(package.replace('-', '_'))}-{DEP_HASH}"),
                                   ("build", rf"{re.escape(package)}-{DEP_HASH}"),
                                   (".fingerprint", rf"{re.escape(package)}-{DEP_HASH}")):
            for path in (root / "target/debug" / directory).glob("*"):
                if re.match(pattern, path.name):
                    if path.is_dir() and not path.is_symlink():
                        shutil.rmtree(path)
                    else:
                        path.unlink()
                    removed += 1
    return removed


def write_manifest(key, root=ROOT, home=None):
    files, total = [], 0
    for prefix, directories in cache_roots(root, home).items():
        base = cache_base(prefix, root, home)
        for directory in directories:
            for current, _, names in os.walk(directory):
                for name in names:
                    path = Path(current) / name
                    if path.is_symlink():
                        continue
                    size = path.stat().st_size
                    files.append([prefix, str(path.relative_to(base)), size])
                    total += size
    files.sort()
    manifest = root / CACHE_MANIFEST
    manifest.parent.mkdir(parents=True, exist_ok=True)
    manifest.write_text(render({"key": key, "files": files, "bytes": total}), encoding="utf-8")
    return len(files), total


def cache_stage(root=ROOT, home=None):
    """Link every cached file into the directory the save action archives.

    Return (files, bytes). Any problem leaves nothing to archive, so the save
    step is skipped and a later restore of this key simply misses.
    """
    area = (root / CACHE_RESTORE_DIR).resolve()
    shutil.rmtree(area, ignore_errors=True)
    files, total = [], 0
    for prefix, directories in cache_roots(root, home).items():
        base = cache_base(prefix, root, home)
        for directory in directories:
            for current, _, names in os.walk(directory):
                for name in names:
                    path = Path(current) / name
                    if path.is_symlink():
                        continue
                    files.append((path, cache_staged(prefix, str(path.relative_to(base)), area), path.stat().st_size))
    try:
        for source, target, _ in files:
            cache_link(source, target)
        cache_link(root / CACHE_MANIFEST, area / Path(CACHE_MANIFEST).name)
    except OSError:
        shutil.rmtree(area, ignore_errors=True)
        raise
    return len(files), sum(size for _, _, size in files)


def cache_prepare_save(key, binary, scratch, root=ROOT, home=None):
    """Return (test path, evidence or None). Cache problems never fail here."""
    # Only third-party dependency artifacts are saved; the discovered test is
    # moved out of the pruned tree first, and the smoke runs that copy.
    if not key.startswith(CACHE_PREFIX):
        return binary, None
    test, held, started = binary, scratch / binary.name, time.monotonic()
    try:
        try:
            os.link(binary, held)
            method = "link"
        except OSError:
            try:
                shutil.copy2(binary, held)
            except OSError:
                held.unlink(missing_ok=True)
                raise
            method = "copy"
        # From here the original may be pruned; the smoke runs the held copy.
        test = held
        removed = prune_local(root, local_packages(root))
        write_manifest(key, root, home)
        count, total = cache_stage(root, home)
    except CheckFailure as exc:
        cache_progress("prepare-failed", kind=exc.diagnostic["kind"])
        return test, None
    except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError):
        cache_progress("prepare-failed", kind="cache_error")
        return test, None
    return test, {"method": method, "pruned": removed, "files": count, "bytes": total,
                  "elapsed_ms": int((time.monotonic() - started) * 1000)}


def prepare(sha, command, scratch=None):
    stage, actual = "prepare_state", None

    def fail(kind, **fields):
        return finish(report(sha, stage, agy_actual=actual, model_calls=0,
                             failure={"kind": kind, **fields}))

    try:
        if command == "download":
            deadline = time.monotonic() + PREPARE_SECONDS
            stage = "platform"
        elif scratch is not None:
            deadline = float((scratch / "deadline").read_text(encoding="utf-8"))
            if not math.isfinite(deadline) or deadline - time.monotonic() > PREPARE_SECONDS:
                return fail("invalid_deadline")
        else:
            return fail("missing_directory")

        with prepare_watchdog(deadline):
            if command in ("toolchain", "build"):
                actual = version((scratch / "version").read_text(encoding="utf-8"))
                if actual != PIN:
                    return fail("invalid_installed_version")
            if command == "download":
                if (platform.system(), platform.machine(), platform.libc_ver()[0]) != ("Linux", "x86_64", "glibc"):
                    return fail("unsupported_platform")
                scratch = Path(tempfile.mkdtemp(prefix="holon-acp-nightly-", dir=os.environ["RUNNER_TEMP"]))
                try:
                    manifest = scratch / "manifest.json"
                    curl(MANIFEST, manifest, 8, deadline)
                    latest = version(json.loads(manifest.read_text()).get("version"))
                    if latest and latest != PIN:
                        print(f"Official manifest reports {latest}; keeping locked {PIN}.", file=sys.stderr)
                except (OSError, ValueError, AttributeError, CheckFailure):
                    print("Official manifest unavailable; keeping locked agy.", file=sys.stderr)
                stage = "download"
                package = scratch / "agy.tar.gz"
                curl(PACKAGE, package, 120, deadline)
                stage = "sha512"
                if not verify_digest(package, SHA512):
                    return fail("checksum_mismatch")
                (scratch / "deadline").write_text(str(deadline), encoding="utf-8")
                output("directory", str(scratch))
            elif command == "install":
                stage = "update_isolation"
                stage_install(scratch / "agy.tar.gz", scratch, deadline)
                try:
                    problem = isolation_problem()
                except OSError as exc:
                    path = next((str(p) for p in isolation_paths() if str(p) == exc.filename), None)
                    return fail("isolation_assertion", reason="path_check_failed", path=path, errno=exc.errno)
                if problem is not None:
                    reason, path = problem
                    return fail("isolation_assertion", reason=reason, path=path)
                stage = "version"
                env = clean_env(scratch)
                logged = check([*NO_PRIVS, str(INSTALL / "agy"), "--version"], env=env,
                               stdout=subprocess.PIPE, timeout=remaining(deadline, 15)).stdout
                actual = version(logged.decode().strip().removeprefix("agy "))
                if actual != PIN:
                    return fail("unexpected_version")
                (scratch / "version").write_text(actual, encoding="utf-8")
            elif command == "toolchain":
                stage = "rust_toolchain"
                check(["rustup", "update", "stable", "--no-self-update"],
                      stdout=subprocess.DEVNULL, timeout=remaining(deadline, 120))
                output("cache_key", cache_key(deadline))
            elif command == "build":
                key = os.environ.get("ACP_NIGHTLY_CACHE_KEY", "")
                key = key if key.startswith(CACHE_PREFIX) else ""
                stage = "cache_restore"
                started = time.monotonic()
                restored = cache_restore(key, os.environ.get("ACP_NIGHTLY_CACHE_HIT"),
                                         os.environ.get(CACHE_DIR_ENV, ""))
                cache_progress("restore", key=key or None, hit=restored is not None,
                               files=None if restored is None else restored[0],
                               bytes=None if restored is None else restored[1],
                               elapsed_ms=int((time.monotonic() - started) * 1000))
                stage = "build"
                binary = compiled_test(deadline)
                stage = "test_discovery"
                with tempfile.TemporaryDirectory(dir=scratch) as home:
                    found = check([*NO_PRIVS, binary, "--list", "--exact", TEST], cwd=CRATE,
                                  env=clean_env(Path(home)), stdout=subprocess.PIPE,
                                  timeout=remaining(deadline, 15)).stdout
                tests = [line for line in found.splitlines() if line.endswith(b": test")]
                if tests != [f"{TEST}: test".encode()]:
                    return fail("test_count_mismatch")
                stage = "cache_prepare"
                test, saved = cache_prepare_save(key, binary, scratch)
                if saved:
                    cache_progress("prepared", **saved)
                    output("cacheable", "true")
                (scratch / "test").write_text(str(test), encoding="utf-8")
                output("ready", "true")
        return 0
    except PrepareTimeout:
        return fail("prepare_timeout")
    except CheckFailure as exc:
        return fail(**exc.diagnostic)
    except OSError as exc:
        return fail("prepare_error", errno=exc.errno)
    except (ValueError, TypeError, KeyError, tarfile.TarError, subprocess.SubprocessError):
        return fail("prepare_error")


def probe_summary(sha, log, status):
    # libtest may put its test name on the same line as the probe JSON.
    prefix = f"test {TEST} ... ".encode()
    evidence = []
    for line in log.splitlines():
        line = line.removeprefix(prefix)
        if line.startswith(b'{"utc":'):
            try:
                evidence.append(json.loads(line))
            except ValueError:
                return report(sha, "test_report")
    if len(evidence) != 1:
        return report(sha, "test_report")
    data = evidence[0]
    duration = data.get("elapsed_ms")
    fields = {
        "agy_actual": version(data.get("agy_version")),
        "elapsed_ms": duration if type(duration) is int and 0 <= duration <= 360000 else None,
        **{key: data.get(key) if type(data.get(key)) is bool else None
           for key in ("resume_ok", "cleanup_ok")},
    }
    stage = data.get("stage")
    if not isinstance(stage, str) or stage not in STAGES:
        stage = "test_report"
    if status != 0 and data.get("verdict") == "BLOCKED" and data.get("reason") == "ACP explicitly requires authentication":
        stage = "authentication"
    elif status == 0 and not re.search(rb"(?m)^test result: ok\. 1 passed; 0 failed;", log):
        stage = "test_count"
    elif (status == 0 and stage == "resume_assertions" and data.get("verdict") == "PASS"
          and data.get("holon_sha") == sha and fields["agy_actual"] == PIN
          and fields["elapsed_ms"] is not None and 0 <= fields["elapsed_ms"] < 300000
          and all(data.get(key) is True for key in (
              "disk_match", "old_peer_exited", "resume_ok", "second_prompt_excludes_marker",
              "context_match", "cleanup_ok",
          ))):
        return report(sha, stage, "PASS", **fields)
    return report(sha, stage, **fields)


def run_probe(sha, state):
    key = os.environ.pop("GEMINI_API_KEY", "")
    try:
        if not key or not installed():
            return finish(report(sha, "probe_admission", model_calls=0))
        binary = Path(state.read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory(dir=state.parent) as temp, tempfile.TemporaryFile() as logs:
            env = clean_env(Path(temp))
            env.update(GEMINI_API_KEY=key, HOLON_ACP_REAL_AGY="1")
            run = subprocess.run([*NO_PRIVS, binary, TEST, "--exact", "--nocapture", "--color", "never"],
                                 cwd=CRATE, env=env, stdout=logs, stderr=subprocess.DEVNULL, timeout=330)
            logs.seek(0)
            raw = logs.read(1024 * 1024 + 1)
            summary = probe_summary(sha, raw, run.returncode) if len(raw) <= 1024 * 1024 else report(sha, "test_report")
        return finish(summary)
    except subprocess.TimeoutExpired:
        return finish(report(sha, "probe_timeout"))
    except (OSError, ValueError):
        return finish(report(sha, "probe_execution"))
    finally:
        state.unlink(missing_ok=True)


def prepare_evidence(pages):
    """Last reported prepare step, not an inferred final verdict."""
    jobs = [job for page in pages for job in page["jobs"] if job["name"] == "probe"]
    if len(jobs) == 1:
        steps = {step["name"]: step for step in jobs[0]["steps"]}
        for name in reversed(PREPARE_STEPS):
            step = steps.get(name)
            if not step:
                continue
            status = step.get("status")
            if status == "in_progress":
                return {"step": name, "status": status, "conclusion": None}
            if status == "completed" and step.get("started_at") and step.get("conclusion") != "skipped":
                return {"step": name, "status": status, "conclusion": step.get("conclusion")}
    return {"step": None, "status": "unknown", "conclusion": None}


def main():
    command, = sys.argv[1:]
    if command == "prepare-evidence":
        try:
            print(render(prepare_evidence(json.load(sys.stdin))))
        except (ValueError, KeyError, TypeError, AttributeError):
            print("Expected attempt-specific Jobs API pages (gh api --paginate --slurp).", file=sys.stderr)
            return 2
        return 0
    sha = os.environ.get("GITHUB_SHA", "")
    eligible = scheduled(*(os.environ.get(name) for name in (
        "GITHUB_REPOSITORY", "GITHUB_REF", "GITHUB_EVENT_NAME", "GITHUB_RUN_ATTEMPT",
    )))
    if command == "gate":
        if not eligible:
            return finish(report(sha, "trigger", model_calls=0))
        if os.environ.get("ACP_NIGHTLY_HAS_BROAD_CREDENTIAL") != "false":
            return finish(report(sha, "credential_scope", model_calls=0))
        output("scheduled", "true")
        return 0
    if not eligible:
        return finish(report(sha, "trigger", model_calls=0))
    if command == "credential":
        present = os.environ.get("ACP_NIGHTLY_HAS_CREDENTIAL") == "true"
        output("present", str(present).lower())
        summary = credential_result(sha, present)
        return finish(summary) if summary else 0
    directory = os.environ.get("ACP_NIGHTLY_PREPARE_DIR")
    if command in ("download", "install", "toolchain", "build"):
        return prepare(sha, command, Path(directory) if directory else None)
    if command == "probe":
        if not directory:
            return finish(report(sha, "probe_admission", model_calls=0))
        return run_probe(sha, Path(directory) / "test")
    return 2


if __name__ == "__main__":
    sys.exit(main())
