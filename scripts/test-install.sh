#!/usr/bin/env bash
# Tests for install.sh.
#
# Builds a stub release directory (tarball + checksums.txt) and drives
# install.sh against it through the file:// protocol, so the whole download /
# verify / install path is exercised without network access.
#
# Not covered here (macOS-only or network-only paths):
#   - latest-tag resolution via the GitHub releases/latest redirect
#   - cask detection, hdiutil/ditto app installation
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
install_script="$repo_root/install.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

STUB_VERSION="v0.0.0-test"
stub_dir="$work/release"

make_stub_release() {
    mkdir -p "$stub_dir/$STUB_VERSION" "$work/pkg/agent_templates/github-solver"
    printf '#!/bin/sh\necho stub-holon\n' >"$work/pkg/holon"
    chmod +x "$work/pkg/holon"
    printf 'stub template\n' >"$work/pkg/agent_templates/github-solver/AGENT.md"
    tar -czf "$stub_dir/$STUB_VERSION/holon-linux-amd64.tar.gz" \
        -C "$work/pkg" holon agent_templates
    # Match the real release layout: shasum is invoked with a path prefix
    # ("dist-artifacts/..." there, "./..." here).
    (
        cd "$stub_dir/$STUB_VERSION"
        shasum -a 256 ./holon-linux-amd64.tar.gz >checksums.txt
    )
}

make_stub_release

pass=0
failed=0

ok() {
    pass=$((pass + 1))
    echo "PASS: $1"
}

bad() {
    failed=$((failed + 1))
    echo "FAIL: $1" >&2
}

expect_success() {
    local label="$1"
    shift
    local out
    if out="$(HOLON_DOWNLOAD_BASE="${HOLON_DOWNLOAD_BASE:-file://$stub_dir}" sh "$install_script" "$@" 2>&1)"; then
        printf '%s\n' "$out" >/dev/null
        ok "$label"
        LAST_OUTPUT="$out"
    else
        printf '%s\n' "$out" >&2
        bad "$label (unexpected failure)"
    fi
}

expect_failure() {
    local label="$1"
    local want="$2"
    shift 2
    local out
    if out="$(HOLON_DOWNLOAD_BASE="${HOLON_DOWNLOAD_BASE:-file://$stub_dir}" sh "$install_script" "$@" 2>&1)"; then
        printf '%s\n' "$out" >&2
        bad "$label (unexpected success)"
    elif ! printf '%s\n' "$out" | grep -q "$want"; then
        printf '%s\n' "$out" >&2
        bad "$label (error output missing '$want')"
    else
        ok "$label"
    fi
}

LAST_OUTPUT=""

# --- basic install ---------------------------------------------------------

bin_dir="$work/out/bin"
expect_success "install into a fresh prefix" \
    --version "$STUB_VERSION" --prefix "$bin_dir"
[ -x "$bin_dir/holon" ] || bad "holon binary not installed"
[ "$("$bin_dir/holon")" = "stub-holon" ] || bad "installed binary is not the stub"
ok "installed binary runs"

echo 'not-a-path' >"$bin_dir/stray-file"
expect_success "re-run is idempotent" \
    --version "$STUB_VERSION" --prefix "$bin_dir"
[ -x "$bin_dir/holon" ] || bad "holon binary missing after re-run"
[ "$("$bin_dir/holon")" = "stub-holon" ] || bad "binary broken after re-run"
[ -f "$bin_dir/stray-file" ] || bad "re-run clobbered unrelated files"
ok "re-run keeps other files intact"

# --- HOLON_INSTALL_DIR environment variable ---------------------------------

env_bin_dir="$work/out/env-bin"
if out="$(HOLON_DOWNLOAD_BASE="file://$stub_dir" HOLON_INSTALL_DIR="$env_bin_dir" \
    sh "$install_script" --version "$STUB_VERSION" 2>&1)"; then
    [ -x "$env_bin_dir/holon" ] || bad "HOLON_INSTALL_DIR not honored"
    ok "HOLON_INSTALL_DIR honored"
else
    printf '%s\n' "$out" >&2
    bad "HOLON_INSTALL_DIR run failed"
fi

# --- PATH hint follows the actual prefix --------------------------------------

# The copy-pastable export line, without the literal-path banner line above it.
hint_line() {
    # shellcheck disable=SC2016  # the hint must contain literal $PATH/$HOME
    printf '%s\n' "$1" | grep '^  export PATH=' || true
}

hint_dir="$work/out/hint-bin"
expect_success "custom prefix install succeeds" \
    --version "$STUB_VERSION" --prefix "$hint_dir"
printf '%s\n' "$LAST_OUTPUT" | grep -qF "export PATH=\"$hint_dir:\$PATH\"" \
    || bad "PATH hint does not use the custom prefix"
if printf '%s\n' "$LAST_OUTPUT" | grep -q '\.local/bin'; then
    bad "PATH hint mentions the default ~/.local/bin for a custom prefix"
else
    ok "PATH hint follows the custom prefix"
fi

special_dir="$work/out/we ird\$bin"
special_dir_esc="$(printf '%s' "$special_dir" | sed 's/["$`\\]/\\&/g')"
expect_success "prefix with special characters succeeds" \
    --version "$STUB_VERSION" --prefix "$special_dir"
[ -x "$special_dir/holon" ] || bad "special-character prefix not created"
special_hint="$(hint_line "$LAST_OUTPUT")"
[ "$special_hint" = "  export PATH=\"${special_dir_esc}:\$PATH\"" ] \
    || bad "PATH hint does not escape the special-character prefix"
ok "PATH hint escapes spaces and dollar signs in the prefix"

# Default prefix under a scratch HOME renders as the readable $HOME/... form.
mkdir -p "$work/home"
if out="$(HOLON_DOWNLOAD_BASE="file://$stub_dir" HOME="$work/home" \
    sh "$install_script" --version "$STUB_VERSION" 2>&1)"; then
    # shellcheck disable=SC2016  # the hint must contain literal $HOME/$PATH
    [ "$(hint_line "$out")" = '  export PATH="$HOME/.local/bin:$PATH"' ] \
        || bad "default-prefix PATH hint is not the readable \$HOME form"
    ok "default-prefix PATH hint uses the readable \$HOME form"
else
    printf '%s\n' "$out" >&2
    bad "default-prefix scratch-HOME install failed"
fi

# shellcheck disable=SC2016  # use literal shell metacharacters in the directory name
home_special_dir="$work/home/"'we ird$NAME"and\test`dir'
if out="$(HOLON_DOWNLOAD_BASE="file://$stub_dir" HOME="$work/home" \
    sh "$install_script" --version "$STUB_VERSION" --prefix "$home_special_dir" 2>&1)"; then
    home_special_hint="$(hint_line "$out")"
    # Check the literal hint before passing it to a fresh shell.
    # shellcheck disable=SC2016
    if [ "$home_special_hint" = '  export PATH="$HOME/we ird\$NAME\"and\\test\`dir:$PATH"' ] &&
        [ "$(HOME="$work/home" sh -c "$home_special_hint
            printf '%s\n' \"\$PATH\"")" = "$home_special_dir:$PATH" ]; then
        ok "PATH hint for a special-character prefix under HOME is copy-pastable"
    else
        bad "PATH hint for a special-character prefix under HOME does not round-trip"
    fi
else
    printf '%s\n' "$out" >&2
    bad "special-character prefix under HOME install failed"
fi

# --- stdin execution (curl | sh) --------------------------------------------

stdin_bin_dir="$work/out/stdin-bin"
if out="$(HOLON_DOWNLOAD_BASE="file://$stub_dir" HOLON_INSTALL_DIR="$stdin_bin_dir" \
    sh -s -- --version "$STUB_VERSION" <"$install_script" 2>&1)"; then
    [ -x "$stdin_bin_dir/holon" ] || bad "stdin mode did not install"
    ok "stdin execution mode works (curl | sh)"
else
    printf '%s\n' "$out" >&2
    bad "stdin execution mode failed"
fi

# --- dry run -----------------------------------------------------------------

dry_dir="$work/out/dry"
expect_success "dry run prints the plan" \
    --version "$STUB_VERSION" --prefix "$dry_dir" --dry-run
printf '%s\n' "$LAST_OUTPUT" | grep -q "dry run" || bad "dry-run banner missing"
printf '%s\n' "$LAST_OUTPUT" | grep -q "file://$stub_dir/$STUB_VERSION/holon-linux-amd64.tar.gz" \
    || bad "dry-run does not show the archive URL"
[ ! -e "$dry_dir" ] || bad "dry run touched the filesystem"
ok "dry run downloads and installs nothing"

# --- platform mapping ---------------------------------------------------------

HOLON_OS=linux HOLON_ARCH=riscv64 \
    expect_failure "unsupported platform is rejected" "unsupported platform" \
    --version "$STUB_VERSION" --prefix "$work/out/x"

HOLON_OS=darwin HOLON_ARCH=arm64 HOLON_DOWNLOAD_BASE="file://$stub_dir" \
    sh "$install_script" --version "$STUB_VERSION" --dry-run >"$work/darwin.out" 2>&1
grep -q "holon-darwin-arm64" "$work/darwin.out" \
    || bad "darwin/arm64 not mapped to holon-darwin-arm64"
grep -q "Holon-0.0.0-test.dmg" "$work/darwin.out" \
    || bad "darwin dry run missing the optional DMG line"
ok "darwin/arm64 maps to holon-darwin-arm64 and shows the DMG"

if HOLON_OS=linux HOLON_ARCH=aarch64 HOLON_DOWNLOAD_BASE="file://$stub_dir" \
    sh "$install_script" --version "$STUB_VERSION" --dry-run >/dev/null 2>&1; then
    bad "linux/aarch64 should be rejected"
else
    ok "linux/aarch64 rejected"
fi

# --- argument validation -------------------------------------------------------

expect_failure "bad --version format is rejected" "must look like" \
    --version "0.9.9" --prefix "$work/out/x"
expect_failure "unknown option is rejected" "unknown option" \
    --wat

# --- failure paths --------------------------------------------------------------

corrupt_dir="$work/release-corrupt"
cp -R "$stub_dir" "$corrupt_dir"
mkdir -p "$work/pkg2"
printf '#!/bin/sh\necho tampered\n' >"$work/pkg2/holon"
tar -czf "$corrupt_dir/$STUB_VERSION/holon-linux-amd64.tar.gz" \
    -C "$work/pkg2" holon
if out="$(HOLON_DOWNLOAD_BASE="file://$corrupt_dir" sh "$install_script" \
    --version "$STUB_VERSION" --prefix "$work/out/corrupt" 2>&1)"; then
    printf '%s\n' "$out" >&2
    bad "checksum mismatch was not detected"
elif printf '%s\n' "$out" | grep -q "sha256 mismatch"; then
    ok "checksum mismatch fails the install"
    [ ! -e "$work/out/corrupt/holon" ] || bad "partial binary left behind on mismatch"
else
    printf '%s\n' "$out" >&2
    bad "mismatch failure output did not mention sha256"
fi

missing_entry_dir="$work/release-missing-entry"
cp -R "$stub_dir" "$missing_entry_dir"
printf '0000000000000000000000000000000000000000000000000000000000000000  ./other-asset.tar.gz\n' \
    >"$missing_entry_dir/$STUB_VERSION/checksums.txt"
HOLON_DOWNLOAD_BASE="file://$missing_entry_dir" \
expect_failure "missing checksum entry fails the install" "no entry for" \
    --version "$STUB_VERSION" --prefix "$work/out/missing"

# --- summary ---------------------------------------------------------------------

echo
echo "install.sh tests: $pass passed, $failed failed"
if [ "$failed" -gt 0 ]; then
    exit 1
fi
