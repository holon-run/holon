#!/usr/bin/env python3
"""Exercise the same entry points with local fixtures, without keys or network."""

from contextlib import ExitStack, redirect_stdout
import errno
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import acp_nightly as nightly

FIXTURE = Path(__file__).parent / "fixtures/acp_nightly/evidence.json"
EXPECTED_SHA512 = (
    "1df449867da33a3ff15dbb13b3fd072089f4b8bab0e35cd96412d22704f59e01619"
    "23dfbc2513374dc3e2c4eca6339b3b2cb778b71c3ed2585f45ef2dd6d080f"
)
SHA = "0123456789abcdef0123456789abcdef01234567"
TEST_OK = b"\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out\n"
TEST_ZERO = b"\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out\n"


def tampered_summary(directory, sha=SHA):
    tampered = directory / "tampered"
    tampered.write_bytes(FIXTURE.read_bytes() + b"tampered\n")
    return nightly.integrity_failure(sha, tampered, EXPECTED_SHA512)


def entrypoint(command, directory, **overrides):
    destination = directory / "outputs"
    destination.write_text("")
    env = {
        "GITHUB_SHA": SHA, "GITHUB_REPOSITORY": "holon-run/holon", "GITHUB_REF": "refs/heads/main",
        "GITHUB_EVENT_NAME": "schedule", "GITHUB_RUN_ATTEMPT": "1",
        "GITHUB_OUTPUT": str(destination), "ACP_NIGHTLY_HAS_BROAD_CREDENTIAL": "false", **overrides,
    }
    proc = subprocess.run([sys.executable, "-B", str(ROOT / "scripts/acp_nightly.py"), command],
                          env=env, capture_output=True, text=True, timeout=10)
    assert not proc.stderr, "unexpected diagnostic"
    return proc.returncode, proc.stdout, destination.read_text()


def prepare_failures(directory):
    fakebin = directory / "bin"
    fakebin.mkdir()
    sudo = fakebin / "sudo"
    sudo.write_text(
        "#!/bin/sh\n"
        "printf 'mkdir: %s: File exists\\n' \"$GEMINI_API_KEY\" >&2\n"
        f"printf '%0{nightly.STDERR_SAMPLE_BYTES + 1}d' 0 >&2\n"
        "exit 23\n"
    )
    sudo.chmod(0o700)
    binary = directory / "antigravity"
    binary.write_bytes(b"fixture")
    state = directory / "state"
    summary_file = directory / "step-summary"
    output = directory / "prepare-output"
    secret = "FAKE_NIGHTLY_SECRET_UNREDACTED"

    def offline_curl(url, dest, timeout):
        if url == nightly.MANIFEST:
            raise OSError("manifest unavailable")
        with tarfile.open(dest, "w:gz") as archive:
            archive.add(binary, arcname="antigravity")

    def failed_prepare():
        summary_file.write_text("")
        with StringIO() as capture, redirect_stdout(capture):
            assert nightly.prepare(SHA, state) == 1
            line = capture.getvalue()
        assert line.count("\n") == 1 and len(line.encode()) < 2048
        summary = summary_file.read_text()
        assert line in summary and secret not in line + summary
        assert not state.exists() and not output.exists()
        result = json.loads(line)
        assert (result["verdict"], result["model_calls"]) == ("FAIL", 0)
        return result

    with ExitStack() as fixtures:
        fixtures.enter_context(patch.dict(os.environ, {
            "PATH": str(fakebin), "GEMINI_API_KEY": secret,
            "GITHUB_STEP_SUMMARY": str(summary_file), "GITHUB_OUTPUT": str(output),
        }, clear=True))
        fixtures.enter_context(patch.multiple(
            nightly.platform, system=lambda: "Linux", machine=lambda: "x86_64", libc_ver=lambda: ("glibc", ""),
        ))
        fixtures.enter_context(patch.object(nightly, "curl", side_effect=offline_curl))
        fixtures.enter_context(patch.object(nightly, "verify_digest", return_value=True))
        install_failure = failed_prepare()
        assert install_failure["stage"] == "update_isolation"
        assert install_failure["failure"] == {
            "kind": "command_exit", "returncode": 23,
            "argv": ["sudo", "-n", "mkdir", "--", str(nightly.INSTALL)],
            "stderr_summary": "file_exists", "stderr_truncated": True,
        }

        with patch.object(nightly, "stage_install"):
            with patch.object(nightly.os, "getuid", return_value=1000), \
                    patch.object(Path, "stat", return_value=SimpleNamespace(st_uid=0)), \
                    patch.object(nightly.os, "access", side_effect=lambda path, _: path == nightly.INSTALL.parent):
                problem = nightly.isolation_problem()
                assert problem == ("writable_by_runner", str(nightly.INSTALL.parent))
                assert not nightly.installed()
            with patch.object(nightly, "isolation_problem", return_value=problem):
                isolation_failure = failed_prepare()
                assert isolation_failure["stage"] == "update_isolation"
                assert isolation_failure["failure"] == {
                    "kind": "isolation_assertion", "reason": "writable_by_runner", "path": str(nightly.INSTALL.parent),
                }

        with patch.object(nightly, "stage_install"), patch.object(
            nightly, "isolation_problem", side_effect=FileNotFoundError(errno.ENOENT, secret, str(nightly.INSTALL / "agy")),
        ):
            missing_path = failed_prepare()
            assert missing_path["failure"] == {
                "kind": "isolation_assertion", "reason": "path_check_failed",
                "path": str(nightly.INSTALL / "agy"), "errno": errno.ENOENT,
            }

        # A non-command exception must never interpolate the underlying message.
        with patch.object(nightly, "stage_install", side_effect=ValueError(secret)):
            assert failed_prepare()["failure"] == {"kind": "prepare_error"}

        with ExitStack() as success, StringIO() as capture, redirect_stdout(capture):
            output.write_text("")
            success.enter_context(patch.object(nightly, "stage_install"))
            success.enter_context(patch.object(nightly, "isolation_problem", return_value=None))
            success.enter_context(patch.object(nightly, "compiled_test", return_value=binary))
            success.enter_context(patch.object(nightly, "check", side_effect=[
                SimpleNamespace(stdout=f"agy {nightly.PIN}\n".encode()), None,
                SimpleNamespace(stdout=f"{nightly.TEST}: test\n".encode()),
            ]))
            assert nightly.prepare(SHA, state) == 0
            assert capture.getvalue() == "Official manifest unavailable; keeping locked agy.\n"
            assert output.read_text() == "ready=true\n" and state.read_text() == str(binary)

    def failed_check(command, **kwargs):
        try:
            nightly.check(command, **kwargs)
        except nightly.CheckFailure as exc:
            assert secret not in nightly.render(exc.diagnostic)
            return exc.diagnostic
        raise AssertionError("fixture command unexpectedly succeeded")

    # Unknown stderr and argv stay redacted even with no configured secret.
    unknown = failed_check([
        sys.executable, "-c", "import sys; sys.stderr.write('\\x1b[31m\\n' + sys.argv[1]); sys.exit(7)",
        *([secret] * nightly.MAX_REPORTED_ARGS),
    ])
    assert unknown == {
        "kind": "command_exit", "returncode": 7, "argv": ["[redacted]"] * nightly.MAX_REPORTED_ARGS,
        "stderr_summary": "unrecognized_redacted", "stderr_truncated": False,
    }
    tail = failed_check([
        sys.executable, "-c",
        "import sys; sys.stderr.write('x' * int(sys.argv[1]) + '\\nPermission denied'); sys.exit(7)",
        str(nightly.STDERR_SAMPLE_BYTES + 1),
    ])
    assert tail["stderr_summary"] == "permission_denied" and tail["stderr_truncated"] is True
    missing_command = failed_check([directory / secret])
    assert missing_command == {
        "kind": "command_start", "errno": errno.ENOENT, "argv": ["[redacted]"],
        "stderr_summary": None, "stderr_truncated": False,
    }
    timed_out = failed_check([sys.executable, "-c", "import time; time.sleep(10)"], timeout=0.1)
    assert timed_out == {
        "kind": "command_timeout", "argv": ["[redacted]"] * 3,
        "stderr_summary": None, "stderr_truncated": False,
    }
    return install_failure, isolation_failure, missing_path


def installation_contract(directory):
    install = Path("/usr/lib/holon-acp-nightly")
    assert nightly.INSTALL == install, "install under the protected /usr/lib parent chain"
    assert nightly.isolation_paths() == (
        install, Path("/usr/lib"), Path("/usr"), Path("/"),
        install / "agy", install / "antigravity",
    )
    env = nightly.clean_env(directory)
    assert env["PATH"] == f"{install}:{nightly.SYSTEM_PATH}"

    # Stage test doubles outside the system directories. Exercise both the
    # explicit prepare path and the PATH lookup used by the ACP probe.
    staged = directory / "staged install"
    staged.mkdir()
    launcher = staged / "agy"
    launcher.write_bytes((ROOT / "scripts/acp_nightly_agy.sh").read_bytes())
    target = staged / "antigravity"
    target.write_text('#!/bin/sh\nprintf "%s\\n" "$AGY_CLI_DISABLE_AUTO_UPDATE" "$@"\n')
    for executable in (launcher, target):
        executable.chmod(0o555)
    env["PATH"] = f"{staged}:{nightly.SYSTEM_PATH}"
    for command in (str(launcher), "agy"):
        result = subprocess.run(
            [*nightly.NO_PRIVS, command, "--version", "argument with spaces"],
            env=env, cwd=directory, check=True, capture_output=True, timeout=5,
        )
        assert result.stdout == b"1\n--version\nargument with spaces\n"


def exercise(directory):
    installation_contract(directory)
    print("protected install path and no-new-privs launcher: OK")
    assert entrypoint("gate", directory) == (0, "", "scheduled=true\n")
    for broader_scope in ("true", ""):
        status, stdout, output = entrypoint(
            "gate", directory, ACP_NIGHTLY_HAS_BROAD_CREDENTIAL=broader_scope,
        )
        denied = json.loads(stdout)
        assert (status, output, denied["stage"], denied["verdict"], denied["model_calls"]) == (
            1, "", "credential_scope", "FAIL", 0,
        )
    print("broader-scope credential or missing scope check: FAIL; model_calls=0")
    status, stdout, output = entrypoint("credential", directory)
    skip = json.loads(stdout)
    assert (status, output, skip["verdict"], skip["model_calls"], skip["resume_ok"]) == (
        0, "present=false\n", "SKIPPED_NO_CREDENTIAL", 0, None,
    )
    assert entrypoint("credential", directory, ACP_NIGHTLY_HAS_CREDENTIAL="true") == (
        0, "", "present=true\n",
    )
    print("missing credential:", nightly.render(skip))
    for k, v in (("GITHUB_EVENT_NAME", "workflow_dispatch"), ("GITHUB_RUN_ATTEMPT", "2"),
                 ("GITHUB_REF", "refs/heads/other"), ("GITHUB_REPOSITORY", "fork/holon")):
        status, stdout, output = entrypoint("gate", directory, **{k: v})
        denied = json.loads(stdout)
        assert (status, output, denied["verdict"], denied["model_calls"]) == (1, "", "FAIL", 0)
        assert entrypoint("probe", directory, **{k: v}) == (status, stdout, output)
    print("manual, rerun, non-main, fork: FAIL; model_calls=0")
    assert nightly.integrity_failure(SHA, FIXTURE, EXPECTED_SHA512) is None
    print("fixture SHA-512: match")
    bad = tampered_summary(directory)
    assert bad and bad["verdict"] == "FAIL" and bad["model_calls"] == 0
    print("tampered SHA-512:", nightly.render(bad))

    evidence = json.loads(FIXTURE.read_bytes())
    prefix = f"test {nightly.TEST} ... ".encode()
    line = prefix + nightly.render(evidence).encode()
    good = nightly.probe_summary(SHA, line + TEST_OK, 0)
    assert good["verdict"] == "PASS" and good["resume_ok"] is True and good["cleanup_ok"] is True
    print("fixture probe PASS:", nightly.render(good))
    for raw in (line + TEST_ZERO, TEST_OK, line + b"\n" + line + TEST_OK):
        assert nightly.probe_summary(SHA, raw, 0)["verdict"] == "FAIL"
    evidence.update(verdict="BLOCKED", reason="ACP explicitly requires authentication",
                    stage="first_turn", resume_ok=None)
    auth = nightly.probe_summary(SHA, nightly.render(evidence).encode(), 101)
    assert auth["stage"] == "authentication" and auth["verdict"] == "FAIL"
    print("fixture authentication failure:", nightly.render(auth))
    safe = nightly.render(good) + nightly.render(auth)
    failures = prepare_failures(directory)
    assert "FIXTURE_" not in safe and set(good) == set(skip) == set(auth)
    assert all(set(failure) == set(good) for failure in (*failures, bad))
    assert all(summary["failure"] is None for summary in (good, skip, auth, bad))
    print("missing, duplicate or zero-test report: FAIL; summary redaction: OK")
    print("prepare installation and isolation failure diagnostics: OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        if sys.argv[1:] == ["--tamper-only"]:
            # Manual Actions diagnostic deliberately fails, without a model call.
            sha = os.environ.get("GITHUB_SHA", SHA)
            summary = tampered_summary(Path(work), sha)
            sys.exit(nightly.finish(summary or nightly.report(sha, "fixture", model_calls=0)))
        if sys.argv[1:]:
            sys.exit(2)
        exercise(Path(work))
