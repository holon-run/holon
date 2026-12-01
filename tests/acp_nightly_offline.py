#!/usr/bin/env python3
"""Exercise the same entry points with local fixtures, without keys or network."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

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


def exercise(directory):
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
    assert "FIXTURE_" not in safe and set(good) == set(skip) == set(auth)
    print("missing, duplicate or zero-test report: FAIL; summary redaction: OK")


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
