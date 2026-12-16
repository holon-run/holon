#!/usr/bin/env python3
"""Validate the checked-in connector catalog without compiling the runtime.

Checks the declarative data under ``connectors/``:

- directory and file layout (ids, stable three-part versions, no symlinks,
  no path traversal, no undeclared or missing files)
- manifest identity (declared id/version must match the directory)
- manifest fields against ``connectors/connector.schema.json`` rules
- protocol-specific shape: OpenAPI 3 definitions need a single-document API
  schema with at least one operation; ``mcp`` definitions declare a stdio
  transport, a trusted plugin id with an exact plugin version, typed config,
  credential slots, and required permissions instead of an API schema
- protocol fixity and closed capabilities: a connector id keeps one protocol
  across all of its versions (switching requires a new id), and required
  capabilities are closed per protocol (openapi3 may require only ``http``
  and ``openapi3``; ``mcp`` requires exactly ``mcp`` and ``mcp-stdio``)
- credential-like fields must not appear anywhere in a definition
- catalog definitions never carry commands, scripts, arguments, download
  URLs, or environment variables; the host resolves plugins through its own
  built-in audited mapping

With ``--base <git-ref>`` it additionally rejects history rewrites: every
``connectors/<id>/<version>/`` file that exists at the base ref must still
exist with byte-identical content, so released versions are immutable and a
same version can never be overwritten with different content.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import re
import subprocess
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "connectors"
FORMAT_VERSION = 1
CONNECTOR_ID = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
VERSION = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
ALLOWED_ROOT_FILES = {"connector.schema.json", "index.schema.json", "README.md"}
COMMON_MANIFEST_KEYS = {
    "formatVersion", "id", "version", "name", "summary", "description",
    "protocol", "icon", "requires",
}
OPENAPI_MANIFEST_KEYS = COMMON_MANIFEST_KEYS | {"baseUrl", "apiSchema", "auth"}
MCP_MANIFEST_KEYS = COMMON_MANIFEST_KEYS | {
    "transport", "plugin", "config", "credentials", "permissions",
}
PROTOCOLS = {"openapi3", "mcp"}
TRANSPORTS = {"stdio"}
AUTH_TYPES = {"none", "bearer", "basic", "headers"}
RESERVED_HEADERS = set("""
    host content-length transfer-encoding connection upgrade te trailer proxy-authorization
    accept accept-encoding cookie content-type content-encoding expect keep-alive proxy-connection
    proxy-authenticate user-agent via forwarded
""".split())
RESERVED_FIELDS = {"secret", "material", "token", "username", "password", "access_token", "refresh_token"}
OPENAPI3_CAPABILITIES = {"http", "openapi3"}
MCP_CAPABILITIES = {"mcp", "mcp-stdio"}
KNOWN_PERMISSIONS = {"tools", "resources", "prompts"}
CONFIG_TYPES = {"string", "integer", "boolean", "enum"}
CAPABILITY = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
BASE_URL = re.compile(r"^https://[a-z0-9.-]+(?::[0-9]+)?(?:/[A-Za-z0-9._~/-]*)?$")
RELATIVE_PATH = re.compile(r"^[A-Za-z0-9._-]+(?:/[A-Za-z0-9._-]+)*$")
IDENTIFIER = re.compile(r"[a-zA-Z][a-zA-Z0-9_]{0,63}")
INTEGER = re.compile(r"-?[0-9]+")
# A definition distributes declarative data only. The host resolves an MCP
# plugin through its built-in audited mapping, so the catalog must never
# carry executable or download declarations; unknown keys in this set fail
# with an explicit command-injection error instead of a generic one.
FORBIDDEN_MANIFEST_KEYS = {
    "command", "cmd", "script", "shell", "exec", "executable", "binary",
    "args", "argv", "env", "environment", "url", "download", "downloadUrl",
    "install", "installer", "npm", "npx", "package", "image", "container",
    "pull", "path",
}
CREDENTIAL_KEY = re.compile(
    r"(?i)^(?:.*[_-])?(?:secret|password|passwd|token|api[_-]?key|access[_-]?key|"
    r"private[_-]?key|credential)(?:s|_id)?$"
)


def load_yaml_subset():
    spec = importlib.util.spec_from_file_location(
        "yaml_subset", ROOT / "scripts/yaml_subset.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


YAML = load_yaml_subset()


def fail(location: str, message: str) -> None:
    raise ValueError(f"{location}: {message}")


def require_text(value, location: str, field: str, *, nonempty=True) -> str:
    if not isinstance(value, str):
        fail(location, f"{field} must be a string")
    if nonempty and not value.strip():
        fail(location, f"{field} must not be empty")
    if any(ord(character) < 32 for character in value):
        fail(location, f"{field} must not contain control characters")
    if "\n" in value or "\r" in value:
        fail(location, f"{field} must be single-line")
    return value


def validate_relative_path(value, location: str, field: str) -> Path:
    require_text(value, location, field)
    if not RELATIVE_PATH.match(value):
        fail(location, f"{field} must be a relative path without traversal: {value}")
    if any(part in {"", ".", ".."} for part in value.split("/")):
        fail(location, f"{field} must not contain empty, '.', or '..' segments")
    if "\\" in value:
        fail(location, f"{field} must use forward slashes only")
    return Path(value)


def scan_credentials(node, location: str, allowed_containers=frozenset()) -> None:
    if isinstance(node, dict):
        for key, value in node.items():
            if (isinstance(key, str) and key not in allowed_containers
                    and CREDENTIAL_KEY.match(key)):
                fail(location, f"credential-like field is not allowed in a definition: {key}")
            scan_credentials(value, location, allowed_containers)
    elif isinstance(node, list):
        for item in node:
            scan_credentials(item, location, allowed_containers)


def validate_auth(auth, location: str) -> None:
    if not isinstance(auth, dict) or not isinstance(auth.get("type"), str) or auth["type"] not in AUTH_TYPES:
        fail(location, "unsupported auth type")
    if auth["type"] != "headers":
        if set(auth) != {"type"}:
            fail(location, "unexpected auth field")
        return
    if set(auth) != {"type", "fields", "headers"}:
        fail(location, "expected auth fields and headers")
    fields, headers = auth["fields"], auth["headers"]
    if (not isinstance(fields, list) or not isinstance(headers, list)
            or not 1 <= len(fields) == len(headers) <= 16):
        fail(location, "expected one auth field per header")
    unused = set()
    for field in fields:
        if not isinstance(field, dict) or set(field) != {"name", "sensitive"}:
            fail(location, "invalid auth field")
        name = field["name"]
        if (not isinstance(name, str) or not re.fullmatch(r"[a-zA-Z][a-zA-Z0-9_]{0,63}", name)
                or field["sensitive"] != "true" or name in unused or name in RESERVED_FIELDS):
            fail(location, "invalid or duplicate auth field")
        unused.add(name)
    seen = set()
    for header in headers:
        if not isinstance(header, dict) or set(header) != {"name", "template"}:
            fail(location, "invalid auth header")
        name = require_text(header["name"], location, "auth header").lower()
        if (not re.fullmatch(r"[!#$%&'*+.^_`|~0-9a-z-]+", name)
                or name in seen or name in RESERVED_HEADERS or name.startswith("x-forwarded-")):
            fail(location, "invalid, reserved or duplicate auth header")
        seen.add(name)
        prefix = "Bearer " if name == "authorization" else ""
        template = require_text(header["template"], location, "auth header template")
        match = re.fullmatch(prefix + r"\{\{([A-Za-z0-9_]+)\}\}", template)
        if not match or match[1] not in unused:
            fail(location, "invalid auth header template")
        unused.remove(match[1])


def reject_forbidden_keys(keys, location: str, subject: str) -> None:
    forbidden = sorted(key for key in keys if key in FORBIDDEN_MANIFEST_KEYS)
    if forbidden:
        fail(location, f"{subject} must not declare command, script, argument, "
             f"environment, or download fields: {', '.join(forbidden)}")


def validate_plugin(plugin, location: str) -> None:
    if not isinstance(plugin, dict):
        fail(location, "plugin must be a mapping")
    extra = set(plugin) - {"id", "version"}
    reject_forbidden_keys(extra, location, "plugin")
    if extra:
        fail(location, "plugin must declare exactly an id and a version")
    for field in ("id", "version"):
        if field not in plugin:
            fail(location, f"plugin is missing required field: {field}")
    if not CONNECTOR_ID.match(str(plugin["id"])):
        fail(location, "plugin id must match " + CONNECTOR_ID.pattern)
    if not VERSION.match(str(plugin["version"])):
        fail(location, "plugin version must be an exact three-part number "
             "(floating versions are not allowed)")


def validate_config(fields, location: str) -> None:
    if not isinstance(fields, list) or not fields:
        fail(location, "config must be a non-empty list of typed fields")
    seen = set()
    for field in fields:
        if not isinstance(field, dict):
            fail(location, "config field must be a mapping")
        extra = set(field) - {"name", "type", "values", "default"}
        reject_forbidden_keys(extra, location, "config field")
        if extra:
            fail(location, "config field supports only name, type, values, and default")
        for required in ("name", "type"):
            if required not in field:
                fail(location, f"config field is missing required key: {required}")
        name, kind = field["name"], field["type"]
        if (not isinstance(name, str) or not IDENTIFIER.fullmatch(name)
                or name in seen or name in RESERVED_FIELDS):
            fail(location, "invalid, reserved, or duplicate config field name")
        seen.add(name)
        if kind not in CONFIG_TYPES:
            fail(location, f"unknown config field type {kind!r} (allowed: {sorted(CONFIG_TYPES)})")
        values = field.get("values")
        if kind == "enum":
            if (not isinstance(values, list) or not values
                    or any(not isinstance(value, str) or not value.strip() for value in values)
                    or len(set(values)) != len(values)):
                fail(location, f"enum config field {name!r} must declare unique non-empty values")
        elif values not in (None, ""):
            fail(location, f"config field {name!r} must declare values only for enum type")
        if "default" in field:
            default = field["default"]
            require_text(default, location, "config field default")
            if kind == "boolean" and default not in ("true", "false"):
                fail(location, f"boolean config field {name!r} default must be true or false")
            if kind == "integer" and not INTEGER.fullmatch(default):
                fail(location, f"integer config field {name!r} default must be an integer")
            if kind == "enum" and default not in values:
                fail(location, f"enum config field {name!r} default must be one of its values")


def validate_credential_slots(slots, location: str) -> None:
    if not isinstance(slots, list) or not slots:
        fail(location, "credentials must be a non-empty list of slots")
    seen = set()
    for slot in slots:
        if not isinstance(slot, dict):
            fail(location, "credential slot must be a mapping")
        extra = set(slot) - {"name", "sensitive"}
        reject_forbidden_keys(extra, location, "credential slot")
        if extra:
            fail(location, "credential slot supports only name and sensitive")
        for required in ("name", "sensitive"):
            if required not in slot:
                fail(location, f"credential slot is missing required key: {required}")
        name = slot["name"]
        if (not isinstance(name, str) or not IDENTIFIER.fullmatch(name)
                or slot["sensitive"] != "true" or name in seen or name in RESERVED_FIELDS):
            fail(location, "invalid, reserved, or duplicate credential slot")
        seen.add(name)


def validate_permissions(permissions, location: str) -> None:
    if not isinstance(permissions, list) or not permissions:
        fail(location, "permissions must be a non-empty list")
    seen = set()
    for permission in permissions:
        require_text(permission, location, "permissions item")
        if permission not in KNOWN_PERMISSIONS:
            fail(location, f"unknown permission {permission!r} (allowed: {sorted(KNOWN_PERMISSIONS)})")
        if permission in seen:
            fail(location, f"duplicate permission: {permission}")
        seen.add(permission)


def validate_manifest(manifest: dict, connector_id: str, version: str) -> None:
    location = f"connectors/{connector_id}/{version}/connector.yaml"
    if not isinstance(manifest, dict):
        fail(location, "manifest must be a mapping")
    if manifest.get("protocol") not in PROTOCOLS:
        protocol = manifest.get("protocol")
        if isinstance(protocol, str) and protocol:
            fail(location, f"unsupported protocol {protocol!r} (allowed: {sorted(PROTOCOLS)})")
        fail(location, f"protocol must be one of {sorted(PROTOCOLS)}")
    allowed = OPENAPI_MANIFEST_KEYS if manifest["protocol"] == "openapi3" else MCP_MANIFEST_KEYS
    unknown = sorted(set(manifest) - allowed)
    reject_forbidden_keys(unknown, location, "manifest")
    if unknown:
        fail(location, f"unknown manifest fields: {', '.join(unknown)}")
    required = ["formatVersion", "id", "version", "name", "summary", "protocol", "requires"]
    if manifest["protocol"] == "openapi3":
        required += ["baseUrl", "apiSchema", "auth"]
    else:
        required += ["transport", "plugin"]
    for field in required:
        if field not in manifest:
            fail(location, f"missing required field: {field}")
    if manifest["formatVersion"] != str(FORMAT_VERSION):
        fail(location, f"formatVersion must be {FORMAT_VERSION}")
    if manifest["id"] != connector_id:
        fail(location, f"manifest id {manifest['id']!r} does not match directory id {connector_id!r}")
    if manifest["version"] != version:
        fail(location, f"manifest version {manifest['version']!r} does not match directory version {version!r}")
    if not CONNECTOR_ID.match(str(manifest["id"])):
        fail(location, "id must match " + CONNECTOR_ID.pattern)
    if not VERSION.match(str(manifest["version"])):
        fail(location, "version must be a stable three-part number")
    require_text(manifest["name"], location, "name")
    require_text(manifest["summary"], location, "summary")
    if manifest["protocol"] == "openapi3":
        require_text(manifest["baseUrl"], location, "baseUrl")
        if not BASE_URL.match(manifest["baseUrl"]):
            fail(location, "baseUrl must be an https:// URL restricted to the catalog character set")
        validate_relative_path(manifest["apiSchema"], location, "apiSchema")
        if manifest["apiSchema"] == "connector.yaml":
            fail(location, "apiSchema must not reference the manifest itself")
        validate_auth(manifest["auth"], location)
    else:
        if manifest["transport"] not in TRANSPORTS:
            fail(location, f"unsupported transport {manifest['transport']!r} (allowed: {sorted(TRANSPORTS)})")
        validate_plugin(manifest["plugin"], location)
        if "config" in manifest:
            validate_config(manifest["config"], location)
        if "credentials" in manifest:
            validate_credential_slots(manifest["credentials"], location)
        if "permissions" in manifest:
            validate_permissions(manifest["permissions"], location)
    description = manifest.get("description", "README.md")
    validate_relative_path(description, location, "description")
    if description == "connector.yaml":
        fail(location, "description must not reference the manifest itself")
    if "icon" in manifest:
        validate_relative_path(manifest["icon"], location, "icon")

    requires = manifest["requires"]
    if not isinstance(requires, dict):
        fail(location, "requires must be a mapping")
    if set(requires) - {"capabilities"}:
        fail(location, "requires supports only 'capabilities'")
    capabilities = requires.get("capabilities")
    if not isinstance(capabilities, list) or not capabilities:
        fail(location, "requires.capabilities must be a non-empty list")
    allowed = OPENAPI3_CAPABILITIES if manifest["protocol"] == "openapi3" else MCP_CAPABILITIES
    seen = set()
    for capability in capabilities:
        require_text(capability, location, "requires.capabilities item")
        if not CAPABILITY.match(capability):
            fail(location, f"invalid capability name: {capability}")
        if capability not in allowed:
            fail(location, f"capability {capability!r} is not allowed for "
                 f"{manifest['protocol']} definitions (allowed: {sorted(allowed)})")
        if capability in seen:
            fail(location, f"duplicate capability: {capability}")
        seen.add(capability)
    if manifest["protocol"] == "mcp" and seen != MCP_CAPABILITIES:
        fail(location, f"mcp definitions must require exactly the capabilities "
             f"{sorted(MCP_CAPABILITIES)}")
    scan_credentials(manifest, location,
                     {"credentials"} if manifest["protocol"] == "mcp" else frozenset())


def validate_api_schema(document, location: str) -> None:
    if not isinstance(document, dict):
        fail(location, "API schema must be a mapping")
    scan_credentials(document, location)
    openapi = document.get("openapi")
    if not isinstance(openapi, str) or not openapi.startswith("3."):
        fail(location, "API schema must declare a single OpenAPI 3 document (openapi: 3.x)")
    paths = document.get("paths")
    if not isinstance(paths, dict) or not paths:
        fail(location, "API schema must declare at least one path")
    operations = 0
    for path, item in paths.items():
        if not isinstance(path, str) or not path.startswith("/"):
            fail(location, f"path keys must start with '/': {path!r}")
        if not isinstance(item, dict):
            fail(location, f"path item must be a mapping: {path}")
        for method in ("get", "put", "post", "delete", "options", "head", "patch"):
            if method in item:
                operation = item[method]
                if not isinstance(operation, dict):
                    fail(location, f"{method.upper()} {path}: operation must be a mapping")
                if "operationId" not in operation:
                    fail(location, f"{method.upper()} {path}: missing operationId")
                operations += 1
    if not operations:
        fail(location, "API schema declares no operations")


def check_no_symlinks(directory: Path) -> None:
    for path in sorted(directory.rglob("*")):
        if path.is_symlink():
            fail(str(path), "symlinks are not allowed in the connector catalog")


def validate_version_dir(version_dir: Path, connector_id: str, version: str) -> dict:
    location = f"connectors/{connector_id}/{version}"
    if not VERSION.match(version):
        fail(location, "directory name must be a stable three-part version")
    manifest_path = version_dir / "connector.yaml"
    if manifest_path.is_symlink() or not manifest_path.is_file():
        fail(location, "missing non-symlink connector.yaml")
    manifest = YAML.parse_file(manifest_path)
    validate_manifest(manifest, connector_id, version)
    description = manifest.get("description", "README.md")
    api_schema = manifest["apiSchema"] if manifest["protocol"] == "openapi3" else None
    declared = {"connector.yaml", str(description)}
    declared.update({str(api_schema)} if api_schema else set())
    if "icon" in manifest:
        declared.add(str(manifest["icon"]))
    for reference in declared - {"connector.yaml"}:
        target = version_dir / reference
        if target.is_symlink() or not target.is_file():
            fail(f"{location}/{reference}", "referenced file is missing")
        if target.resolve().parent != version_dir.resolve():
            fail(f"{location}/{reference}", "referenced file escapes the version directory")
    for path in sorted(version_dir.rglob("*")):
        if path.is_dir():
            fail(str(path), "subdirectories inside a version directory are not allowed")
        relative = path.relative_to(version_dir).as_posix()
        if relative not in declared:
            fail(f"{location}/{relative}", "file is not declared by connector.yaml")
    if api_schema:
        schema_document = YAML.parse_file(version_dir / str(api_schema))
        validate_api_schema(schema_document, f"{location}/{api_schema}")
    return manifest


def validate_catalog(catalog: Path = CATALOG) -> dict:
    if catalog.is_symlink() or not catalog.is_dir():
        fail(str(catalog), "connector catalog directory is missing")
    check_no_symlinks(catalog)
    schema_path = catalog / "connector.schema.json"
    if not schema_path.is_file():
        fail(str(schema_path), "connector.schema.json is required")
    connectors = {}
    for entry in sorted(catalog.iterdir()):
        if entry.name in ALLOWED_ROOT_FILES:
            continue
        if not entry.is_dir():
            fail(str(entry), "only connector id directories and known files may exist at the catalog root")
        if not CONNECTOR_ID.match(entry.name):
            fail(str(entry), "invalid connector directory id")
        versions = {}
        for version_dir in sorted(entry.iterdir()):
            versions[version_dir.name] = validate_version_dir(version_dir, entry.name, version_dir.name)
        if not versions:
            fail(str(entry), "connector declares no versions")
        connectors[entry.name] = versions
    if not connectors:
        fail(str(catalog), "connector catalog is empty")
    for connector_id, versions in connectors.items():
        protocols = {manifest["protocol"] for manifest in versions.values()}
        if len(protocols) > 1:
            switched = ", ".join(
                f"{version}={manifest['protocol']}"
                for version, manifest in sorted(versions.items()))
            fail(f"connectors/{connector_id}",
                 f"connector id {connector_id!r} switches protocol across versions "
                 f"({switched}); an id keeps one protocol for every version, so "
                 f"publish the new protocol under a new id")
    return connectors


def catalog_files_at(ref: str) -> dict:
    output = subprocess.run(
        ["git", "ls-tree", "-r", "--name-only", ref, "--", "connectors"],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout.splitlines()
    files = {}
    for relative in output:
        path = Path(relative)
        if len(path.parts) < 4:
            continue  # root-level files (schema, README) may evolve
        blob = subprocess.run(
            ["git", "cat-file", "blob", f"{ref}:{relative}"],
            cwd=ROOT, check=True, capture_output=True,
        ).stdout
        files[relative] = blob
    return files


def validate_history(base: str) -> None:
    base_files = catalog_files_at(base)
    head_files = catalog_files_at("HEAD")
    errors = []
    for relative, blob in sorted(base_files.items()):
        if relative not in head_files:
            errors.append(f"{relative}: historical connector file was deleted")
        elif head_files[relative] != blob:
            errors.append(f"{relative}: historical connector content changed (same version cannot be overwritten)")
    if errors:
        raise ValueError("connector history violations:\n  " + "\n  ".join(errors))


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main(argv=None) -> int:
    global ROOT, CATALOG
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", metavar="GIT_REF",
                        help="compare connectors/ history against this git ref")
    parser.add_argument("--root", type=Path, default=ROOT,
                        help="repository root (defaults to the script location)")
    args = parser.parse_args(argv)
    ROOT = args.root.resolve()
    CATALOG = ROOT / "connectors"
    try:
        connectors = validate_catalog(CATALOG)
        if args.base:
            validate_history(args.base)
    except (OSError, ValueError, subprocess.CalledProcessError, YAML.YamlError) as error:
        print(f"Connector catalog validation failed: {error}", file=sys.stderr)
        return 1
    count = sum(len(versions) for versions in connectors.values())
    print(f"Connector catalog valid: {len(connectors)} connector(s), {count} version(s).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
