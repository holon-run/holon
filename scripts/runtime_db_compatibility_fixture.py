"""Synthetic v152 -> isolated v153 serving and recovery probe (Linux).

Run from the committed PR checkout using bash:

    set -eo pipefail
    work=$(mktemp -d)
    export CARGO_PROFILE_DEV_DEBUG=0
    for pair in 152:eb1082756a23 153:ab0e902a3e3a compatible:HEAD; do
        dir="$work/${pair%:*}"
        mkdir "$dir"
        git archive "${pair#*:}" | tar -x -C "$dir"
        if [ "${pair%:*}" = compatible ]; then
            python3 scripts/runtime_db_compatibility_fixture.py --isolate "$dir"
        fi
        CARGO_TARGET_DIR="$dir/target" cargo build --locked --bin holon --manifest-path "$dir/Cargo.toml"
    done
    cargo build --locked -p holon-storage --example recover_queue_injection_v152
    python3 scripts/runtime_db_compatibility_fixture.py "$work"/{152,153,compatible}/target/debug/holon target/debug/examples/recover_queue_injection_v152

Only the throwaway copy of the candidate has its migration list capped at
v153. Never run these binaries against a real home. Remove $work afterwards.
"""
import json
import os
from pathlib import Path
import shutil
import secrets
import sqlite3
import subprocess
import sys
import tempfile
import time


def isolate(root):
    source = root / "crates/holon-storage/src/migrations.rs"
    if (root / ".git").exists() or root.resolve() == Path.cwd():
        raise ValueError("use an extracted archive, not a checkout")
    text = source.read_text()
    start = text.index("    Migration {\n        version: WORKSPACE_USAGE_ACTIVE_REFERENCE_INDEXES_VERSION,")
    end = text.index("\n];", start)
    assert "MIGRATION_COMPATIBILITY_VERSION" in text[start:end]
    source.write_text(text[:start] + text[end:])


def serve(binary, home):
    sock = home / "run/control.sock"
    (home / "control.token").write_text(secrets.token_hex())
    env = dict(PATH=os.environ["PATH"], HOME=str(home), HOLON_HOME=str(home),
               HOLON_WORKSPACE_DIR=str(home), HOLON_SOCKET_PATH=str(sock),
               HOLON_AGENT_ID="main", HOLON_MODEL="openai/gpt-5.4",
               OPENAI_API_KEY="offline-fixture", OPENAI_BASE_URL="http://127.0.0.1:9/v1",
               RUST_LOG="info")
    start = time.monotonic()
    with (home / "serve.log").open("w") as log:
        p = subprocess.Popen([binary, "serve", "--listen", "127.0.0.1:0",
                              "--token-file", "control.token"],
                             cwd=home, env=env, stdout=log, stderr=log)
        try:
            while time.monotonic() - start < 60 and p.poll() is None:
                if sock.exists():
                    check = subprocess.run([binary, "daemon", "--json", "status"],
                                           cwd=home, env=env, capture_output=True, timeout=5)
                    if check.returncode == 0 and json.loads(check.stdout)["data"]["healthy"]:
                        elapsed = time.monotonic() - start
                        io = Path(f"/proc/{p.pid}/io").read_text().splitlines()
                        print(home.name, binary.name, f"{elapsed:.3f}s", *io[:2],
                              "backup bytes", sum(b.stat().st_size for b in home.glob("state/*.bak")),
                              flush=True)
                        for line in (home / "serve.log").read_text().splitlines():
                            if "runtime database upgrade backup strategy" in line:
                                print(line, flush=True)
                        return int(io[0].split()[1])
                time.sleep(0.01)
            raise RuntimeError((home / "serve.log").read_text()[-1500:])
        finally:
            if p.poll() is None:
                p.terminate()
                p.wait(timeout=15)


def run(root, old, baseline, candidate, recovery):
    seed = root / "seed"
    seed.mkdir()
    serve(old, seed)
    db = Path("state/runtime.sqlite")
    with sqlite3.connect(seed / db) as c:
        c.execute("CREATE TABLE payload(body BLOB)")
        c.executemany("INSERT INTO payload VALUES (zeroblob(1048576))", [()] * 128)
        prefix = c.execute("SELECT * FROM schema_migrations ORDER BY version").fetchall()
        assert prefix[-1][0] == 152
    c.close()
    print("seed bytes", (seed / db).stat().st_size, flush=True)
    for label, binary in (("baseline", baseline), ("compatible", candidate)):
        home = root / label
        home.mkdir()
        (home / "state").mkdir()
        path = home / db
        shutil.copyfile(seed / db, path)
        read = serve(binary, home)
        # rchar counts logical reads even on a warm filesystem cache.
        if label == "compatible":
            assert read < path.stat().st_size
        else:
            assert read >= path.stat().st_size
        assert len(list(home.glob("state/*.bak"))) == int(label == "baseline")
        try:
            serve(old, home)
        except RuntimeError as err:
            assert "newer than this binary supports" in str(err), err
        else:
            raise AssertionError("unmodified v152 accepted v153")
        for writes in (False, True):
            with sqlite3.connect(path) as c:
                assert c.execute("SELECT max(version) FROM schema_migrations").fetchone() == (153,)
                if writes:
                    c.execute("INSERT INTO queue_injection_requests VALUES ('a','m','t','now')")
                    c.execute("INSERT INTO payload VALUES (X'01')")
            c.close()
            subprocess.run([recovery, "--offline", path], check=True)
            serve(old, home)
            with sqlite3.connect(path) as c:
                assert c.execute("SELECT * FROM schema_migrations ORDER BY version").fetchall() == prefix
                assert c.execute("SELECT sum(length(body)) FROM payload").fetchone() == (2**27 + writes,)
            c.close()
            serve(candidate, home)
            with sqlite3.connect(path) as c:
                assert c.execute("SELECT count(*) FROM queue_injection_requests").fetchone() == (int(writes),)
                assert c.execute("SELECT max(version) FROM schema_migrations").fetchone() == (153,)
            c.close()


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--isolate":
        isolate(Path(sys.argv[2]))
    else:
        with tempfile.TemporaryDirectory() as tmp:
            run(Path(tmp), *(Path(arg).resolve() for arg in sys.argv[1:]))
