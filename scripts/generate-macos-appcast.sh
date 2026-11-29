#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 <archives-dir> <download-url-prefix> <release-dmg-filename>" >&2
  exit 2
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
archives_dir="$1"
download_url_prefix="$2"
release_dmg="$3"
appcast="$archives_dir/appcast.xml"
tool="$repo_root/apps/macos/HolonMenu/.build/artifacts/sparkle/Sparkle/bin/generate_appcast"

[[ -x "$tool" ]] || {
  echo "Sparkle generate_appcast is unavailable; run swift build for apps/macos/HolonMenu first" >&2
  exit 1
}
[[ -n "${HOLON_SPARKLE_PRIVATE_KEY:-}" ]] || {
  echo "HOLON_SPARKLE_PRIVATE_KEY is required to sign the appcast" >&2
  exit 1
}

# Don't reuse an earlier appcast if this release cannot be signed.
rm -f "$appcast"
printf '%s' "$HOLON_SPARKLE_PRIVATE_KEY" |
  "$tool" \
    --ed-key-file - \
    --download-url-prefix "$download_url_prefix" \
    --maximum-versions 3 \
    --maximum-deltas 2 \
    -o "$appcast" \
    "$archives_dir"

# Sparkle may warn and emit an XML file without signing the expected enclosure
# (e.g. the app's public key does not match the signing key). Fail the release.
python3 - "$appcast" "$archives_dir/$release_dmg" "${download_url_prefix%/}/$release_dmg" <<'PY'
import base64
import binascii
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

appcast, dmg, download_url = sys.argv[1:]
ed_signature = "{http://www.andymatuschak.org/xml-namespaces/sparkle}edSignature"
enclosures = [
    item for item in ET.parse(appcast).findall("./channel/item/enclosure")
    if item.get("url") == download_url
]
try:
    valid = (
        len(enclosures) == 1
        and enclosures[0].get("length") == str(Path(dmg).stat().st_size)
        and len(base64.b64decode(enclosures[0].get(ed_signature, ""), validate=True)) == 64
    )
except binascii.Error:
    valid = False
if not valid:
    sys.exit(f"Missing valid Sparkle signature metadata for {Path(dmg).name} in appcast.xml")
PY

echo "$appcast"
