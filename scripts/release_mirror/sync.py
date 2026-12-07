"""Versioned mirror contract and publication ordering, independent of storage."""

from __future__ import annotations

import hashlib
import json
import re
from contextlib import AbstractContextManager
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Protocol


TAG = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
SHA256 = re.compile(r"[0-9a-f]{64}")
LATEST = "releases/latest.json"
IMMUTABLE_CACHE = "public, max-age=31536000, immutable"
POINTER_CACHE = "public, no-cache, max-age=0, must-revalidate"


class MirrorError(Exception):
    """A safe, actionable error containing no upstream payload or credentials."""


class UnknownCommit(Exception):
    """The origin may have applied the atomic pointer replacement."""


class PointerWriter(Protocol):
    def read(self) -> bytes | None: ...

    def replace(self, content: bytes) -> None: ...


class Origin(Protocol):
    def put_fixed(self, key: str, source: Path) -> None:
        """Create only, or accept identical bytes; never overwrite."""

    def fingerprint(self, key: str) -> tuple[int, str] | None:
        """Return size and SHA-256 from origin bytes, not cached metadata."""

    def pointer_writer(self) -> AbstractContextManager[PointerWriter]:
        """Hold proven exclusive write authority through compare, write and read-back.

        If exclusivity cannot be established, raise without issuing write authority.
        """


@dataclass(frozen=True)
class Asset:
    name: str
    kind: str
    platform: str
    arch: str


def version(tag):
    match = TAG.fullmatch(tag) if isinstance(tag, str) else None
    if not match:
        raise MirrorError("release selection: expected a stable vX.Y.Z tag")
    return tuple(map(int, match.groups()))


def utc_timestamp(value):
    if not isinstance(value, str) or not re.fullmatch(
        r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,6})?Z", value
    ):
        raise MirrorError("release selection: expected a UTC publication timestamp")
    try:
        return datetime.fromisoformat(value.removesuffix("Z") + "+00:00")
    except ValueError:
        raise MirrorError("release selection: invalid UTC timestamp") from None


def assets_for(tag):
    version(tag)
    dmg = f"Holon-{tag[1:]}.dmg"
    android = f"holon-android-{tag}"
    # Exact allowlist: no appcast.xml, .aab or upstream .json.
    return sorted(
        (
            Asset("holon-linux-amd64.tar.gz", "cli", "linux", "amd64"),
            Asset("holon-darwin-amd64.tar.gz", "cli", "macos", "amd64"),
            Asset("holon-darwin-arm64.tar.gz", "cli", "macos", "arm64"),
            Asset(dmg, "dmg", "macos", "universal"),
            Asset(f"{android}.apk", "apk", "android", "any"),
            Asset("install.sh", "installer", "any", "any"),
            Asset("checksums.txt", "checksum", "any", "any"),
            Asset("install.sh.sha256", "checksum", "any", "any"),
            Asset(f"{dmg}.sha256", "checksum", "macos", "universal"),
            Asset(f"{android}.sha256", "checksum", "android", "any"),
        ),
        key=lambda asset: asset.name,
    )


def fixed_key(tag, name):
    return f"releases/download/{tag}/{name}"


def is_fixed_key(key):
    parts = key.split("/")
    return (
        len(parts) == 4
        and parts[:2] == ["releases", "download"]
        and TAG.fullmatch(parts[2]) is not None
        and (parts[3] == "manifest.json" or parts[3] in {a.name for a in assets_for(parts[2])})
    )


def response_cache_control(key, status):
    if status == 404:
        return "no-store"
    if status in (200, 206, 304):
        if key == LATEST:
            return POINTER_CACHE
        if is_fixed_key(key):
            return IMMUTABLE_CACHE
    return "no-store"


def fingerprint(path):
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            size += len(chunk)
            digest.update(chunk)
    return size, digest.hexdigest()


def checksum_entries(path, names):
    entries = {}
    with path.open(encoding="utf-8") as lines:
        for line in lines:
            match = re.fullmatch(r"([0-9A-Fa-f]{64}) [ *](.+)", line.rstrip("\n"))
            if not match:
                raise MirrorError(f"asset verification: malformed {path.name}")
            sha, name = match.groups()
            name = name.removeprefix("./")
            # The publisher records these two SHA sums with build-directory prefixes.
            if path.name == "install.sh.sha256":
                name = name.removeprefix("dist-artifacts/")
            elif path.name.endswith(".dmg.sha256"):
                name = name.removeprefix("dist/")
            if name in names:
                if name in entries:
                    raise MirrorError(f"asset verification: duplicate entry in {path.name}")
                entries[name] = sha.lower()
    if entries.keys() != names:
        raise MirrorError(f"asset verification: missing entries in {path.name}")
    return entries


def verified_assets(tag, directory):
    assets = assets_for(tag)
    digests = {}
    try:
        for asset in assets:
            size, sha = fingerprint(directory / asset.name)
            if size <= 0:
                raise MirrorError(f"asset verification: empty {asset.name}")
            digests[asset.name] = (size, sha)
        dmg = f"Holon-{tag[1:]}.dmg"
        android = f"holon-android-{tag}"
        payloads = {a.name for a in assets if a.kind in {"cli", "dmg", "apk"}}
        for checksum, names in (
            ("checksums.txt", payloads),
            ("install.sh.sha256", {"install.sh"}),
            (f"{dmg}.sha256", {dmg}),
            (f"{android}.sha256", {f"{android}.apk"}),
        ):
            for name, sha in checksum_entries(directory / checksum, names).items():
                if digests[name][1] != sha:
                    raise MirrorError(f"asset verification: SHA-256 mismatch for {name}")
    except FileNotFoundError:
        raise MirrorError("asset verification: required asset is missing") from None
    except UnicodeError:
        raise MirrorError("asset verification: invalid checksum encoding") from None
    return [
        {
            "name": a.name,
            "kind": a.kind,
            "platform": a.platform,
            "arch": a.arch,
            "size": digests[a.name][0],
            "sha256": digests[a.name][1],
        }
        for a in assets
    ]


def json_bytes(value):
    return (json.dumps(value, separators=(",", ":"), sort_keys=True) + "\n").encode()


def read_pointer(content):
    try:
        pointer = json.loads(content)
        if (
            not isinstance(pointer, dict)
            or pointer.keys() != {"schema_version", "tag", "manifest_sha256"}
            or type(pointer["schema_version"]) is not int
            or pointer["schema_version"] != 1
            or not isinstance(pointer["manifest_sha256"], str)
            or not SHA256.fullmatch(pointer["manifest_sha256"])
        ):
            raise ValueError
        return pointer, version(pointer["tag"])
    except (ValueError, UnicodeError, MirrorError):
        raise MirrorError("latest: invalid origin pointer; no replacement attempted") from None


def publish(tag, published_at, directory, origin: Origin):
    candidate_version = version(tag)
    utc_timestamp(published_at)
    entries = verified_assets(tag, directory)  # No origin writes before this succeeds.
    for asset in entries:
        key = fixed_key(tag, asset["name"])
        origin.put_fixed(key, directory / asset["name"])
    for asset in entries:
        key = fixed_key(tag, asset["name"])
        if origin.fingerprint(key) != (asset["size"], asset["sha256"]):
            raise MirrorError(f"origin verification: read-back mismatch for {asset['name']}")

    manifest = directory / "manifest.json"
    manifest.write_bytes(json_bytes({
        "schema_version": 1, "tag": tag, "published_at": published_at, "assets": entries
    }))
    manifest_size, manifest_hash = fingerprint(manifest)
    key = fixed_key(tag, manifest.name)
    origin.put_fixed(key, manifest)
    if origin.fingerprint(key) != (manifest_size, manifest_hash):
        raise MirrorError("origin verification: manifest read-back mismatch")

    candidate = {"schema_version": 1, "tag": tag, "manifest_sha256": manifest_hash}
    encoded = json_bytes(candidate)
    with origin.pointer_writer() as writer:
        current = writer.read()  # Origin, under exclusive authority, never a CDN read.
        if current is not None:
            pointer, current_version = read_pointer(current)
            if current_version == candidate_version:
                if pointer != candidate:
                    raise MirrorError("latest: same tag has a different manifest")
                return "unchanged"
            previous = origin.fingerprint(fixed_key(pointer["tag"], manifest.name))
            if previous is None or previous[1] != pointer["manifest_sha256"]:
                raise MirrorError("latest: current pointer does not match its origin manifest")
            if current_version > candidate_version:
                return "backfilled"
        try:
            writer.replace(encoded)
        except UnknownCommit:
            # A lost receipt is not a reason to retry the write or restore the old bytes.
            if writer.read() != encoded:
                raise MirrorError("latest: write outcome not confirmed; inspect origin and rerun") from None
        else:
            if writer.read() != encoded:
                raise MirrorError("latest: pointer read-back did not confirm replacement")
        return "advanced"
