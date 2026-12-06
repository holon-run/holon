#!/usr/bin/env python3
"""Scheduled agy ACP probe: fixed inputs, no raw test output in Actions."""

import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tarfile
import tempfile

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


def public_argv(command):
    # Keep fixed command words and public paths; redact dynamic paths and values.
    public = {
        "sudo", "-n", "mkdir", "chmod", "install", "mv", "-o", "-g", "-m",
        "root", "0755", "0555", "curl", "--disable", "--fail", "--silent",
        "--show-error", "--proto", "=https", "--max-time", "--output", "8", "120",
        MANIFEST, PACKAGE, *NO_PRIVS, "--version", "rustup", "update", "stable",
        "--no-self-update", "cargo", "test", "--locked", "--manifest-path",
        "--lib", "--no-run", "--message-format=json", "--list", "--exact", TEST,
        str(INSTALL), str(INSTALL / "agy"), str(INSTALL / "acp_nightly_agy.sh"),
    }
    relative = {
        str(ROOT / "scripts/acp_nightly_agy.sh"): "scripts/acp_nightly_agy.sh",
        str(CRATE / "Cargo.toml"): "crates/holon-runtime/Cargo.toml",
    }
    return [arg if arg in public else relative.get(arg, "[redacted]")
            for arg in map(os.fspath, command[:MAX_REPORTED_ARGS])]


def check(command, **kwargs):
    # Spool to a private, automatically closed file so a noisy child cannot
    # fill a pipe or make us load its whole stderr into memory.
    with tempfile.TemporaryFile() as errors:
        try:
            return subprocess.run(command, check=True, stderr=errors, **kwargs)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired, OSError) as exc:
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
            raise CheckFailure(diagnostic) from None


def curl(url, dest, timeout):
    check(["curl", "--disable", "--fail", "--silent", "--show-error", "--proto", "=https",
           "--max-time", str(timeout), "--output", str(dest), url], stdout=subprocess.DEVNULL)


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


def stage_install(package, scratch):
    binary = scratch / "antigravity"
    with tarfile.open(package, "r:gz") as archive:
        member = archive.getmember("antigravity")
        if not member.isfile() or not member.size:
            raise ValueError("unexpected archive member")
        with archive.extractfile(member) as src, binary.open("wb") as dest:
            while chunk := src.read(1024 * 1024):
                dest.write(chunk)
    check(["sudo", "-n", "mkdir", "--", str(INSTALL)], stdout=subprocess.DEVNULL)
    check(["sudo", "-n", "chmod", "0755", str(INSTALL)], stdout=subprocess.DEVNULL)
    check(["sudo", "-n", "install", "-o", "root", "-g", "root", "-m", "0555",
           str(binary), str(ROOT / "scripts/acp_nightly_agy.sh"), str(INSTALL)],
          stdout=subprocess.DEVNULL)
    check(["sudo", "-n", "mv", str(INSTALL / "acp_nightly_agy.sh"), str(INSTALL / "agy")],
          stdout=subprocess.DEVNULL)


def compiled_test():
    # Ask Cargo for the precise libtest executable. Compilation and test
    # discovery stay outside the step that has the API key.
    with tempfile.TemporaryFile() as logs:
        check(["cargo", "test", "--locked", "--manifest-path", str(CRATE / "Cargo.toml"),
               "--lib", "--no-run", "--message-format=json"], cwd=ROOT, stdout=logs, timeout=2400)
        logs.seek(0)
        binaries = []
        for line in logs:
            record = json.loads(line)
            if (record.get("reason") == "compiler-artifact"
                    and record.get("manifest_path") == str(CRATE / "Cargo.toml")
                    and record["target"]["kind"] == ["lib"] and record["profile"]["test"]
                    and record["executable"]):
                binaries.append(Path(record["executable"]))
    (binary,) = binaries
    return binary


def prepare_report(sha, state):
    stage, actual = "platform", None

    def fail(kind, **fields):
        return report(sha, stage, agy_actual=actual, model_calls=0,
                      failure={"kind": kind, **fields})

    try:
        if (platform.system(), platform.machine(), platform.libc_ver()[0]) != ("Linux", "x86_64", "glibc"):
            return fail("unsupported_platform")
        with tempfile.TemporaryDirectory(dir=state.parent) as temp:
            scratch = Path(temp)
            # Keep advisory messages off FAIL stdout so it stays single-line JSON.
            manifest_notice = None
            try:
                manifest = scratch / "manifest.json"
                curl(MANIFEST, manifest, 8)
                latest = version(json.loads(manifest.read_text()).get("version"))
                if latest and latest != PIN:
                    manifest_notice = f"Official manifest reports {latest}; keeping locked {PIN}."
            except (OSError, ValueError, AttributeError, subprocess.SubprocessError):
                manifest_notice = "Official manifest unavailable; keeping locked agy."
            stage = "download"
            package = scratch / "agy.tar.gz"
            curl(PACKAGE, package, 120)
            stage = "sha512"
            if integrity_failure(sha, package, SHA512):
                return fail("checksum_mismatch")
            stage = "update_isolation"
            stage_install(package, scratch)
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
            logged = check([*NO_PRIVS, str(INSTALL / "agy"), "--version"],
                           env=env, stdout=subprocess.PIPE, timeout=15).stdout
            actual = version(logged.decode().strip().removeprefix("agy "))
            if actual != PIN:
                return fail("unexpected_version")
            stage = "rust_toolchain"
            check(["rustup", "update", "stable", "--no-self-update"],
                  stdout=subprocess.DEVNULL, timeout=120)
            stage = "build"
            binary = compiled_test()
            stage = "test_discovery"
            found = check([*NO_PRIVS, binary, "--list", "--exact", TEST],
                          cwd=CRATE, env=env, stdout=subprocess.PIPE, timeout=15).stdout
            if found.splitlines().count(f"{TEST}: test".encode()) != 1:
                return fail("test_count_mismatch")
            state.write_text(str(binary), encoding="utf-8")
        output("ready", "true")
        if manifest_notice:
            print(manifest_notice)
        return None
    except CheckFailure as exc:
        return fail(**exc.diagnostic)
    except OSError as exc:
        return fail("prepare_error", errno=exc.errno)
    except (ValueError, TypeError, KeyError, tarfile.TarError, subprocess.SubprocessError):
        return fail("prepare_error")


def prepare(sha, state):
    summary = prepare_report(sha, state)
    return finish(summary) if summary is not None else 0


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


def main():
    command, = sys.argv[1:]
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
    state = Path(os.environ["RUNNER_TEMP"]) / "holon-acp-nightly-test"
    if command == "prepare":
        return prepare(sha, state)
    if command == "probe":
        return run_probe(sha, state)
    return 2


if __name__ == "__main__":
    sys.exit(main())
