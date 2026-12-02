#!/usr/bin/env bash
# Stub-gh regression tests for scripts/beta_train_attestation_discover.sh.
#
# These cover the 2026-12-02 run-index-lag incident: the dispatched Release E2E
# run (46949197146) already existed and was in_progress, but stayed invisible
# in the REST workflow-runs list for more than five minutes. Discovery must
# tolerate that lag through a second read path, while still binding every
# candidate to `created_at >= DISPATCH_AT` and failing closed otherwise.
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
discover="${root}/scripts/beta_train_attestation_discover.sh"
workflow="${root}/.github/workflows/beta-train.yml"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

failures=0
case_index=0
case_dir=''

dispatch_at='2026-12-02T19:14:14Z'
old_id='46947715098'
old_created='2026-12-02T19:07:43Z'
new_id='46949197146'
new_created='2026-12-02T19:14:15Z'
later_id='46949999999'
later_created='2026-12-02T19:20:00Z'

new_case() { # name
  case_index=$((case_index + 1))
  case_dir="${work}/case-${case_index}"
  mkdir -p "${case_dir}/bin"
  export STUB_DIR="$case_dir"
  unset MAX_ATTEMPTS REST_DELAY_ROUNDS LIST_DELAY_ROUNDS REST_NEVER LIST_NEVER REST_FAIL LIST_FAIL
  cat > "${case_dir}/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -u
dir="$STUB_DIR"
args="$*"
case "$args" in
  *"api"*"/actions/workflows/"*)
    n=$(( $(cat "${dir}/api_calls" 2>/dev/null || echo 0) + 1 ))
    printf '%s\n' "$n" > "${dir}/api_calls"
    if [ -n "${REST_FAIL:-}" ]; then
      printf '%s\n' "$REST_FAIL" >&2
      exit 1
    fi
    if [ -n "${REST_NEVER:-}" ] || [ "$n" -le "${REST_DELAY_ROUNDS:-0}" ]; then
      cat "${dir}/rest-old.json"
    else
      cat "${dir}/rest-new.json"
    fi
    ;;
  *"run list"*)
    if [ -n "${LIST_FAIL:-}" ]; then
      printf '%s\n' "$LIST_FAIL" >&2
      exit 1
    fi
    n=$(cat "${dir}/api_calls" 2>/dev/null || echo 0)
    if [ -n "${LIST_NEVER:-}" ] || [ "$n" -le "${LIST_DELAY_ROUNDS:-0}" ]; then
      cat "${dir}/list-old.json"
    else
      cat "${dir}/list-new.json"
    fi
    ;;
  *)
    printf 'unexpected gh args: %s\n' "$args" >&2
    exit 64
    ;;
esac
STUB
  chmod +x "${case_dir}/bin/gh"

  printf '{"workflow_runs":[{"id":%s,"created_at":"%s","event":"workflow_dispatch"}]}\n' \
    "$old_id" "$old_created" > "${case_dir}/rest-old.json"
  printf '{"workflow_runs":[{"id":%s,"created_at":"%s","event":"workflow_dispatch"},{"id":%s,"created_at":"%s","event":"workflow_dispatch"}]}\n' \
    "$new_id" "$new_created" "$old_id" "$old_created" > "${case_dir}/rest-new.json"
  printf '[{"databaseId":%s,"createdAt":"%s"}]\n' \
    "$old_id" "$old_created" > "${case_dir}/list-old.json"
  printf '[{"databaseId":%s,"createdAt":"%s"},{"databaseId":%s,"createdAt":"%s"}]\n' \
    "$new_id" "$new_created" "$old_id" "$old_created" > "${case_dir}/list-new.json"
}

run_discover() {
  PATH="${case_dir}/bin:${PATH}" GITHUB_REPOSITORY=holon-run/holon DISPATCH_AT="$dispatch_at" \
    MAX_ATTEMPTS="${MAX_ATTEMPTS:-5}" POLL_INTERVAL_SECS=0 bash "$discover" 2>"${case_dir}/stderr"
}

field() { # output key
  printf '%s\n' "$1" | sed -n "s/^$2=//p"
}

assert_eq() { # label expected actual
  if [ "$2" != "$3" ]; then
    printf 'FAIL %s: expected %q, got %q\n' "$1" "$2" "$3" >&2
    failures=$((failures + 1))
  fi
}

assert_contains() { # label haystack needle
  case "$2" in
    *"$3"*) ;;
    *)
      printf 'FAIL %s: %q does not contain %q\n' "$1" "$2" "$3" >&2
      failures=$((failures + 1))
      ;;
  esac
}

assert_not_contains() { # label haystack needle
  case "$2" in
    *"$3"*)
      printf 'FAIL %s: %q unexpectedly contains %q\n' "$1" "$2" "$3" >&2
      failures=$((failures + 1))
      ;;
  esac
}

# 1. A run already visible on the first attempt binds immediately.
new_case immediately-visible
out="$(run_discover)"; rc=$?
assert_eq 'immediate exit' 0 "$rc"
assert_eq 'immediate run id' "$new_id" "$(field "$out" run_id)"
assert_eq 'immediate source' 'rest' "$(field "$out" source)"
assert_contains 'immediate attempt log' "$(cat "${case_dir}/stderr")" 'attempt 1/5'

# 2. 2026-12-02 incident shape: both read paths lag for two attempts, then the
# run appears. Discovery must keep polling and bind on attempt 3.
new_case index-delay
export REST_DELAY_ROUNDS=2 LIST_DELAY_ROUNDS=2
out="$(run_discover)"; rc=$?
stderr="$(cat "${case_dir}/stderr")"
assert_eq 'delay exit' 0 "$rc"
assert_eq 'delay run id' "$new_id" "$(field "$out" run_id)"
assert_eq 'delay source' 'rest' "$(field "$out" source)"
assert_contains 'delay attempt 1 sees only the old run' "$stderr" \
  "attempt 1/5: rest(ok=true,visible=1,latest=${old_created},bound=0"
assert_contains 'delay attempt 3 sees the dispatched run' "$stderr" \
  "attempt 3/5: rest(ok=true,visible=2,latest=${new_created},bound=1"
assert_not_contains 'delay stops after discovery' "$stderr" 'attempt 4/5'

# 3. If neither read path ever exposes the run, fail closed.
new_case never-visible
export REST_NEVER=1 LIST_NEVER=1 MAX_ATTEMPTS=3
out="$(run_discover)"; rc=$?
stderr="$(cat "${case_dir}/stderr")"
assert_eq 'never-visible exit' 1 "$rc"
assert_eq 'never-visible stdout' '' "$out"
assert_contains 'never-visible error' "$stderr" \
  "no Release E2E run created at or after ${dispatch_at}; refusing to tag an unverified candidate"
assert_contains 'never-visible exhausts the window' "$stderr" 'attempt 3/3'
assert_not_contains 'never-visible never binds the new run' "$stderr" "run_id=${new_id}"

# 4. An older run inside the visible list predates DISPATCH_AT and must never
# be selected, even though it is the only run either path can see.
new_case old-run-not-selected
export REST_NEVER=1 LIST_NEVER=1 MAX_ATTEMPTS=2
out="$(run_discover)"; rc=$?
stderr="$(cat "${case_dir}/stderr")"
assert_eq 'old-run exit' 1 "$rc"
assert_eq 'old-run stdout' '' "$out"
assert_not_contains 'old run is not selected' "$out" "$old_id"
assert_contains 'old run is visible but unbound' "$stderr" \
  "visible=1,latest=${old_created},bound=0"

# 5. The REST list can stay blind while `gh run list` sees the run; either
# read path may complete the binding.
new_case run-list-fallback
export REST_NEVER=1
out="$(run_discover)"; rc=$?
stderr="$(cat "${case_dir}/stderr")"
assert_eq 'fallback exit' 0 "$rc"
assert_eq 'fallback run id' "$new_id" "$(field "$out" run_id)"
assert_eq 'fallback source' 'run-list' "$(field "$out" source)"
assert_contains 'fallback logs the blind REST path' "$stderr" 'rest(ok=true,visible=1'
assert_contains 'fallback binds via run-list' "$stderr" 'run-list(ok=true,visible=2'

# 6. A later run must not steal the binding from the dispatched run: choose
# the earliest run at/after DISPATCH_AT, not "latest".
new_case later-run-not-selected
cat > "${case_dir}/rest-new.json" <<JSON
{"workflow_runs":[
  {"id":${later_id},"created_at":"${later_created}","event":"workflow_dispatch"},
  {"id":${new_id},"created_at":"${new_created}","event":"workflow_dispatch"},
  {"id":${old_id},"created_at":"${old_created}","event":"workflow_dispatch"}
]}
JSON
out="$(run_discover)"; rc=$?
assert_eq 'later-run exit' 0 "$rc"
assert_eq 'later-run binds the dispatched run' "$new_id" "$(field "$out" run_id)"
assert_not_contains 'later run is not selected' "$out" "$later_id"

# 7. Query failures are diagnostics, not a crash; the loop still fails closed.
new_case query-errors
export REST_FAIL='HTTP 502: bad gateway' LIST_FAIL='HTTP 503: unavailable' MAX_ATTEMPTS=2
out="$(run_discover)"; rc=$?
stderr="$(cat "${case_dir}/stderr")"
assert_eq 'query-error exit' 1 "$rc"
assert_eq 'query-error stdout' '' "$out"
assert_contains 'query-error logs REST failure' "$stderr" \
  'rest(ok=false,visible=0,latest=none,bound=0,err=HTTP 502: bad gateway)'
assert_contains 'query-error logs run-list failure' "$stderr" \
  'run-list(ok=false,visible=0,latest=none,bound=0,err=HTTP 503: unavailable)'
assert_contains 'query-error still fails closed' "$stderr" 'refusing to tag an unverified candidate'

# 8. Workflow wiring: the attest step must call the helper with DISPATCH_AT,
# keep the artifact identity gate, and no longer rely on the 5-minute loop.
case_index=$((case_index + 1))
call="$(grep -F 'bash scripts/beta_train_attestation_discover.sh' "$workflow" || true)"
if [ -z "$call" ]; then
  printf 'FAIL: beta-train.yml does not call beta_train_attestation_discover.sh\n' >&2
  failures=$((failures + 1))
elif ! printf '%s\n' "$call" | grep -qF 'DISPATCH_AT='; then
  printf 'FAIL: beta-train.yml does not pass DISPATCH_AT to the discovery helper\n' >&2
  failures=$((failures + 1))
fi
if grep -qF 'seq 1 30' "$workflow"; then
  printf 'FAIL: beta-train.yml still contains the old 30x10s discovery loop\n' >&2
  failures=$((failures + 1))
fi
# The pattern must stay literal: the workflow expands it at run time.
# shellcheck disable=SC2016
if ! grep -qF 'release-e2e-attestation-${GITHUB_SHA}-${beta_tag}' "$workflow"; then
  printf 'FAIL: beta-train.yml lost the attestation artifact identity gate\n' >&2
  failures=$((failures + 1))
fi

# 9. The default wait budget must stay at least 15 minutes.
max_attempts="$(sed -n 's/^DEFAULT_MAX_ATTEMPTS=//p' "$discover")"
fast_attempts="$(sed -n 's/^DEFAULT_FAST_ATTEMPTS=//p' "$discover")"
fast_interval="$(sed -n 's/^DEFAULT_FAST_INTERVAL_SECS=//p' "$discover")"
slow_interval="$(sed -n 's/^DEFAULT_SLOW_INTERVAL_SECS=//p' "$discover")"
budget=0
if [ -n "$max_attempts" ] && [ -n "$fast_attempts" ] && [ -n "$fast_interval" ] && [ -n "$slow_interval" ]; then
  for ((i = 1; i < max_attempts; i++)); do
    if [ "$i" -lt "$fast_attempts" ]; then
      budget=$((budget + fast_interval))
    else
      budget=$((budget + slow_interval))
    fi
  done
fi
if [ "$budget" -lt 900 ]; then
  printf 'FAIL: default discovery budget is %ss, expected at least 900s\n' "$budget" >&2
  failures=$((failures + 1))
fi

if [ "$failures" -ne 0 ]; then
  printf '%d beta-train attestation discovery test(s) failed\n' "$failures" >&2
  exit 1
fi
printf 'beta-train attestation discovery: %d case(s) passed\n' "$case_index"
