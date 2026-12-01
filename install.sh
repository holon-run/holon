#!/bin/sh
# Holon CLI installer.
# Temporary comment for the installer CI path-filter check.
#
# Install the latest stable holon CLI release:
#
#   curl -fsSL https://get.holon.run/install.sh | sh
#
# Options:
#   --version <tag>   install a specific release tag (vX.Y.Z or vX.Y.Z-beta.N)
#   --prefix <dir>    binary install directory (default: ~/.local/bin)
#   --dry-run         print the plan without downloading or installing
#   --yes             auto-accept the optional macOS app prompt
#   --no-app          skip the macOS menu bar app section entirely
#   --help            print this help
#
# Environment overrides:
#   HOLON_DOWNLOAD_BASE  release download base URL (default:
#                        https://github.com/holon-run/holon/releases/download;
#                        mirrors must mirror the <base>/<tag>/<asset> layout)
#   HOLON_INSTALL_DIR    same as --prefix
#   HOLON_OS             override OS detection (linux | darwin)
#   HOLON_ARCH           override arch detection (x86_64 | aarch64 | arm64)
#
# Design notes:
#   - POSIX sh on purpose: works with `curl | sh` under Ubuntu dash and
#     macOS bash-as-sh.
#   - Never runs sudo. Installs only the `holon` binary; agent templates are
#     discovered from ~/.agents/agent_templates, agent home, or remote
#     template sources, so no extra files must be installed next to it.
#   - Re-running is safe: the binary is replaced atomically and a failed run
#     leaves no partial state behind (temp directory is always cleaned up).
#   - The latest stable tag is resolved from the GitHub releases/latest
#     redirect, which excludes prereleases, so beta trains are never picked
#     by default.
set -eu

REPO="holon-run/holon"
DEFAULT_DOWNLOAD_BASE="https://github.com/${REPO}/releases/download"
LATEST_RELEASE_URL="https://github.com/${REPO}/releases/latest"

version=""
prefix="${HOLON_INSTALL_DIR:-}"
dry_run=no
assume_yes=no
no_app=no

usage() {
    sed -n '2,30p' "$0" 2>/dev/null | sed 's/^# \{0,1\}//'
    exit 0
}

fail() {
    echo "install: error: $*" >&2
    exit 1
}

log() {
    echo "install: $*"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)
            [ "$#" -ge 2 ] || fail "--version requires a value (e.g. --version v0.62.0)"
            version="$2"
            shift 2
            ;;
        --prefix)
            [ "$#" -ge 2 ] || fail "--prefix requires a directory path"
            prefix="$2"
            shift 2
            ;;
        --dry-run)
            dry_run=yes
            shift
            ;;
        --yes)
            assume_yes=yes
            shift
            ;;
        --no-app)
            no_app=yes
            shift
            ;;
        -h | --help)
            usage
            ;;
        *)
            fail "unknown option: $1 (see --help)"
            ;;
    esac
done

# --- platform detection -------------------------------------------------

os="${HOLON_OS:-$(uname -s)}"
arch="${HOLON_ARCH:-$(uname -m)}"

case "$os" in
    Linux) os="linux" ;;
    Darwin) os="darwin" ;;
esac

asset=""
case "${os}:${arch}" in
    linux:x86_64) asset="holon-linux-amd64" ;;
    darwin:x86_64) asset="holon-darwin-amd64" ;;
    darwin:arm64 | darwin:aarch64) asset="holon-darwin-arm64" ;;
    *)
        fail "unsupported platform: ${os} ${arch}.
Prebuilt binaries exist for:
  - linux  x86_64
  - darwin x86_64
  - darwin arm64 / aarch64"
        ;;
esac

case "$arch" in
    arm64) arch="arm64" ;;
    aarch64) arch="arm64" ;;
esac

# --- install directory ---------------------------------------------------

if [ -z "$prefix" ]; then
    [ -n "${HOME:-}" ] || fail "HOME is not set; pass --prefix <dir>"
    prefix="${HOME}/.local/bin"
fi
case "$prefix" in
    '~') prefix="${HOME:-~}" ;;
    '~'/*) prefix="${HOME:-}${prefix#\~}" ;;
esac

# --- version resolution ---------------------------------------------------

valid_tag() {
    case "$1" in
        v[0-9]*.[0-9]*.[0-9]*) return 0 ;;
        *) return 1 ;;
    esac
}

if [ -n "$version" ]; then
    valid_tag "$version" || fail "--version must look like vX.Y.Z (got: $version)"
else
    resolved="$(curl -fsSIL -o /dev/null -w '%{url_effective}' "$LATEST_RELEASE_URL")" \
        || fail "failed to resolve the latest stable release from $LATEST_RELEASE_URL"
    version="${resolved##*/tag/}"
    valid_tag "$version" || fail "could not parse a release tag from: $resolved"
    log "resolved latest stable release: $version"
fi

download_base="${HOLON_DOWNLOAD_BASE:-$DEFAULT_DOWNLOAD_BASE}"
archive_name="${asset}.tar.gz"
archive_url="${download_base}/${version}/${archive_name}"
checksums_url="${download_base}/${version}/checksums.txt"

app_version="${version#v}"
dmg_name="Holon-${app_version}.dmg"
dmg_url="${download_base}/${version}/${dmg_name}"

echo "Holon CLI installer"
echo "  platform:   ${os}/${arch} (${asset})"
echo "  version:    ${version}"
echo "  archive:    ${archive_url}"
echo "  install to: ${prefix}/holon"

if [ "$dry_run" = "yes" ]; then
    if [ "$os" = "darwin" ] && [ "$no_app" = "no" ]; then
        echo "  app (optional): ${dmg_url}"
    fi
    echo "dry run: nothing was downloaded or installed."
    exit 0
fi

# --- checksum helpers -----------------------------------------------------

downloaded_hash() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        fail "no sha256 tool found (need sha256sum or shasum)"
    fi
}

expected_hash() {
    # Strip any path prefix: entries may be recorded as
    # "HASH  ./holon-linux-amd64.tar.gz" or "HASH  dist/holon-....tar.gz".
    awk -v wanted="$1" '
        {
            file = $2
            sub(/^.*\//, "", file)
            if (file == wanted) {
                print $1
                exit
            }
        }
    ' "$2"
}

verify_archive() {
    expected="$(expected_hash "$archive_name" "$tmpdir/checksums.txt")"
    if [ -z "$expected" ]; then
        fail "checksums.txt has no entry for ${archive_name}"
    fi
    actual="$(downloaded_hash "$tmpdir/$archive_name")"
    if [ "$expected" != "$actual" ]; then
        fail "sha256 mismatch for ${archive_name}:
  expected ${expected}
  actual   ${actual}"
    fi
    log "sha256 verified for ${archive_name}"
}

# --- download, verify, install --------------------------------------------

tmpdir="$(mktemp -d 2>/dev/null)" || fail "mktemp failed"
cleanup() {
    rm -rf "$tmpdir"
}
trap cleanup EXIT INT TERM

curl -fsSL --retry 3 -o "$tmpdir/$archive_name" "$archive_url" \
    || fail "failed to download ${archive_url}"
curl -fsSL --retry 3 -o "$tmpdir/checksums.txt" "$checksums_url" \
    || fail "failed to download ${checksums_url}"

verify_archive

tar -xzf "$tmpdir/$archive_name" -C "$tmpdir" \
    || fail "failed to extract ${archive_name}"
[ -f "$tmpdir/holon" ] || fail "${archive_name} does not contain a holon binary"

mkdir -p "$prefix" || fail "cannot create install directory: $prefix"
chmod 755 "$tmpdir/holon"
if ! mv -f "$tmpdir/holon" "$prefix/holon" 2>/dev/null; then
    fail "cannot write ${prefix}/holon (permission denied?); rerun with --prefix <writable-dir>"
fi
log "installed ${prefix}/holon"

path_has_prefix() {
    case ":${PATH}:" in
        *:"$1":*) return 0 ;;
        *) return 1 ;;
    esac
}

if ! path_has_prefix "$prefix"; then
    echo
    echo "install: ${prefix} is not on your PATH. Add it to your shell profile:"
    path_hint="${prefix}"
    path_hint_home=
    if [ -n "${HOME:-}" ] && [ "${prefix#"$HOME"/}" != "$prefix" ]; then
        # Keep the $HOME reference expandable, but quote the literal suffix.
        path_hint_home="\$HOME/"
        path_hint="${prefix#"$HOME"/}"
    fi
    # Escape characters that are special inside double quotes.
    path_hint=$(printf '%s' "$path_hint" | sed 's/["$`\\]/\\&/g')
    printf '  export PATH="%s:%s"\n' "${path_hint_home}${path_hint}" "\$PATH" >&2
fi

echo
echo "install: done. Verify with:"
echo "  ${prefix}/holon --version"

# --- optional macOS menu bar app -------------------------------------------

if [ "$os" != "darwin" ] || [ "$no_app" = "yes" ]; then
    exit 0
fi

echo
cask_available=no
if command -v brew >/dev/null 2>&1 && brew info --cask holon >/dev/null 2>&1; then
    cask_available=yes
fi

if [ "$cask_available" = "yes" ]; then
    # Operator decision (2026-11-29): when the Homebrew cask is available the
    # script only prints the command; it never installs the app itself.
    echo "install: Holon.app can be installed and kept up to date via Homebrew:"
    echo "  brew install --cask holon"
    exit 0
fi

want_app="$assume_yes"
if [ "$want_app" = "no" ] && [ -t 1 ] && [ -e /dev/tty ]; then
    printf 'install: also install the Holon.app menu bar app from %s? [y/N] ' "$dmg_name"
    if read -r answer < /dev/tty; then
        case "$answer" in
            y | Y | yes | YES) want_app=yes ;;
        esac
    fi
fi

if [ "$want_app" = "no" ]; then
    echo "install: skipping Holon.app (non-interactive run; rerun with --yes, or install"
    echo "  the DMG manually from https://github.com/${REPO}/releases/tag/${version})"
    exit 0
fi

echo "install: downloading ${dmg_name}..."
curl -fsSL --retry 3 -o "$tmpdir/$dmg_name" "$dmg_url" \
    || fail "failed to download ${dmg_url}"
curl -fsSL --retry 3 -o "$tmpdir/$dmg_name.sha256" "${dmg_url}.sha256" \
    || fail "failed to download ${dmg_url}.sha256"

expected="$(awk '{print $1}' "$tmpdir/$dmg_name.sha256")"
actual="$(downloaded_hash "$tmpdir/$dmg_name")"
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
    fail "sha256 mismatch for ${dmg_name} (expected ${expected}, got ${actual})"
fi
log "sha256 verified for ${dmg_name}"

mount_point="$(hdiutil attach -nobrowse -readonly -quiet "$tmpdir/$dmg_name" | tail -n 1 | awk -F '\t' '{print $NF}')"
if [ -z "$mount_point" ] || [ ! -d "$mount_point" ]; then
    echo "install: error: could not mount ${dmg_name}. Open it manually and drag Holon.app to /Applications." >&2
    exit 1
fi

app_src="${mount_point}/Holon.app"
if [ ! -d "$app_src" ]; then
    hdiutil detach "$mount_point" -quiet >/dev/null 2>&1 || true
    echo "install: error: Holon.app not found inside the DMG. Install it manually." >&2
    exit 1
fi

app_dest="/Applications"
if ! ditto "$app_src" "${app_dest}/Holon.app.staged" 2>/dev/null; then
    app_dest="${HOME}/Applications"
    mkdir -p "$app_dest" || fail "cannot create ${app_dest}"
    if ! ditto "$app_src" "${app_dest}/Holon.app.staged"; then
        rm -rf "${app_dest}/Holon.app.staged" 2>/dev/null || true
        hdiutil detach "$mount_point" -quiet >/dev/null 2>&1 || true
        echo "install: error: failed to copy Holon.app. Open the DMG manually and drag it to /Applications." >&2
        exit 1
    fi
fi
rm -rf "${app_dest}/Holon.app" 2>/dev/null || true
mv "${app_dest}/Holon.app.staged" "${app_dest}/Holon.app" \
    || fail "failed to place Holon.app in ${app_dest}"
hdiutil detach "$mount_point" -quiet >/dev/null 2>&1 || true
if [ -d "${app_dest}/Holon.app" ]; then
    log "installed ${app_dest}/Holon.app (updates are handled by Sparkle)"
else
    rm -rf "${app_dest}/Holon.app.staged" 2>/dev/null || true
    echo "install: error: failed to place Holon.app. Open the DMG manually and drag it to /Applications." >&2
    exit 1
fi
