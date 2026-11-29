#!/usr/bin/env bash
# Local acceptance smoke for the @holon-run/holon npm distribution.
#
# Verifies the full local chain without touching registry.npmjs.org:
#   - npm pack shape/size guards (verify-packages.mjs)
#   - registry-driven optionalDependencies resolution through the local
#     stub-registry.mjs npm registry stub
#   - npm install -g (prefix-isolated) and npx both run `holon`
#   - argv, stdout, stderr, stdin, exit-code, and signal passthrough versus
#     the real binary (round A) and a stub binary (round B)
#   - the HOLON_NPM_INSTALL shim marker env var
#   - readable platform-mismatch errors listing the support matrix (round C)
#
# Usage:
#   packages/npm/scripts/smoke.sh <path-to-holon-binary>
#
# Requires node/npm on PATH and curl. Fully offline. Leaves no global state:
# installs use throwaway prefixes and caches, and the stub registry is
# killed on exit.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <path-to-holon-binary>" >&2
  exit 2
fi
BINARY="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
if [ ! -x "$BINARY" ]; then
  echo "not an executable file: $BINARY" >&2
  exit 2
fi

WORK="$(mktemp -d /tmp/holon-npm-smoke.XXXXXX)"
STAGE="$WORK/packages"
REGISTRY_PORT="" # negotiated with the stub registry at startup
REGISTRY=""
REGISTRY_PID=""
NPMRC="$WORK/npmrc"
FAILED=0

cleanup() {
  if [ -n "$REGISTRY_PID" ]; then
    kill "$REGISTRY_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

log() { printf '\n== %s\n' "$*"; }
pass() { printf '   PASS %s\n' "$*"; }
fail() { printf '   FAIL %s\n' "$*"; FAILED=$((FAILED + 1)); }

assert_eq() {
  local label="$1" actual="$2" expected="$3"
  if [ "$actual" = "$expected" ]; then
    pass "$label"
  else
    fail "$label (expected: $(printf '%q' "$expected"); got: $(printf '%q' "$actual"))"
  fi
}

assert_contains() {
  local label="$1" haystack="$2" needle="$3"
  if printf '%s' "$haystack" | grep -qF -- "$needle"; then
    pass "$label"
  else
    fail "$label (missing: $(printf '%q' "$needle"))"
  fi
}

write_stub_binary() {
  # Stub holon binary used to observe the shim contract directly.
  cat >"$1" <<'STUB'
#!/bin/sh
case "$1" in
  --version)
    echo "stub-holon 0.0.0-smoke"
    exit 0
    ;;
  marker)
    echo "HOLON_NPM_INSTALL=$HOLON_NPM_INSTALL"
    exit 0
    ;;
  echo-args)
    shift
    printf '%s\n' "$@"
    exit 0
    ;;
  read-stdin)
    cat
    exit 0
    ;;
  exit-code)
    exit "$2"
    ;;
  sleep)
    # exec so the signal-forwarding tests hit the sleep process itself: a
    # shell waiting on a foreground child defers SIGINT until that child
    # exits, which would turn forwarding into a watchdog kill. The real
    # binary has no shell in between either.
    exec sleep 600
    ;;
  *)
    echo "stub: unexpected args: $*" >&2
    exit 64
    ;;
esac
STUB
  chmod 755 "$1"
}

stage_tree() {
  # stage_tree <version> <binary-or-stub>
  # All three platform packages are materialized with the same (real or
  # stub) binary so the darwin tarball shape checks pass and the darwin
  # packages can be published to the stub registry: installing the meta
  # package on linux then exercises the registry-side os/cpu skip for the
  # darwin packages and the install of linux-x64-gnu.
  local version="$1" linux_binary="$2"
  rm -rf "$STAGE"
  mkdir -p "$STAGE"
  cp -R "$REPO_ROOT/packages/npm/holon" "$STAGE/holon"
  local dir
  for dir in holon-darwin-arm64 holon-darwin-x64 holon-linux-x64-gnu; do
    mkdir -p "$STAGE/$dir/bin" "$STAGE/$dir/agent_templates"
    cp "$REPO_ROOT/packages/npm/$dir/package.json" "$STAGE/$dir/"
    cp "$REPO_ROOT/packages/npm/$dir/README.md" "$STAGE/$dir/"
    cp "$linux_binary" "$STAGE/$dir/bin/holon"
    chmod 755 "$STAGE/$dir/bin/holon"
    cp -R "$REPO_ROOT/agent_templates/github-solver" "$STAGE/$dir/agent_templates/"
  done
  node "$REPO_ROOT/packages/npm/scripts/stamp-version.mjs" --root="$STAGE" "$version" >/dev/null
}

publish_to_stub() {
  # publish_to_stub <dir-under-stage> <log-name>
  # Smoke versions are npm prereleases (0.0.0-smoke-*), which npm refuses to
  # publish without an explicit non-latest dist-tag; keep them off `latest`
  # so exact-version installs still exercise real resolution.
  if ! (cd "$STAGE/$1" && npm publish --registry "$REGISTRY" --userconfig "$NPMRC" \
      --tag smoke --access public --loglevel=warn) >"$WORK/publish-$2.log" 2>&1; then
    echo "publish of $1 failed:" >&2
    cat "$WORK/publish-$2.log" >&2
    exit 1
  fi
}

install_global() {
  # install_global <prefix> <spec>
  local prefix="$1" spec="$2"
  mkdir -p "$prefix"
  if ! npm install -g --prefix "$prefix" --registry "$REGISTRY" \
      --no-audit --no-fund --loglevel=error --omit=dev "$spec" \
      >"$WORK/install-$(basename "$prefix").log" 2>&1; then
    echo "install of $spec into $prefix failed:" >&2
    cat "$WORK/install-$(basename "$prefix").log" >&2
    exit 1
  fi
}

start_stub_registry() {
  # Bind an ephemeral port by default (STUB_REGISTRY_PORT pins one for
  # debugging). A pinned port that another local registry already holds
  # (a verdaccio instance, say) would have that server answer /-/ping
  # itself, so readiness is proven by the stub's own startup line instead
  # of a ping: the smoke fails closed instead of silently publishing to
  # the wrong server.
  local requested_port="${STUB_REGISTRY_PORT:-0}"
  node "$REPO_ROOT/packages/npm/scripts/stub-registry.mjs" "$WORK/registry-storage" "$requested_port" \
    >"$WORK/stub-registry.log" 2>&1 &
  REGISTRY_PID=$!
  local ready=0
  for _ in $(seq 1 90); do
    REGISTRY_PORT="$(sed -n 's/^stub registry listening on http:\/\/127\.0\.0\.1:\([0-9][0-9]*\) .*/\1/p' \
      "$WORK/stub-registry.log" 2>/dev/null || true)"
    if [ -n "$REGISTRY_PORT" ]; then
      ready=1
      break
    fi
    if ! kill -0 "$REGISTRY_PID" 2>/dev/null; then
      break
    fi
    sleep 1
  done
  if [ "$ready" -ne 1 ]; then
    echo "stub registry did not become ready; log tail:" >&2
    tail -20 "$WORK/stub-registry.log" >&2 || true
    exit 1
  fi
  REGISTRY="http://127.0.0.1:${REGISTRY_PORT}"
  # npm's client refuses to publish without credentials for the registry;
  # the stub registry accepts and ignores any token, so a dummy token
  # satisfies both sides without touching the user's real npm configuration.
  printf '//127.0.0.1:%s/:_authToken=local-smoke\n' "$REGISTRY_PORT" >"$NPMRC"
}

signal_death_check() {
  # signal_death_check <label> <shim-cmd> <signal> <expected-rc>
  local label="$1" shim="$2" signal="$3" expected_rc="$4"
  "$shim" sleep >"$WORK/signal-stdout" 2>&1 &
  local pid=$!
  ( sleep 25 && kill -9 "$pid" 2>/dev/null ) & local watchdog=$!
  sleep 1
  kill -"$signal" "$pid"
  local rc=0
  wait "$pid" 2>/dev/null || rc=$?
  kill "$watchdog" 2>/dev/null || true
  wait "$watchdog" 2>/dev/null || true
  assert_eq "$label (exit status)" "$rc" "$expected_rc"
}

main() {
  local version_a="0.0.0-smoke-real"
  local version_b="0.0.0-smoke-stub"
  local version_c="0.0.0-smoke-missing"

  log "baselines from the real binary"
  local direct_version direct_rc_bad direct_err_bad
  direct_version="$("$BINARY" --version)"
  "$BINARY" definitely-not-a-command-xyz >"$WORK/direct-bad.out" 2>"$WORK/direct-bad.err" || direct_rc_bad=$?
  direct_rc_bad="${direct_rc_bad:-0}"
  direct_err_bad="$(cat "$WORK/direct-bad.err")"
  pass "direct binary baselines captured (version: ${direct_version}, bad-command rc: ${direct_rc_bad})"

  log "start local stub registry"
  start_stub_registry
  pass "stub registry ready at ${REGISTRY}"

  log "round A: real linux-x64-gnu platform binary"
  stage_tree "$version_a" "$BINARY"
  node "$REPO_ROOT/packages/npm/scripts/verify-packages.mjs" --root="$STAGE" "$version_a" \
    >"$WORK/verify-a.log" 2>&1 \
    && pass "verify-packages (tarball shape/size guards)" \
    || { fail "verify-packages (see $WORK/verify-a.log)"; cat "$WORK/verify-a.log"; }
  publish_to_stub holon-darwin-arm64 darwin-arm64-real
  publish_to_stub holon-darwin-x64 darwin-x64-real
  publish_to_stub holon-linux-x64-gnu linux-real
  publish_to_stub holon meta-real
  install_global "$WORK/prefix-a" "@holon-run/holon@${version_a}"
  pass "npm install -g resolved optionalDependencies from the registry"

  local shim_a="$WORK/prefix-a/bin/holon"
  assert_eq "round A: --version output equals direct binary" "$("$shim_a" --version)" "$direct_version"
  local shim_rc_bad=0
  "$shim_a" definitely-not-a-command-xyz >"$WORK/shim-bad.out" 2>"$WORK/shim-bad.err" || shim_rc_bad=$?
  assert_eq "round A: unknown subcommand exit code equals direct binary" "$shim_rc_bad" "$direct_rc_bad"
  assert_eq "round A: unknown subcommand stderr equals direct binary" "$(cat "$WORK/shim-bad.err")" "$direct_err_bad"

  log "round B: stub binary for shim contract checks"
  write_stub_binary "$WORK/stub-holon"
  stage_tree "$version_b" "$WORK/stub-holon"
  publish_to_stub holon-darwin-arm64 darwin-arm64-stub
  publish_to_stub holon-darwin-x64 darwin-x64-stub
  publish_to_stub holon-linux-x64-gnu linux-stub
  publish_to_stub holon meta-stub
  install_global "$WORK/prefix-b" "@holon-run/holon@${version_b}"
  local shim_b="$WORK/prefix-b/bin/holon"

  assert_eq "round B: HOLON_NPM_INSTALL marker reaches the binary" \
    "$("$shim_b" marker)" "HOLON_NPM_INSTALL=1"
  assert_eq "round B: argv passthrough" \
    "$("$shim_b" echo-args one 'two three' --flag=1)" \
    "$("$WORK/stub-holon" echo-args one 'two three' --flag=1)"
  local rc42=0
  "$shim_b" exit-code 42 >/dev/null 2>&1 || rc42=$?
  assert_eq "round B: exit-code passthrough (42)" "$rc42" "42"
  assert_eq "round B: stdin passthrough" \
    "$(printf 'hello-stdin\n' | "$shim_b" read-stdin)" "hello-stdin"
  signal_death_check "round B: SIGTERM forwarding" "$shim_b" TERM 143
  signal_death_check "round B: SIGINT forwarding" "$shim_b" INT 130

  log "round C: platform package missing at the pinned version"
  stage_tree "$version_c" "$WORK/stub-holon"
  publish_to_stub holon meta-missing
  install_global "$WORK/prefix-c" "@holon-run/holon@${version_c}"
  local shim_c="$WORK/prefix-c/bin/holon"
  local rc_c=0 out_c err_c
  "$shim_c" --version >"$WORK/missing.out" 2>"$WORK/missing.err" || rc_c=$?
  err_c="$(cat "$WORK/missing.err")"
  assert_eq "round C: exit code is 1" "$rc_c" "1"
  assert_contains "round C: error names the unresolved platform package" \
    "$err_c" "@holon-run/holon-linux-x64-gnu/bin/holon"
  assert_contains "round C: error lists the support matrix header" "$err_c" "Supported platforms:"
  assert_contains "round C: error lists the darwin-arm64 package" "$err_c" "@holon-run/holon-darwin-arm64"

  log "npx round"
  local npx_out
  npx_out="$(NPM_CONFIG_REGISTRY="$REGISTRY" NPM_CONFIG_CACHE="$WORK/npx-cache" \
    npx --yes "@holon-run/holon@${version_a}" --version)"
  assert_eq "npx @holon-run/holon --version equals direct binary" "$npx_out" "$direct_version"

  log "summary"
  if [ "$FAILED" -gt 0 ]; then
    echo "SMOKE FAILED: ${FAILED} assertion(s) failed"
    exit 1
  fi
  echo "SMOKE PASSED: all assertions green"
}

main "$@"
