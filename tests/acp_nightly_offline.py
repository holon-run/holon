#!/usr/bin/env python3
"""Exercise the same entry points with local fixtures, without keys or network."""

from contextlib import ExitStack, contextmanager, redirect_stderr, redirect_stdout
import errno
import hashlib
from io import StringIO
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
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


def entrypoint(command, directory, *, stdin=None, **overrides):
    destination = directory / "outputs"
    destination.write_text("")
    env = {
        "PATH": "", "HOME": str(directory), "RUNNER_TEMP": str(directory),
        "GITHUB_SHA": SHA, "GITHUB_REPOSITORY": "holon-run/holon", "GITHUB_REF": "refs/heads/main",
        "GITHUB_EVENT_NAME": "schedule", "GITHUB_RUN_ATTEMPT": "1",
        "GITHUB_OUTPUT": str(destination), "ACP_NIGHTLY_HAS_BROAD_CREDENTIAL": "false", **overrides,
    }
    proc = subprocess.run([sys.executable, "-B", str(ROOT / "scripts/acp_nightly.py"), command],
                          env=env, input=stdin, capture_output=True, text=True, timeout=10)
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
    package = directory / "fixture.tar.gz"
    with tarfile.open(package, "w:gz") as archive:
        archive.add(binary, arcname="antigravity")
    digest = hashlib.sha512(package.read_bytes()).hexdigest()
    summary_file = directory / "step-summary"
    output = directory / "prepare-output"
    secret = "FAKE_NIGHTLY_SECRET_UNREDACTED"

    def offline_curl(url, dest, timeout, deadline):
        assert 0 < timeout <= 120 and deadline > time.monotonic()
        if url == nightly.MANIFEST:
            raise OSError("manifest unavailable")
        assert url == nightly.PACKAGE
        dest.write_bytes(package.read_bytes())

    def failed_prepare(command="install", work=None):
        summary_file.write_text("")
        with redirect_stdout(StringIO()) as stdout, redirect_stderr(StringIO()) as stderr:
            assert nightly.prepare(SHA, command, work) == 1
        line = stdout.getvalue()
        assert line.count("\n") == 1 and len(line.encode()) < 2048
        summary = summary_file.read_text()
        assert line in summary and secret not in line + summary + stderr.getvalue()
        assert not output.exists()
        if work:
            assert not (work / "test").exists()
        result = json.loads(line)
        assert (result["verdict"], result["model_calls"]) == ("FAIL", 0)
        return result

    with ExitStack() as fixtures:
        fixtures.enter_context(patch.dict(os.environ, {
            "PATH": str(fakebin), "HOME": str(directory), "RUNNER_TEMP": str(directory),
            "GEMINI_API_KEY": secret,
            "GITHUB_STEP_SUMMARY": str(summary_file), "GITHUB_OUTPUT": str(output),
        }, clear=True))
        fixtures.enter_context(patch.multiple(
            nightly.platform, system=lambda: "Linux", machine=lambda: "x86_64", libc_ver=lambda: ("glibc", ""),
        ))
        fixtures.enter_context(patch.object(nightly, "curl", side_effect=offline_curl))
        with patch.object(nightly, "SHA512", "0" * 128):
            rejected = failed_prepare("download")
            assert rejected["stage"] == "sha512" and rejected["failure"] == {"kind": "checksum_mismatch"}
        with patch.object(nightly, "SHA512", digest), redirect_stdout(StringIO()) as stdout, \
                redirect_stderr(StringIO()) as stderr:
            start = time.monotonic()
            assert nightly.prepare(SHA, "download") == 0
        assert not stdout.getvalue()
        assert stderr.getvalue() == "Official manifest unavailable; keeping locked agy.\n"
        work = Path(output.read_text().strip().removeprefix("directory="))
        assert work.parent == directory and work.stat().st_mode & 0o777 == 0o700
        deadline = float((work / "deadline").read_text())
        assert start + 2700 <= deadline <= time.monotonic() + 2700
        output.unlink()

        install_failure = failed_prepare(work=work)
        assert install_failure["stage"] == "update_isolation"
        assert install_failure["failure"] == {
            "kind": "command_exit", "returncode": 23,
            "argv": ["sudo", "-n", "mkdir", "--", str(nightly.INSTALL)],
            "stderr_summary": "file_exists", "stderr_truncated": True,
        }

        install_commands = ["mkdir", "chmod", "install", "mv"]
        for index, name in enumerate(install_commands):
            calls = []

            def expired(command, *, timeout, **_kwargs):
                assert command[:2] == ["sudo", "-n"] and timeout == 30
                calls.append(command[2])
                if command[2] == name:
                    raise subprocess.TimeoutExpired(command, timeout)

            with patch.object(nightly.subprocess, "run", side_effect=expired):
                timeout_result = failed_prepare(work=work)
            assert calls == install_commands[:index + 1]
            assert timeout_result["stage"] == "update_isolation"
            assert timeout_result["failure"] == {"kind": "command_timeout", "command": name}

        with patch.object(nightly, "compiled_test") as build:
            assert failed_prepare("build", work)["stage"] == "prepare_state"
            build.assert_not_called()

        with patch.object(nightly, "stage_install"):
            with patch.object(nightly.os, "getuid", return_value=1000), \
                    patch.object(Path, "stat", return_value=SimpleNamespace(st_uid=0)), \
                    patch.object(nightly.os, "access", side_effect=lambda path, _: path == nightly.INSTALL.parent):
                problem = nightly.isolation_problem()
                assert problem == ("writable_by_runner", str(nightly.INSTALL.parent))
                assert not nightly.installed()
            with patch.object(nightly, "isolation_problem", return_value=problem):
                isolation_failure = failed_prepare(work=work)
                assert isolation_failure["stage"] == "update_isolation"
                assert isolation_failure["failure"] == {
                    "kind": "isolation_assertion", "reason": "writable_by_runner", "path": str(nightly.INSTALL.parent),
                }

        with patch.object(nightly, "stage_install"), patch.object(
            nightly, "isolation_problem", side_effect=FileNotFoundError(errno.ENOENT, secret, str(nightly.INSTALL / "agy")),
        ):
            missing_path = failed_prepare(work=work)
            assert missing_path["failure"] == {
                "kind": "isolation_assertion", "reason": "path_check_failed",
                "path": str(nightly.INSTALL / "agy"), "errno": errno.ENOENT,
            }

        # A non-command exception must never interpolate the underlying message.
        with patch.object(nightly, "stage_install", side_effect=ValueError(secret)):
            assert failed_prepare(work=work)["failure"] == {"kind": "prepare_error"}

        with patch.object(nightly, "stage_install"), patch.object(nightly, "isolation_problem", return_value=None), \
                patch.object(nightly, "check", return_value=SimpleNamespace(stdout=f"agy {nightly.PIN}\n".encode())):
            assert nightly.prepare(SHA, "install", work) == 0
        assert not output.exists()

        # Charge a simulated pause between steps against the original deadline.
        with patch.object(nightly.time, "monotonic", return_value=deadline - 42), \
                patch.object(nightly, "check") as check, \
                patch.object(nightly, "cache_key", return_value="acp-nightly-rust-deps-v1-test") as cache_key:
            assert nightly.prepare(SHA, "toolchain", work) == 0
            assert check.call_args.kwargs["timeout"] == 42
            cache_key.assert_called_once_with(deadline)
        assert output.read_text() == "cache_key=acp-nightly-rust-deps-v1-test\n"
        output.unlink()
        with patch.object(nightly.time, "monotonic", return_value=deadline + 1), \
                patch.object(nightly, "check") as check, patch.object(nightly, "cache_key") as cache_key:
            assert failed_prepare("toolchain", work)["failure"] == {"kind": "prepare_timeout"}
            check.assert_not_called()
            cache_key.assert_not_called()
        assert float((work / "deadline").read_text()) == deadline

        expected = f"{nightly.TEST}: test\n".encode()
        # No restore step output: the build stays cold and never saves.
        with patch.object(nightly, "compiled_test", return_value=binary) as build, \
                patch.object(nightly, "cache_restore", return_value=None) as restore, \
                patch.object(nightly, "cache_prepare_save", return_value=(binary, None)) as save, \
                redirect_stderr(StringIO()) as stderr:
            for listing in (b"0 tests, 0 benchmarks\n", expected + expected, expected + b"other: test\n"):
                with patch.object(nightly, "check", return_value=SimpleNamespace(stdout=listing)) as check:
                    bad = failed_prepare("build", work)
                    assert bad["stage"] == "test_discovery" and bad["failure"] == {"kind": "test_count_mismatch"}
                    assert bad["agy_actual"] == nightly.PIN
                    assert check.call_args.args[0][-3:] == ["--list", "--exact", nightly.TEST]
                save.assert_not_called()
            with patch.object(nightly, "check", side_effect=nightly.CheckFailure({"kind": "command_exit"})):
                assert failed_prepare("build", work)["stage"] == "test_discovery"
            save.assert_not_called()
            with patch.object(nightly, "check", return_value=SimpleNamespace(stdout=expected)):
                assert nightly.prepare(SHA, "build", work) == 0
            build.assert_called_with(deadline)
            assert restore.call_args.args[1] is None and save.call_args.args[1] is binary
        assert output.read_text() == "ready=true\n" and (work / "test").read_text() == str(binary)
        assert secret not in stderr.getvalue()
        cache_lines = [line.removeprefix("acp-nightly cache restore ") for line in stderr.getvalue().splitlines()]
        # Failed prepares keep their own stderr; the one success shows a cold restore.
        assert len(cache_lines) == 1 and all(line.startswith("{") for line in cache_lines)
        restored = json.loads(cache_lines[-1])
        assert type(restored.pop("elapsed_ms")) is int and restored == {
            "key": None, "hit": False, "files": None, "bytes": None,
        }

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


def build_contract(directory):
    fakebin = directory / "bin"
    cargo = fakebin / "cargo"
    marker = "RAW_CARGO_SENTINEL"
    binary = directory / f"{marker}-libtest"
    artifact = json.dumps({
        "reason": "compiler-artifact", "manifest_path": str(nightly.CRATE / "Cargo.toml"),
        "target": {"kind": ["lib"]}, "profile": {"test": True}, "executable": str(binary),
    })
    irrelevant = json.dumps({"reason": "compiler-artifact", "manifest_path": marker})
    assert nightly.HEARTBEAT_SECONDS == 60 and nightly.BUILD_SECONDS == 2400
    interval = 0.1

    def fake_cargo(body):
        cargo.write_text(f"#!{sys.executable}\nimport os, sys, time\n{body}")
        cargo.chmod(0o700)

    def run(*, expected_failure=None, budget=3):
        with patch.dict(os.environ, {"PATH": str(fakebin), "HOME": str(directory)}, clear=True), \
                patch.object(nightly, "HEARTBEAT_SECONDS", interval), \
                redirect_stdout(StringIO()) as stdout, redirect_stderr(StringIO()) as stderr:
            if expected_failure:
                try:
                    nightly.compiled_test(time.monotonic() + budget)
                except nightly.CheckFailure as exc:
                    assert exc.diagnostic["kind"] == expected_failure
                    assert marker not in nightly.render(exc.diagnostic)
                else:
                    raise AssertionError("fixture build should fail")
            else:
                assert nightly.compiled_test(time.monotonic() + budget) == binary
        assert not stdout.getvalue() and marker not in stderr.getvalue()
        observed = []
        for line in stderr.getvalue().splitlines():
            match = re.fullmatch(r"acp-nightly build (start|heartbeat|end) (.+)", line)
            assert match
            numerics = json.loads(match[2])
            assert {"elapsed_ms", "artifacts"} <= numerics.keys() <= {
                "elapsed_ms", "artifacts", "free_disk_bytes", "available_memory_bytes",
            }
            assert all(type(v) is int and v >= 0 for v in numerics.values())
            observed.append((match[1], numerics["elapsed_ms"], numerics["artifacts"]))
        assert observed[0][0] == "start" and observed[0][2] == 0 and observed[-1][0] == "end"
        assert all(event == "heartbeat" for event, _, _ in observed[1:-1])
        heartbeats = [ms for _, ms, _ in observed[1:-1]]
        assert all(after - before >= int(interval * 1000)
                   for before, after in zip([0, *heartbeats], heartbeats))
        return observed

    # No output until completion; neither a parseable record nor a newline
    # needs to arrive to get periodic heartbeat evidence.
    fake_cargo(f"time.sleep(0.35)\nprint({artifact!r}, flush=True)\n")
    silent = run()
    assert len(silent) >= 4 and all(count == 0 for _, _, count in silent[:-1])
    assert silent[-1][2] == 1

    # Raw stdout/stderr and dynamic paths must remain private. Simulate an
    # oversized line and an artifact split across separate pipe writes.
    mid = len(artifact) // 2
    fake_cargo(
        f"print({marker!r}, file=sys.stderr, flush=True)\n"
        f"print({marker!r} * {nightly.MAX_CARGO_RECORD // len(marker) + 2}, flush=True)\n"
        f"print({irrelevant!r}, flush=True)\n"
        f"print({artifact[:mid]!r}, end='', flush=True)\n"
        f"time.sleep(0.35)\nprint({artifact[mid:]!r}, flush=True)\n"
    )
    noisy = run()
    assert any(count == 1 for _, _, count in noisy[1:-1])
    assert noisy[-1][2] == 2

    for records in ((irrelevant,), (artifact, artifact)):
        fake_cargo("".join(f"print({record!r})\n" for record in records))
        run(expected_failure="libtest_count_mismatch")
    fake_cargo(f"print({marker!r}, file=sys.stderr)\nsys.exit(1)\n")
    run(expected_failure="command_exit")
    fake_cargo("os.close(1)\ntime.sleep(3)\n")
    with patch.object(nightly, "BUILD_SECONDS", 0.25):
        stopped = run(expected_failure="command_timeout")
        assert stopped[1][0] == "heartbeat"
    run(expected_failure="command_timeout", budget=0.25)


def cache_contract(directory):
    home, root, scratch = directory / "home", directory / "root", directory / "scratch"
    for path in (home, root, scratch):
        path.mkdir(parents=True)
    lock = root / "Cargo.lock"
    lock.write_bytes(b"fixture lock")
    toolchain = b"rustc 1.91.0 (fde5832f5 2025-11-26)\nbinary: rustc\ncommit-hash: fde5832f5e9a1a4d1a5f3c8a2b6d4e0f1a2b3c4d\ncommit-date: 2025-11-26\nhost: x86_64-unknown-linux-gnu\nrelease: 1.91.0\nLLVM version: 20.1.8\n"
    sha = hashlib.sha256(b"fixture lock").hexdigest()[:16]
    with patch.object(nightly, "ROOT", root), \
            patch.object(nightly, "check", return_value=SimpleNamespace(stdout=toolchain)), \
            patch.dict(os.environ, {"CARGO_PROFILE_TEST_DEBUG": "0", "CARGO_INCREMENTAL": "0"}, clear=True):
        key = nightly.cache_key(time.monotonic() + 60)
        assert key == (f"acp-nightly-rust-deps-v1-x86_64-unknown-linux-gnu-rustc1.91.0-fde5832f5e9a-lock{sha}"
                       "-testdebug0-incremental0-config"
                       + hashlib.sha256(nightly.render(sorted([
                           ("CARGO_PROFILE_TEST_DEBUG", "0")])).encode()).hexdigest()[:16])
        assert re.fullmatch(r"[\w.-]+", key) and len(key) < 512
        for name, value in (("CARGO_PROFILE_TEST_DEBUG", "2"), ("RUSTFLAGS", "-C target-cpu=native")):
            with patch.dict(os.environ, {name: value}):
                assert nightly.cache_key(time.monotonic() + 60) != key
        with patch.dict(os.environ, {"CARGO_INCREMENTAL": "yes; rm -rf /"}):
            with raises(ValueError):
                nightly.cache_key(time.monotonic() + 60)
        with patch.object(nightly, "check", return_value=SimpleNamespace(stdout=b"rustc 1.91.0\n")):
            with raises(ValueError):
                nightly.cache_key(time.monotonic() + 60)
        with patch.object(nightly, "check", side_effect=nightly.CheckFailure({"kind": "command_exit"})):
            with raises(nightly.CheckFailure):
                nightly.cache_key(time.monotonic() + 60)
    with patch.object(nightly, "ROOT", directory / "no-lock"), \
            patch.object(nightly, "check", return_value=SimpleNamespace(stdout=toolchain)):
        with raises(OSError):  # no lock file
            nightly.cache_key(time.monotonic() + 60)
    assert nightly.public_argv(["cargo", "metadata", "--locked", "--offline", "secret"]) == [
        "cargo", "metadata", "--locked", "--offline", "[redacted]"]
    assert nightly.public_argv(["cargo", "metadata", "--format-version", "1", "--manifest-path",
                                str(nightly.CRATE / "Cargo.toml")])[-2:] == ["--manifest-path", "crates/holon-runtime/Cargo.toml"]
    assert nightly.public_argv(["rustc", "-vV", str(ROOT / "Cargo.lock")]) == ["rustc", "-vV", "Cargo.lock"]

    saved_manifest = []

    def layout():
        debug = root / "target/debug"
        for name in ("deps", "build/holon-runtime-0123456789abcdef", "build/serde-0123456789abcdef",
                     ".fingerprint/holon-runtime-0123456789abcdef", ".fingerprint/serde-0123456789abcdef",
                     "incremental"):
            (debug / name).mkdir(parents=True, exist_ok=True)
        files = {
            debug / "deps/libserde-0123456789abcdef.rlib": b"third-party dependency",
            debug / "deps/libholon_runtime-0123456789abcdef.rlib": b"workspace library",
            debug / "deps/holon_runtime-0123456789abcdef": b"#!discovered test executable",
            debug / "deps/holon_runtime-0123456789abcdef.d": b"/workspace/crates/holon-runtime/src/lib.rs",
            debug / "build/holon-runtime-0123456789abcdef/out/output": b"workspace build script",
            debug / "build/serde-0123456789abcdef/out/output": b"dependency build script",
            debug / ".fingerprint/holon-runtime-0123456789abcdef/dep-lib-holon_runtime": b"{}",
            debug / ".fingerprint/serde-0123456789abcdef/dep-lib-serde": b"{}",
            debug / "incremental/scratch": b"never cached",
            home / ".cargo/registry/cache/index.crates.io-6f17d22bba15001f/serde-1.0.0.crate": b"crate",
            home / ".cargo/git/checkouts/repo-0123456789abcdef/0123456/src/lib.rs": b"git dependency",
        }
        for path, content in files.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        test = debug / "deps/holon_runtime-0123456789abcdef"
        test.chmod(0o700)
        if saved_manifest:
            (root / nightly.CACHE_MANIFEST).write_text(saved_manifest[0])
        return files, test

    files, test = layout()
    with patch.object(nightly, "local_packages", return_value=["holon-runtime"]) as members:
        test_path, saved = nightly.cache_prepare_save(key, test, scratch, root, home)
    members.assert_called_once_with(root)
    assert test_path == scratch / test.name
    assert test_path.read_bytes() == b"#!discovered test executable" and test_path.stat().st_mode & 0o700
    assert (saved["pruned"], saved["method"]) == (5, "link") and saved["elapsed_ms"] >= 0
    manifest = json.loads((root / nightly.CACHE_MANIFEST).read_text())
    cached = {(prefix, relative) for prefix, relative, _ in manifest["files"]}
    assert sorted(cached) == sorted([
        ("root", "target/debug/deps/libserde-0123456789abcdef.rlib"),
        ("root", "target/debug/build/serde-0123456789abcdef/out/output"),
        ("root", "target/debug/.fingerprint/serde-0123456789abcdef/dep-lib-serde"),
        ("home", ".cargo/registry/cache/index.crates.io-6f17d22bba15001f/serde-1.0.0.crate"),
        ("home", ".cargo/git/checkouts/repo-0123456789abcdef/0123456/src/lib.rs"),
    ])
    assert not test.exists()
    assert manifest["key"] == key and manifest["bytes"] == sum(
        len(content) for content in (b"third-party dependency", b"dependency build script", b"{}", b"crate", b"git dependency"))
    assert set(manifest) == {"key", "files", "bytes"}
    saved_manifest.append((root / nightly.CACHE_MANIFEST).read_text())
    evidence = json.loads(nightly.render(saved))
    assert set(evidence) == {"method", "pruned", "files", "bytes", "elapsed_ms"} and evidence["files"] == 5
    for _, relative, size in manifest["files"]:
        assert ".." not in Path(relative).parts and type(size) is int and size > 0

    # The save action archives the staged directory and nothing else: exactly
    # the listed files and the manifest, each at its place in the area.
    area = root / nightly.CACHE_RESTORE_DIR
    staged = {Path(current) / name for current, _, names in os.walk(area) for name in names}
    assert staged == {area / "acp-nightly-cache.json"} | {
        nightly.cache_staged(prefix, relative, area) for prefix, relative, _ in manifest["files"]}
    assert (area / "acp-nightly-cache.json").read_text() == saved_manifest[0]
    assert not (root / nightly.CACHE_RESTORE_DIR / "deps/holon_runtime-0123456789abcdef").exists()
    # Archiving that directory as the action does and extracting it into a
    # clean checkout puts every entry back in the area; the restore then
    # republishes exactly the saved files into the build's view.
    for path in files:
        path.unlink(missing_ok=True)
    shutil.rmtree(root / "target/debug/incremental")
    archive = scratch / "cache.tar"
    with tarfile.open(archive, "w") as bundle:
        bundle.add(area, arcname=nightly.CACHE_RESTORE_DIR)
    shutil.rmtree(area)
    with tarfile.open(archive) as bundle:
        bundle.extractall(root)
    assert {Path(current) / name for current, _, names in os.walk(area) for name in names} == staged
    assert nightly.cache_restore(key, "true", str(area), root, home) == (5, manifest["bytes"])
    assert not area.exists()
    restored = {nightly.cache_base(prefix, root, home) / relative for prefix, relative, _ in manifest["files"]}
    for path, content in files.items():
        assert (path.read_bytes() if path in restored else not path.exists()) == (content if path in restored else True)

    # The build only sees an exact, complete restore, linked in from the area
    # the restore action extracts into. Anything else stays a cold checkout.
    area = root / nightly.CACHE_RESTORE_DIR
    serde = "deps/libserde-0123456789abcdef.rlib"
    crate = "registry/cache/index.crates.io-6f17d22bba15001f/serde-1.0.0.crate"
    staged = {("root", "target/debug/" + serde): serde,
              ("root", "target/debug/build/serde-0123456789abcdef/out/output"): "build/serde-0123456789abcdef/out/output",
              ("root", "target/debug/.fingerprint/serde-0123456789abcdef/dep-lib-serde"): ".fingerprint/serde-0123456789abcdef/dep-lib-serde",
              ("home", ".cargo/" + crate): crate,
              ("home", ".cargo/git/checkouts/repo-0123456789abcdef/0123456/src/lib.rs"): "git/checkouts/repo-0123456789abcdef/0123456/src/lib.rs"}

    def visible():
        # Everything cargo could read: third-party artifacts, registry and git.
        return {f"{label}/{path.relative_to(base)}": path.read_bytes()
                for label, base in (("root", root / "target/debug"), ("home", home / ".cargo"))
                if base.exists() for path in base.rglob("*") if path.is_file()}

    def cold():
        shutil.rmtree(root / "target", ignore_errors=True)
        shutil.rmtree(home / ".cargo", ignore_errors=True)
        (root / "target/debug/incremental").mkdir(parents=True)
        (root / "target/debug/incremental/scratch").write_bytes(b"never cached")
        (home / ".cargo/bin").mkdir(parents=True)
        (home / ".cargo/bin/cargo").write_bytes(b"runner image cargo")
        (home / ".cargo" / crate).parent.mkdir(parents=True)
        (home / ".cargo" / crate).write_bytes(b"runner image crate")
        assert not area.exists()

    def extracted(text=saved_manifest[0]):
        manifest = json.loads(text)
        for entry, relative in staged.items():
            content = files[root.joinpath(*entry[1].split("/"))] if entry[0] == "root" else files[home.joinpath(*entry[1].split("/"))]
            (area / relative).parent.mkdir(parents=True, exist_ok=True)
            (area / relative).write_bytes(content)
        (area / nightly.CACHE_MANIFEST.split("/")[1]).write_text(text)
        return manifest

    sentinels = {"root/incremental/scratch": b"never cached", "home/bin/cargo": b"runner image cargo",
                 "home/" + crate: b"runner image crate"}
    hot = {**sentinels, "root/" + serde: b"third-party dependency",
           "root/build/serde-0123456789abcdef/out/output": b"dependency build script",
           "root/.fingerprint/serde-0123456789abcdef/dep-lib-serde": b"{}",
           "home/" + crate: b"crate", "home/git/checkouts/repo-0123456789abcdef/0123456/src/lib.rs": b"git dependency"}
    third_party = set(hot) - set(sentinels)

    def restore(hit="true", restore_key=key, staging=str(area)):
        return nightly.cache_restore(restore_key, hit, staging, root, home)

    # A normal empty miss and an unavailable cache service leave the checkout alone.
    for hit in ("", "false", None):
        cold()
        assert restore(hit) is None and visible() == sentinels and (root / "Cargo.lock").read_bytes() == b"fixture lock"
    # Files the action extracted without reporting a hit are never linked in.
    cold()
    extracted()
    assert restore("") is None and visible() == sentinels

    # A complete hot hit is the only case the build can see third-party content.
    cold()
    (root / "target/debug" / serde).parent.mkdir(parents=True)
    (root / "target/debug" / serde).write_bytes(b"stale artifact from the image")
    manifest = extracted()
    assert restore() == (5, manifest["bytes"]) and visible() == hot and not area.exists()

    # Interrupted or foreign restores: no third-party artifact, registry or git
    # file reaches the build, and the restore area is discarded.
    partial = {
        "missing artifact": lambda: (area / serde).unlink(),
        "truncated artifact": lambda: (area / serde).write_bytes(b"truncated"),
        "larger artifact": lambda: (area / serde).write_bytes(b"third-party dependency plus"),
        "missing crate": lambda: (area / crate).unlink(),
        "missing git source": lambda: (area / staged[("home", ".cargo/git/checkouts/repo-0123456789abcdef/0123456/src/lib.rs")]).unlink(),
        "unlisted leftover": lambda: (area / "deps/librogue-0123456789abcdef.rlib").write_bytes(b"unverified"),
        "symlinked entry": lambda: ((area / serde).unlink(), (area / serde).symlink_to(root / "Cargo.lock")),
        "missing manifest": lambda: (area / "acp-nightly-cache.json").unlink(),
        "symlinked manifest": lambda: ((area / "acp-nightly-cache.json").unlink(), (area / "acp-nightly-cache.json").symlink_to(root / "Cargo.lock")),
        "malformed manifest": lambda: (area / "acp-nightly-cache.json").write_text("{"),
        "empty manifest": lambda: (area / "acp-nightly-cache.json").write_text(nightly.render({"key": key, "files": [], "bytes": 0})),
        "wrong key": lambda: (area / "acp-nightly-cache.json").write_text(nightly.render({"key": "acp-nightly-rust-deps-v1-other", "files": manifest["files"], "bytes": manifest["bytes"]})),
        "escaping entry": lambda: (area / "acp-nightly-cache.json").write_text(nightly.render({"key": key, "files": [["root", "target/debug/../Cargo.lock", 12], *manifest["files"]], "bytes": manifest["bytes"] + 12})),
    }
    for name, mutate in partial.items():
        cold()
        extracted()
        mutate()
        assert restore() is None, name
        assert visible() == sentinels and not area.exists() and (root / "Cargo.lock").read_bytes() == b"fixture lock", name
    cold()
    (area / serde).parent.mkdir(parents=True)
    (area / serde).write_bytes(b"third-party dependency")
    assert restore() is None and visible() == sentinels and not area.exists()

    # Isolation that cannot be confirmed fails explicitly and deletes nothing.
    cold()
    extracted()
    (root / "target/debug/deps").mkdir(parents=True)
    (root / "target/debug/deps/unknown").write_bytes(b"unverified content in the build's view")
    before = visible()
    for staging in ("", str(root), str(root / "target/debug"), None):
        try:
            restore(staging=staging)
        except nightly.CheckFailure as exc:
            assert exc.diagnostic == {"kind": "cache_restore_unisolated"}
        else:
            raise AssertionError("expected an isolation failure")
        assert visible() == before and area.exists()
    # A failed publication is neither clean nor complete.
    cold()
    extracted()
    with patch.object(nightly, "cache_link", side_effect=OSError(errno.ENOSPC, "no space", str(root))):
        try:
            restore()
        except nightly.CheckFailure as exc:
            assert exc.diagnostic == {"kind": "cache_restore_failed", "errno": errno.ENOSPC}
        else:
            raise AssertionError("expected a restore failure")
    # A cross-device restore area falls back to a copy.
    cold()
    extracted()
    with patch.object(nightly.os, "link", side_effect=OSError(errno.EXDEV, "cross-device", str(area))), \
            redirect_stderr(StringIO()):
        assert restore() == (5, manifest["bytes"]) and visible() == hot
    cold()

    # Cache problems keep the discovered test and never produce a verdict.
    for failure in (nightly.CheckFailure({"kind": "command_exit", "returncode": 101}),
                    OSError(errno.ENOSPC, secret_marker := "CACHE_FIXTURE_SECRET", str(root))):
        files, test = layout()
        with patch.object(nightly, "local_packages", side_effect=failure), redirect_stderr(StringIO()) as stderr:
            test_path, saved = nightly.cache_prepare_save(key, test, scratch, root, home)
        assert saved is None and test_path == scratch / test.name and test_path.exists()
        assert secret_marker not in stderr.getvalue()
        assert stderr.getvalue().startswith("acp-nightly cache prepare-failed ")
    assert nightly.cache_prepare_save("", test, scratch, root, home) == (test, None)


    # A verified exact hit keeps the cold-build path off and saves nothing new
    # in the workflow; the smoke always runs the held copy, hit or miss.
    work = directory / "work"
    work.mkdir()
    (work / "deadline").write_text(str(time.monotonic() + 600))
    (work / "version").write_text(nightly.PIN)
    output = directory / "cache-output"
    held = scratch / "held"
    held.write_bytes(b"#!discovered test executable")
    unisolated = str(directory / "elsewhere")
    restore_dir = str(root / nightly.CACHE_RESTORE_DIR)
    with patch.dict(os.environ, {
        "PATH": str(directory), "HOME": str(directory), "GITHUB_STEP_SUMMARY": str(directory / "summary"),
        "GITHUB_OUTPUT": str(output), "ACP_NIGHTLY_CACHE_KEY": key, nightly.CACHE_DIR_ENV: restore_dir,
    }, clear=True):
        # (restore output, cache state, save outcome, expects a save step)
        for hit, restored, outcome, expected in (
            ("true", (5, 100), {"method": "link"}, True), ("true", None, {"method": "link"}, True),
            ("", None, None, False),
        ):
            output.write_text("")
            with patch.dict(os.environ, {"ACP_NIGHTLY_CACHE_HIT": hit}), \
                    patch.object(nightly, "compiled_test", return_value=held) as build, \
                    patch.object(nightly, "cache_restore", return_value=restored) as restore, \
                    patch.object(nightly, "cache_prepare_save", return_value=(held, outcome)) as save, \
                    patch.object(nightly, "check", return_value=SimpleNamespace(stdout=f"{nightly.TEST}: test\n".encode())), \
                    redirect_stderr(StringIO()) as stderr:
                assert nightly.prepare(SHA, "build", work) == 0
            build.assert_called_once()
            assert restore.call_args.args == (key, hit, restore_dir)
            assert save.call_args.args == (key, held, work)
            assert output.read_text() == ("cacheable=true\n" if expected else "") + "ready=true\n"
            assert (work / "test").read_text() == str(held)
            events = [line.split(" ", 3)[2:] for line in stderr.getvalue().splitlines()]
            assert [event for event, _ in events] == (["restore", "prepared"] if expected else ["restore"])
            assert json.loads(events[0][1]) == {
                "key": key, "hit": restored is not None, "files": 5 if restored else None,
                "bytes": 100 if restored else None, "elapsed_ms": json.loads(events[0][1])["elapsed_ms"],
            }

        # A restore whose isolation is unknown, a failed build and a failed
        # discovery never save and never leave a test for the smoke step.
        listed = f"{nightly.TEST}: test\n".encode()
        real_restore = nightly.cache_restore

    def restore_in(key_, hit_, staging_):
        return real_restore(key_, hit_, staging_, root, home)

    for label, hit, cache_dir, built, found, kind in (
            ("unisolated", "true", unisolated, held, listed, "cache_restore_unisolated"),
            ("no restore directory", "true", "", held, listed, "cache_restore_unisolated"),
            ("build failure", "true", restore_dir, nightly.CheckFailure({"kind": "command_exit"}), listed, "command_exit"),
            ("discovery mismatch", "true", restore_dir, held, b"", "test_count_mismatch"),
        ):
            output.write_text("")
            (work / "test").unlink(missing_ok=True)
            with patch.object(nightly, "cache_restore", restore_in), patch.dict(os.environ, {"ACP_NIGHTLY_CACHE_HIT": hit, nightly.CACHE_DIR_ENV: cache_dir}), \
                    patch.object(nightly, "compiled_test", side_effect=built if isinstance(built, Exception) else None,
                                 return_value=built) as build, \
                    patch.object(nightly, "cache_prepare_save") as save, \
                    patch.object(nightly, "check", return_value=SimpleNamespace(stdout=found)), \
                    patch.object(nightly, "run_probe") as probe, redirect_stdout(StringIO()) as stdout, \
                    redirect_stderr(StringIO()):
                assert nightly.prepare(SHA, "build", work) == 1, label
            failure = json.loads(stdout.getvalue())
            assert (failure["failure"], failure["verdict"], failure["model_calls"]) == ({"kind": kind}, "FAIL", 0), (label, failure)
            save.assert_not_called() and probe.assert_not_called()
            assert output.read_text() == "" and not (work / "test").exists(), label
            assert build.call_count == (0 if kind == "cache_restore_unisolated" else 1), label
    assert not (directory / "summary").exists()

    # A cross-device scratch directory falls back to a copy, never a save.
    files, test = layout()
    cargo = directory / "bin/cargo"
    cargo.parent.mkdir()
    cargo.write_text(f"#!{sys.executable}\nimport json\nprint(json.dumps({{'packages': [{{'name': 'holon-runtime', 'source': None}}, {{'name': 'serde', 'source': 'registry'}}]}}))\n")
    cargo.chmod(0o700)
    with patch.dict(os.environ, {"PATH": str(cargo.parent)}):
        assert nightly.local_packages(root) == ["holon-runtime"]
        cargo.write_text(f"#!{sys.executable}\nimport json\nprint(json.dumps({{'packages': [{{'name': '../escape', 'source': None}}]}}))\n")
        with raises(ValueError):
            nightly.local_packages(root)
    cargo.write_text(f"#!{sys.executable}\nimport json\nprint(json.dumps({{'packages': [{{'name': 'holon-runtime', 'source': None}}, {{'name': 'serde', 'source': 'registry'}}]}}))\n")
    with patch.object(nightly.os, "link", side_effect=OSError(errno.EXDEV, "cross-device", str(test))), \
            patch.dict(os.environ, {"PATH": str(cargo.parent)}):
        test_path, saved = nightly.cache_prepare_save(key, test, scratch, root, home)
    assert saved["method"] == "copy" and test_path.read_bytes() == b"#!discovered test executable"
    cargo.unlink()  # no usable cargo: reported as a command failure, never a save
    with patch.dict(os.environ, {"PATH": str(cargo.parent)}), raises(nightly.CheckFailure):
        nightly.local_packages(root)


@contextmanager
def raises(exception):
    try:
        yield
    except exception:
        return
    raise AssertionError(f"expected {exception.__name__}")


def workflow_contract(directory):
    workflow = (ROOT / ".github/workflows/acp-nightly.yml").read_text()
    # #5555 retired the daily run: the manual dispatch is the only trigger left.
    triggers = workflow.split("\non:\n", 1)[1].split("\npermissions:", 1)[0]
    assert triggers.strip() == "workflow_dispatch:"
    gate, probe = re.split(r"^  (?:gate|probe):\n", workflow, flags=re.MULTILINE)[1:]
    assert "permissions:\n  contents: read\n" in workflow
    assert "github.repository == 'holon-run/holon' && github.ref == 'refs/heads/main'" in gate
    assert "github.event_name == 'schedule' && github.run_attempt == '1'" in gate
    assert "needs: gate" in probe and "timeout-minutes: 55" in probe
    assert "environment: acp-nightly" in probe and "environment:" not in gate
    assert ("if: github.event_name == 'schedule' && github.run_attempt == '1' "
            "&& needs.gate.outputs.scheduled == 'true'") in probe
    _, checkout, credential, *steps, smoke = probe.split("      - ")
    assert "persist-credentials: false" in checkout
    assert "id: credential" in credential and "acp_nightly.py credential" in credential
    names = [step.split("\n", 1)[0] for step in steps]
    assert names == [
        *(f"name: {name}" for name in nightly.PREPARE_STEPS[:3]),
        f"name: {nightly.CACHE_RESTORE_STEP}", f"name: {nightly.PREPARE_STEPS[3]}", f"name: {nightly.CACHE_SAVE_STEP}",
    ]
    download, install, toolchain, restore, build, save = steps
    for step, name, command in zip(
        (download, install, toolchain, build), nightly.PREPARE_STEPS, ("download", "install", "toolchain", "build"),
    ):
        assert step.startswith(f"name: {name}\n") and f"run: python3 scripts/acp_nightly.py {command}\n" in step
        assert "continue-on-error" not in step and "always()" not in step
        assert "timeout-minutes" not in step and "secret" not in step
    assert "id: download" in download and "if: steps.credential.outputs.present == 'true'" in download
    for step, step_id, condition in zip((install, toolchain, build), ("install", "toolchain", "build"), (
        "steps.download.outputs.directory != ''", "steps.install.outcome == 'success'",
        "steps.toolchain.outcome == 'success'",
    )):
        assert f"id: {step_id}\n" in step and f"if: {condition}\n" in step
        assert "ACP_NIGHTLY_PREPARE_DIR: ${{ steps.download.outputs.directory }}" in step
    action = f"actions/cache/{{}}@{nightly.CACHE_ACTION_SHA} # v4.3.0"
    staging = "".join(f"            {path}\n" for path in nightly.CACHE_RESTORE_PATHS)
    key = "          key: ${{ steps.toolchain.outputs.cache_key }}\n"
    assert ("if: steps.toolchain.outcome == 'success' && steps.toolchain.outputs.cache_key != ''\n"
            "        id: cache\n        continue-on-error: true\n"
            f"        uses: {action.format('restore')}\n        with:\n          path: |\n"
            + staging + key) in restore
    # Both actions use the same list: it selects the cache entry version and
    # is where the archive entries are stored and extracted, a directory no
    # build reads. Only the build step links a verified restore into the
    # checkout and the Cargo directories, or stages a verified save out of them.
    assert nightly.CACHE_RESTORE_PATHS == tuple(f"target/acp-nightly-restore/{name}" for name in (
        "registry", "git", "deps", "build", ".fingerprint", "acp-nightly-cache.json"))
    assert "target/debug" not in restore + save and "~/" not in restore + save
    assert f"\n          {nightly.CACHE_DIR_ENV}: ${{{{ github.workspace }}}}/{nightly.CACHE_RESTORE_DIR}\n" in build
    assert "restore-keys" not in workflow and "secret" not in restore + save
    assert ("if: steps.build.outputs.ready == 'true' && steps.build.outputs.cacheable == 'true' "
            "&& steps.cache.outputs.cache-hit != 'true'\n        continue-on-error: true\n"
            f"        uses: {action.format('save')}\n        with:\n          path: |\n"
            + staging + key) in save
    assert "id: build\n" in build
    assert "\n          ACP_NIGHTLY_CACHE_KEY: ${{ steps.toolchain.outputs.cache_key }}\n" \
        "          ACP_NIGHTLY_CACHE_HIT: ${{ steps.cache.outputs.cache-hit }}\n" in build
    assert "RUNNER_TEMP" not in restore + save and "/usr/lib" not in restore + save
    assert workflow.count(nightly.CACHE_ACTION_SHA) == 2 and len(re.findall(r"[0-9a-f]{40}", workflow)) == 4
    assert "if: success() && steps.build.outputs.ready == 'true'" in smoke
    assert "timeout-minutes: 7" in smoke and "acp_nightly.py probe" in smoke
    assert "ACP_NIGHTLY_PREPARE_DIR: ${{ steps.download.outputs.directory }}" in smoke
    assert "          GEMINI_API_KEY: ${{ secrets.ACP_NIGHTLY_GEMINI_API_KEY }}" in smoke
    assert workflow.count("          GEMINI_API_KEY:") == 1
    assert workflow.count("secrets.ACP_NIGHTLY_GEMINI_API_KEY != ''") == 2
    assert workflow.count("secrets.ACP_NIGHTLY_GEMINI_API_KEY") == 3

    jobs = Path(__file__).with_name("fixtures") / "acp_nightly/jobs.json"
    pages = json.loads(jobs.read_text())
    status, stdout, output = entrypoint("prepare-evidence", directory, stdin=json.dumps(pages))
    assert (status, output) == (0, "")
    assert json.loads(stdout) == {
        "step": "Install and check the isolated agy version",
        "status": "in_progress", "conclusion": None,
    }
    job = pages[1]["jobs"][0]
    started_at = job["steps"][3].pop("started_at")
    assert nightly.prepare_evidence(pages) == json.loads(stdout)
    job["steps"][3].update(status="completed", conclusion="failure", started_at=started_at)
    assert nightly.prepare_evidence(pages) == {
        "step": "Install and check the isolated agy version",
        "status": "completed", "conclusion": "failure",
    }
    unknown = {"step": None, "status": "unknown", "conclusion": None}
    for step in job["steps"][2:]:
        step.update(status="queued", started_at=None, conclusion=None)
    assert nightly.prepare_evidence(pages) == unknown
    assert nightly.prepare_evidence([pages[0]]) == unknown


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
        for command in ("download", "install", "toolchain", "build", "probe"):
            assert entrypoint(command, directory, **{k: v}) == (status, stdout, output)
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
    print("prepare: checksum rejection, four install timeouts, shared budget and exact discovery: OK")
    build_contract(directory)
    print("build: safe silent/noisy heartbeats, single libtest selection and both deadlines: OK")
    cache_contract(directory / "cache")
    print("cache: keyed by toolchain, config and lock file; isolated exact complete hit, clean cold fallback on any unverified restore and no verdict: OK")
    workflow_contract(directory)
    print("workflow guards, credential boundary and Jobs API stage evidence without logs: OK")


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
