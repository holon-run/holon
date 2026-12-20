#!/usr/bin/env bash
# Tests for the --startup-only mode of scripts/beta-real-lib-smoke.sh.
#
# A candidate that changes no runtime database schema/migration runs the
# startup-only smoke: the published beta boots against a fresh, credential-free
# sandbox database and the fresh `schema_migrations` max version must still
# equal the --schema-base recorded by the last full real-library smoke. Only
# then may the run pass and flip the release-body marker; a newer or older
# schema version exits 2 and leaves the marker untouched so the caller runs the
# full real-library snapshot smoke.
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd)"
smoke="$script_dir/beta-real-lib-smoke.sh"
work="$(mktemp -d "${TMPDIR:-/tmp}/holon-beta-startup-only.XXXXXX")"

cleanup() { rm -rf "$work"; }
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

command -v sqlite3 >/dev/null 2>&1 || { echo "sqlite3 is required for this test" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "python3 is required for this test" >&2; exit 1; }

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}

cat >"$work/listen.py" <<'PY'
import socket, sys, time
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", int(sys.argv[1])))
s.listen(16)
time.sleep(120)
PY

# A stand-in beta binary. `--version` reports a version; `serve` creates the
# fresh sandbox runtime database with a schema_migrations table at the
# embedded version (or no database at all for the "missing" case), then binds
# the requested port. The smoke never reads a live snapshot in this mode.
write_fake_binary() {
  local path="$1" version="$2"
  cat >"$path" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [ "\${1:-}" = "--version" ]; then echo "holon fake 0.0.0"; exit 0; fi
port=""
while [ \$# -gt 0 ]; do
  case "\$1" in
    --port) port="\$2"; shift ;;
  esac
  shift
done
[ -n "\$port" ] || { echo "fake beta: missing --port" >&2; exit 2; }
if [ "${version}" != "missing" ]; then
  mkdir -p "\${HOLON_HOME}/state"
  sqlite3 "\${HOLON_HOME}/state/runtime.sqlite" \\
    "CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY); INSERT INTO schema_migrations(version) VALUES (${version});"
fi
exec python3 "${work}/listen.py" "\$port"
EOF
  chmod +x "$path"
}

# `gh` stand-in: `release view` prints the fixture body, `release edit` records
# the new body so the test can assert the marker line it would publish.
mkdir -p "$work/bin"
cat >"$work/release-body.txt" <<'EOF'
Daily beta train build `v0.62.0-beta.20261127` (candidate `abc1234`).

Channel contract: beta-channel machines install this prerelease only after the Release E2E attestation and the real-library smoke check both pass. The `[smoke: ...]` line below is that smoke marker; `[smoke: pending]` means do not upgrade yet.

## Commits since v0.62.0

[smoke: pending]
EOF
cat >"$work/bin/gh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
case "\${1:-} \${2:-}" in
  "release view")
    cat "${work}/release-body.txt"
    ;;
  "release edit")
    shift 2
    while [ \$# -gt 0 ]; do
      case "\$1" in
        --notes) printf '%s' "\$2" > "${work}/edited-body.txt"; shift ;;
      esac
      shift
    done
    ;;
  *)
    echo "gh stub: unsupported command: \$*" >&2
    exit 2
    ;;
esac
EOF
chmod +x "$work/bin/gh"

run_smoke() { # $1=fake binary, $2=sandbox, $3=output file, rest=extra args
  local bin="$1" sandbox="$2" out="$3"
  shift 3
  rm -f "$work/edited-body.txt"
  SMOKE_SANDBOX="$sandbox" SMOKE_SETTLE_SECS=0 SMOKE_STARTUP_WAIT_SECS=30 \
    SMOKE_PORT="$(free_port)" PATH="$work/bin:$PATH" \
    bash "$smoke" "v0.0.0-beta.20260101" --binary "$bin" "$@" >"$out" 2>&1
}

# 1. Unchanged schema version: startup-only passes, skips the live snapshot,
#    and flips the marker with the startup-only note.
write_fake_binary "$work/bin-148" 148
if ! run_smoke "$work/bin-148" "$work/sandbox-148" "$work/out-148" --startup-only --schema-base 148; then
  cat "$work/out-148" >&2
  fail "unchanged schema version did not pass the startup-only smoke"
fi
grep -q "fresh-database schema version: 148" "$work/out-148" \
  || fail "startup-only run did not report the fresh schema version"
grep -q "fresh sandbox database (no live snapshot)" "$work/out-148" \
  || fail "startup-only run did not announce skipping the live snapshot"
grep -q "snapshotting live daemon home" "$work/out-148" \
  && fail "startup-only run snapshotted the live home"
grep -q "PASS: startup-only smoke" "$work/out-148" \
  || fail "startup-only run did not log a startup-only PASS"
marker="$(sed -n '/^\[smoke: passed\]/p' "$work/edited-body.txt" 2>/dev/null || true)"
case "$marker" in
  "[smoke: passed] "*" startup-only smoke (fresh database schema 148 unchanged; linux-amd64)") ;;
  *) fail "startup-only marker line is '${marker}'" ;;
esac
grep -q '`\[smoke: pending\]` means do not upgrade yet.' "$work/edited-body.txt" \
  || fail "startup-only marker flip modified the explanatory sentence"

# 2. A newer schema version: exit 2, marker untouched, caller told to run the
#    full real-library smoke.
write_fake_binary "$work/bin-149" 149
set +e
run_smoke "$work/bin-149" "$work/sandbox-149" "$work/out-149" --startup-only --schema-base 148
status=$?
set -e
[ "$status" -eq 2 ] || fail "newer schema exited ${status}, expected 2"
grep -q "schema changed since the last smoke-verified beta (148 -> 149)" "$work/out-149" \
  || fail "newer schema did not explain the schema change"
grep -q "run the full real-library smoke instead" "$work/out-149" \
  || fail "newer schema did not point at the full real-library smoke"
[ ! -e "$work/edited-body.txt" ] || fail "newer schema flipped the release marker"

# 3. An older schema version also fails closed instead of passing silently.
write_fake_binary "$work/bin-147" 147
set +e
run_smoke "$work/bin-147" "$work/sandbox-147" "$work/out-147" --startup-only --schema-base 148
status=$?
set -e
[ "$status" -eq 2 ] || fail "older schema exited ${status}, expected 2"
grep -q "is older than the last smoke-verified beta (148)" "$work/out-147" \
  || fail "older schema did not explain the mismatch"
[ ! -e "$work/edited-body.txt" ] || fail "older schema flipped the release marker"

# 4. A daemon that never creates the fresh runtime database fails instead of
#    passing without a schema version.
write_fake_binary "$work/bin-missing" missing
if run_smoke "$work/bin-missing" "$work/sandbox-missing" "$work/out-missing" --startup-only --schema-base 148; then
  fail "missing fresh database unexpectedly passed"
fi
grep -q "did not create the fresh sandbox database" "$work/out-missing" \
  || fail "missing fresh database was not reported"

# 5. Mode/argument validation fails before any daemon work.
db="$work/unused.sqlite"
if run_smoke "$work/bin-148" "$work/sandbox-db" "$work/out-db" --startup-only --db "$db"; then
  fail "--startup-only --db was accepted"
fi
grep -q "cannot be combined with --db" "$work/out-db" \
  || fail "--startup-only --db rejection was not explained"
if run_smoke "$work/bin-148" "$work/sandbox-base" "$work/out-base" --schema-base 148; then
  fail "--schema-base without --startup-only was accepted"
fi
grep -q -- "--schema-base requires --startup-only" "$work/out-base" \
  || fail "--schema-base precondition was not explained"

echo "all beta smoke startup-only tests passed"
