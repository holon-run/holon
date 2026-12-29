#!/usr/bin/env python3
"""Validate the checked-in connector catalog without compiling the runtime.

Checks the declarative data under ``connectors/``:

- directory and file layout (ids, stable three-part versions, no symlinks,
  no path traversal, no undeclared or missing files)
- manifest identity (declared id/version must match the directory)
- manifest fields against ``connectors/connector.schema.json`` rules
- protocol-specific shape: OpenAPI 3 definitions need a single-document API
  schema with at least one operation; ``mcp`` definitions declare a stdio
  transport, literal ``command`` and ``args`` array (no shell strings, no
  secret/user interpolation, exact pinned versions for package runners),
  typed config and credential slots with child env targets and requiredness,
  and required permissions instead of an API schema
- protocol fixity and closed capabilities: a connector id keeps one protocol
  across all of its versions (switching requires a new id), and required
  capabilities are closed per protocol (openapi3 may require only ``http``
  and ``openapi3``; ``mcp`` requires exactly ``mcp`` and ``mcp-stdio``)
- credential-like fields must not appear anywhere in a definition
- legacy MCP ``plugin`` definitions are rejected explicitly; definitions
  distribute auditable configuration templates only and never carry shell
  wrappers, arbitrary environment maps, or download URLs

With ``--base <git-ref>`` it additionally rejects history rewrites: every
``connectors/<id>/<version>/`` file that exists at the base ref must still
exist with byte-identical content, so released versions are immutable and a
same version can never be overwritten with different content.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import ipaddress
import json
import re
import struct
import subprocess
import sys
from pathlib import Path
from urllib.parse import urljoin, urlsplit


ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "connectors"
FORMAT_VERSION = 1
CONNECTOR_ID = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
VERSION = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
ALLOWED_ROOT_FILES = {"connector.schema.json", "index.schema.json", "categories.json", "README.md"}
ICONS_DIR = "icons"
ICON_SIZE = 128
MAX_ICON_BYTES = 64 * 1024
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
COMMON_MANIFEST_KEYS = {
    "formatVersion", "id", "version", "name", "summary", "categories", "description",
    "protocol", "icon", "requires",
}
CATEGORY_SLUG = re.compile(r"^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$")
MAX_CATEGORIES = 3
MAX_CATEGORY_LEN = 32
OPENAPI_MANIFEST_KEYS = COMMON_MANIFEST_KEYS | {"baseUrl", "apiSchema", "auth"}
MCP_STDIO_MANIFEST_KEYS = COMMON_MANIFEST_KEYS | {
    "transport", "command", "args", "config", "credentials", "permissions",
}
MCP_STREAMABLE_HTTP_MANIFEST_KEYS = COMMON_MANIFEST_KEYS | {
    "transport", "baseUrl", "auth", "permissions",
}
GRAPHQL_MANIFEST_KEYS = COMMON_MANIFEST_KEYS | {"baseUrl", "auth"}
JSONRPC_MANIFEST_KEYS = COMMON_MANIFEST_KEYS | {"baseUrl", "apiSchema", "auth"}
PROTOCOLS = {"openapi3", "mcp", "graphql", "jsonrpc"}
TRANSPORTS = {"stdio", "streamable_http"}
AUTH_TYPES = {"none", "bearer", "basic", "headers"}
SIMPLE_AUTH_TYPES = {"none", "bearer", "oauth"}
RESERVED_HEADERS = set("""
    host content-length transfer-encoding connection upgrade te trailer proxy-authorization
    accept accept-encoding cookie content-type content-encoding expect keep-alive proxy-connection
    proxy-authenticate user-agent via forwarded
""".split())
RESERVED_FIELDS = {"secret", "material", "token", "username", "password", "access_token", "refresh_token"}
OPENAPI3_CAPABILITIES = {"http", "openapi3"}
MCP_CAPABILITIES = {"mcp", "mcp-stdio"}
MCP_STREAMABLE_HTTP_CAPABILITIES = {"mcp", "mcp-streamable-http"}
GRAPHQL_CAPABILITIES = {"http", "graphql"}
JSONRPC_CAPABILITIES = {"http", "jsonrpc"}
KNOWN_PERMISSIONS = {"tools", "resources", "prompts"}
REMOTE_MCP_PERMISSIONS = {"tools"}
CONFIG_TYPES = {"string", "integer", "boolean", "enum"}
CAPABILITY = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
BASE_URL = re.compile(r"^https://[a-z0-9.-]+(?::[0-9]+)?(?:/[A-Za-z0-9._~/-]*)?$")
RELATIVE_PATH = re.compile(r"^[A-Za-z0-9._-]+(?:/[A-Za-z0-9._-]+)*$")
IDENTIFIER = re.compile(r"[a-zA-Z][a-zA-Z0-9_]{0,63}")
ENV_VAR_NAME = re.compile(r"^[A-Za-z][A-Za-z0-9_]{0,127}$")
INTEGER = re.compile(r"-?[0-9]+")
PINNED_NPM_SPEC = re.compile(
    r"^(?:@[a-z0-9._-]+/)?[a-z0-9._-]+@[0-9]+\.[0-9]+\.[0-9]+$"
)
PINNED_PY_SPEC = re.compile(
    r"^[A-Za-z0-9][A-Za-z0-9._-]*==[0-9]+\.[0-9]+\.[0-9]+$"
)
SHELL_COMMANDS = {
    "sh", "bash", "zsh", "dash", "ksh", "csh", "tcsh", "fish",
    "cmd", "cmd.exe", "powershell", "powershell.exe", "pwsh", "pwsh.exe",
}
FORBIDDEN_ENV_VARS = {
    "LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES", "DYLD_LIBRARY_PATH", "DYLD_FRAMEWORK_PATH",
    "NODE_OPTIONS", "NODE_PATH", "NODE_EXTRA_CA_CERTS",
    "NODE_TLS_REJECT_UNAUTHORIZED", "NODE_USE_ENV_PROXY",
    "PYTHONPATH", "PYTHONSTARTUP", "PYTHONHOME",
    "PERL5OPT", "PERL5LIB", "RUBYOPT", "RUBYLIB",
    "BASH_ENV", "ENV", "ZDOTDIR", "IFS",
    "PATH", "HOME", "USER", "LOGNAME", "SHELL",
    "TMPDIR", "TMP", "TEMP", "PWD", "OLDPWD", "HOLON_HOME",
    "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
    "SSL_CERT_FILE", "SSL_CERT_DIR",
}
# Keys forbidden on manifests because definitions are auditable templates and
# never carry shell wrappers, arbitrary env maps, or download/install specs.
# Note: `command` and `args` are valid top-level fields on `mcp` manifests only,
# and `env` is valid inside `config[]` and `credentials[]` items only.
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


def validate_public_header(name: str, value: str, location: str) -> None:
    # Mirror holon-config's OpenAPI package checks. Review must still confirm
    # that the literal is public; no pattern can establish that in general.
    normalized = re.sub("[^a-z0-9]", "", name)
    if (re.search(r"auth|key|secret|token|credential|password|passwd|signature|jwt|bearer|session|cookie|hmac",
                  normalized) or normalized.endswith(("sig", "sign"))):
        fail(location, "sensitive auth header requires a field")
    lower = value.lower()
    if (value != value.strip() or re.search(r"[{}$`\x00-\x1f\x7f-\x9f]", value)
            or any(part in lower for part in ("env:", "secret:", "vault:", "lookup(", "env(", "<%", "%>"))
            or lower.startswith(("bearer ", "basic ", "digest ", "token ", "apikey ", "api-key ",
                                 "ghp_", "github_pat_", "gho_", "ghs_", "xoxb-", "xoxp-", "sk-",
                                 "sk_live_", "sk_test_", "eyj", "akia", "-----begin "))):
        fail(location, "invalid public auth header value")


def validate_public_https_url(value, location: str, field: str) -> str:
    text = require_text(value, location, field)
    if not BASE_URL.match(text):
        fail(location, f"{field} must be a public https:// URL without userinfo, query, or fragment")
    parsed = urlsplit(text)
    if (
        parsed.scheme != "https"
        or parsed.username is not None
        or parsed.password is not None
        or parsed.query
        or parsed.fragment
        or not parsed.hostname
    ):
        fail(location, f"{field} must be a public https:// URL without userinfo, query, or fragment")
    try:
        _ = parsed.port
    except ValueError:
        fail(location, f"{field} has an invalid port")
    host = parsed.hostname.rstrip(".").lower()
    if not host:
        fail(location, f"{field} must declare a public hostname")
    try:
        ip = ipaddress.ip_address(host)
    except ValueError:
        if (
            "." not in host
            or host == "localhost"
            or host.endswith((".localhost", ".local", ".internal"))
        ):
            fail(location, f"{field} must target a public HTTPS domain, not a local/internal host")
    else:
        if isinstance(ip, ipaddress.IPv6Address) and ip.ipv4_mapped is not None:
            ip = ip.ipv4_mapped
        if (
            not ip.is_global
            or ip.is_private
            or ip.is_loopback
            or ip.is_link_local
            or ip.is_multicast
            or ip.is_reserved
            or ip.is_unspecified
        ):
            fail(location, f"{field} must not target a loopback, private, or non-public IP address")
    return text


def validate_auth(
    auth,
    location: str,
    *,
    allowed_types=AUTH_TYPES,
    allow_oauth_device_code: bool = False,
) -> None:
    if not isinstance(auth, dict) or not isinstance(auth.get("type"), str) or auth["type"] not in allowed_types:
        fail(location, f"unsupported auth type (allowed: {sorted(allowed_types)})")
    if auth["type"] == "oauth" and "deviceCode" in auth:
        if not allow_oauth_device_code:
            fail(location, "auth.deviceCode is only allowed for remote MCP oauth packages")
        if set(auth) != {"type", "deviceCode"}:
            fail(location, "unexpected auth field")
        device_code = auth["deviceCode"]
        if not isinstance(device_code, dict) or set(device_code) != {"issuer", "deviceAuthorizationEndpoint"}:
            fail(location, "auth.deviceCode must contain only issuer and deviceAuthorizationEndpoint")
        validate_public_https_url(device_code["issuer"], location, "auth.deviceCode.issuer")
        validate_public_https_url(
            device_code["deviceAuthorizationEndpoint"],
            location,
            "auth.deviceCode.deviceAuthorizationEndpoint",
        )
        return
    if auth["type"] != "headers":
        if set(auth) != {"type"}:
            fail(location, "unexpected auth field")
        return
    if set(auth) != {"type", "fields", "headers"}:
        fail(location, "expected auth fields and headers")
    fields, headers = auth["fields"], auth["headers"]
    if (not isinstance(fields, list) or not isinstance(headers, list)
            or not 1 <= len(fields) <= len(headers) <= 16):
        fail(location, "expected 1 to 16 auth fields and headers")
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
        if not match:
            validate_public_header(name, template, location)
            continue
        if match[1] not in unused:
            fail(location, "invalid auth header template")
        unused.remove(match[1])
    if unused:
        fail(location, "unused auth field")


def reject_forbidden_keys(keys, location: str, subject: str) -> None:
    forbidden = sorted(key for key in keys if key in FORBIDDEN_MANIFEST_KEYS)
    if forbidden:
        fail(location, f"{subject} must not declare command, script, argument, "
             f"environment, or download fields: {', '.join(forbidden)}")


def normalize_mcp_args(raw_args, location: str) -> list[str]:
    if raw_args == "[]":
        return []
    if not isinstance(raw_args, list):
        fail(location, "args must be a list of literal strings")
    result: list[str] = []
    for index, item in enumerate(raw_args):
        if not isinstance(item, str):
            fail(location, f"args[{index}] must be a string")
        if any(ord(character) < 32 for character in item):
            fail(location, f"args[{index}] must not contain control characters")
        if "\n" in item or "\r" in item:
            fail(location, f"args[{index}] must be single-line")
        if "{{" in item or "}}" in item:
            fail(location, f"args[{index}] must be a literal string without template placeholders")
        result.append(item)
    return result


def command_basename(command: str) -> str:
    leaf = command.replace("\\", "/").rsplit("/", 1)[-1].lower()
    for suffix in (".cmd", ".bat", ".exe"):
        if leaf.endswith(suffix):
            leaf = leaf[: -len(suffix)]
    return leaf


def validate_package_runner_args(command: str, args: list[str], location: str) -> None:
    runner = command_basename(command)
    if runner in {"npx", "bunx", "pnpx"}:
        specs: list[str] = []
        idx = 0
        while idx < len(args):
            arg = args[idx]
            if arg == "--":
                break
            if arg in ("-c", "--call"):
                fail(location, f"{runner} shell execution flag '{arg}' is not allowed")
            if arg in ("-p", "--package"):
                if idx + 1 >= len(args):
                    fail(location, f"{runner} flag '{arg}' requires an exact pinned package spec")
                specs.append(args[idx + 1])
                idx += 2
                continue
            if arg.startswith("--package="):
                specs.append(arg.split("=", 1)[1])
                idx += 1
                continue
            if arg.startswith("-"):
                idx += 1
                continue
            if not specs:
                specs.append(arg)
            break
        if not specs:
            fail(location, f"{runner} must specify an exact pinned package version (name@MAJOR.MINOR.PATCH)")
        for spec in specs:
            if not PINNED_NPM_SPEC.fullmatch(spec):
                fail(
                    location,
                    f"{runner} package '{spec}' must pin an exact three-part version "
                    f"(name@MAJOR.MINOR.PATCH; floating tags and ranges are not allowed)",
                )
    elif runner in {"npm", "pnpm", "yarn"} and args:
        sub = args[0]
        if (runner == "npm" and sub == "exec") or (runner in {"pnpm", "yarn"} and sub == "dlx"):
            validate_package_runner_args("npx", args[1:], location)
    elif runner in {"uvx", "pipx"}:
        tail = args[1:] if runner == "pipx" and args and args[0] == "run" else args
        specs: list[str] = []
        idx = 0
        while idx < len(tail):
            arg = tail[idx]
            if arg == "--":
                break
            if arg in ("--from", "--spec"):
                if idx + 1 >= len(tail):
                    fail(location, f"{runner} flag '{arg}' requires an exact pinned package spec")
                specs.append(tail[idx + 1])
                idx += 2
                continue
            if arg.startswith("--from=") or arg.startswith("--spec="):
                specs.append(arg.split("=", 1)[1])
                idx += 1
                continue
            if arg.startswith("-"):
                idx += 1
                continue
            if not specs:
                specs.append(arg)
            break
        if not specs:
            fail(location, f"{runner} must specify an exact pinned package version (name==MAJOR.MINOR.PATCH)")
        for spec in specs:
            if not PINNED_PY_SPEC.fullmatch(spec):
                fail(
                    location,
                    f"{runner} package '{spec}' must pin an exact three-part version "
                    f"(name==MAJOR.MINOR.PATCH; floating specs are not allowed)",
                )


def validate_command_and_args(command, raw_args, location: str) -> list[str]:
    cmd = require_text(command, location, "command")
    if cmd != cmd.strip():
        fail(location, "command must not have leading or trailing whitespace")
    if "{{" in cmd or "}}" in cmd:
        fail(location, "command must be a literal string without template placeholders")
    if command_basename(cmd) in SHELL_COMMANDS or cmd.replace("\\", "/").rsplit("/", 1)[-1].lower() in SHELL_COMMANDS:
        fail(location, f"command '{cmd}' must not invoke a shell interpreter")
    args = normalize_mcp_args(raw_args, location)
    validate_package_runner_args(cmd, args, location)
    return args


def validate_env_var_name(value, location: str, subject: str, seen_env: set[str]) -> str:
    env = require_text(value, location, f"{subject} env")
    if not ENV_VAR_NAME.fullmatch(env):
        fail(location, f"invalid {subject} env target '{env}'")
    upper = env.upper()
    if upper in FORBIDDEN_ENV_VARS:
        fail(location, f"{subject} env target '{env}' is reserved and cannot be overwritten")
    if upper in seen_env:
        fail(location, f"duplicate env target '{env}' across MCP config and credential declarations")
    seen_env.add(upper)
    return env


def validate_optional_bool(value, location: str, field: str, default: bool) -> bool:
    if value is None:
        return default
    if value in ("true", True):
        return True
    if value in ("false", False):
        return False
    fail(location, f"{field} must be true or false")


def validate_config(fields, location: str, seen_env: set[str]) -> None:
    if not isinstance(fields, list) or not fields:
        fail(location, "config must be a non-empty list of typed fields")
    seen = set()
    for field in fields:
        if not isinstance(field, dict):
            fail(location, "config field must be a mapping")
        extra = set(field) - {"name", "type", "env", "required", "values", "default"}
        reject_forbidden_keys(extra, location, "config field")
        if extra:
            fail(location, "config field supports only name, type, env, required, values, and default")
        for required_key in ("name", "type", "env"):
            if required_key not in field:
                fail(location, f"config field is missing required key: {required_key}")
        name, kind = field["name"], field["type"]
        if (not isinstance(name, str) or not IDENTIFIER.fullmatch(name)
                or name in seen or name in RESERVED_FIELDS):
            fail(location, "invalid, reserved, or duplicate config field name")
        seen.add(name)
        validate_env_var_name(field["env"], location, f"config field '{name}'", seen_env)
        if "required" in field:
            validate_optional_bool(field["required"], location, f"config field '{name}' required", False)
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


def validate_credential_slots(slots, location: str, seen_env: set[str]) -> None:
    if not isinstance(slots, list) or not slots:
        fail(location, "credentials must be a non-empty list of slots")
    seen = set()
    for slot in slots:
        if not isinstance(slot, dict):
            fail(location, "credential slot must be a mapping")
        extra = set(slot) - {"name", "sensitive", "env", "required"}
        reject_forbidden_keys(extra, location, "credential slot")
        if extra:
            fail(location, "credential slot supports only name, sensitive, env, and required")
        for required_key in ("name", "sensitive", "env"):
            if required_key not in slot:
                fail(location, f"credential slot is missing required key: {required_key}")
        name = slot["name"]
        if (not isinstance(name, str) or not IDENTIFIER.fullmatch(name)
                or slot["sensitive"] not in ("true", True)
                or name in seen or name in RESERVED_FIELDS):
            fail(location, "invalid, reserved, or duplicate credential slot")
        seen.add(name)
        validate_env_var_name(slot["env"], location, f"credential slot '{name}'", seen_env)
        if "required" in slot:
            validate_optional_bool(slot["required"], location, f"credential slot '{name}' required", True)


def validate_permissions(permissions, location: str, *, allowed=KNOWN_PERMISSIONS, exact=None) -> None:
    if not isinstance(permissions, list) or not permissions:
        fail(location, "permissions must be a non-empty list")
    seen = set()
    for permission in permissions:
        require_text(permission, location, "permissions item")
        if permission not in allowed:
            fail(location, f"unknown permission {permission!r} (allowed: {sorted(allowed)})")
        if permission in seen:
            fail(location, f"duplicate permission: {permission}")
        seen.add(permission)
    if exact is not None and seen != exact:
        fail(location, f"permissions must equal {sorted(exact)}")


def validate_category_slug(value, location: str, field: str) -> str:
    if not isinstance(value, str) or isinstance(value, bool):
        fail(location, f"{field} must be a string")
    if (not value or len(value) > MAX_CATEGORY_LEN
            or not value.isascii() or not CATEGORY_SLUG.fullmatch(value)):
        fail(
            location,
            f"invalid category slug {value!r} (expected 1-{MAX_CATEGORY_LEN} ASCII chars "
            f"matching {CATEGORY_SLUG.pattern})",
        )
    return value


def validate_categories_list(
    raw,
    location: str,
    *,
    field: str = "categories",
    allowed_slugs: set[str] | None = None,
) -> list[str]:
    if not isinstance(raw, list):
        fail(location, f"{field} must be a non-empty list of 1 to {MAX_CATEGORIES} distinct category slugs")
    if not 1 <= len(raw) <= MAX_CATEGORIES:
        fail(location, f"{field} must contain 1 to {MAX_CATEGORIES} category slugs")
    result: list[str] = []
    seen: set[str] = set()
    for index, item in enumerate(raw):
        slug = validate_category_slug(item, location, f"{field}[{index}]")
        if slug in seen:
            fail(location, f"duplicate category slug in {field}: {slug}")
        if allowed_slugs is not None and slug not in allowed_slugs:
            fail(
                location,
                f"unregistered category slug {slug!r} in {field} "
                f"(must be defined in connectors/categories.json)",
            )
        seen.add(slug)
        result.append(slug)
    return result


def load_and_validate_categories_registry(
    catalog: Path = CATALOG,
    connector_ids: set[str] | None = None,
) -> dict:
    path = catalog / "categories.json"
    location = "connectors/categories.json"
    if path.is_symlink() or not path.is_file():
        fail(str(path), "categories.json is required")
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        fail(location, f"categories.json must be valid UTF-8 JSON: {error}")
    if not isinstance(document, dict):
        fail(location, "categories.json must be a JSON object")
    if set(document) not in ({"schema", "categories", "defaults"}, {"schema", "categories", "defaults", "displayOrder"}):
        fail(location, "categories.json must contain only schema, categories, defaults, and displayOrder")
    if type(document["schema"]) is not int or document["schema"] != 1:
        fail(location, "categories.json schema must be integer 1")
    raw_categories = document["categories"]
    if not isinstance(raw_categories, list) or not raw_categories:
        fail(location, "categories must be a non-empty array")
    categories: list[dict] = []
    slug_set: set[str] = set()
    labels_by_slug: dict[str, dict[str, str]] = {}
    for index, entry in enumerate(raw_categories):
        entry_loc = f"{location}: categories[{index}]"
        if not isinstance(entry, dict) or set(entry) != {"slug", "labels"}:
            fail(entry_loc, "category entry must contain only slug and labels")
        slug = validate_category_slug(entry["slug"], entry_loc, "slug")
        if slug in slug_set:
            fail(entry_loc, f"duplicate category slug: {slug}")
        raw_labels = entry["labels"]
        if not isinstance(raw_labels, dict) or set(raw_labels) != {"en", "zh-CN"}:
            fail(entry_loc, "labels must contain only 'en' and 'zh-CN'")
        en_label = require_text(raw_labels["en"], entry_loc, "labels.en")
        zh_label = require_text(raw_labels["zh-CN"], entry_loc, "labels.zh-CN")
        slug_set.add(slug)
        labels = {"en": en_label, "zh-CN": zh_label}
        labels_by_slug[slug] = labels
        categories.append({"slug": slug, "labels": labels})
    raw_defaults = document["defaults"]
    if not isinstance(raw_defaults, dict):
        fail(location, "defaults must be an object mapping connector ids to category slug lists")
    defaults: dict[str, list[str]] = {}
    for connector_id, raw_list in raw_defaults.items():
        if not isinstance(connector_id, str) or not CONNECTOR_ID.fullmatch(connector_id):
            fail(location, f"invalid connector id in defaults: {connector_id!r}")
        if connector_ids is not None and connector_id not in connector_ids:
            fail(location, f"dangling connector id in defaults: {connector_id!r}")
        defaults[connector_id] = validate_categories_list(
            raw_list,
            location,
            field=f"defaults.{connector_id}",
            allowed_slugs=slug_set,
        )
    display_order: list[str] = []
    if "displayOrder" in document:
        raw_display_order = document["displayOrder"]
        if not isinstance(raw_display_order, list):
            fail(location, "displayOrder must be an array of connector ids")
        seen_order: set[str] = set()
        for index, connector_id in enumerate(raw_display_order):
            entry_loc = f"{location}: displayOrder[{index}]"
            if not isinstance(connector_id, str) or not CONNECTOR_ID.fullmatch(connector_id):
                fail(entry_loc, f"invalid connector id: {connector_id!r}")
            if connector_id in seen_order:
                fail(entry_loc, f"duplicate connector id: {connector_id!r}")
            if connector_ids is not None and connector_id not in connector_ids:
                fail(entry_loc, f"dangling connector id: {connector_id!r}")
            seen_order.add(connector_id)
            display_order.append(connector_id)
    return {
        "schema": 1,
        "categories": categories,
        "slug_set": slug_set,
        "labels_by_slug": labels_by_slug,
        "defaults": defaults,
        "display_order": display_order,
    }


def validate_manifest(
    manifest: dict,
    connector_id: str,
    version: str,
    *,
    allowed_categories: set[str] | None = None,
) -> None:
    location = f"connectors/{connector_id}/{version}/connector.yaml"
    if not isinstance(manifest, dict):
        fail(location, "manifest must be a mapping")
    protocol = manifest.get("protocol")
    if protocol not in PROTOCOLS:
        if isinstance(protocol, str) and protocol:
            fail(location, f"unsupported protocol {protocol!r} (allowed: {sorted(PROTOCOLS)})")
        fail(location, f"protocol must be one of {sorted(PROTOCOLS)}")
    transport = manifest.get("transport") if protocol == "mcp" else None
    if protocol == "mcp":
        if "plugin" in manifest:
            fail(
                location,
                "legacy MCP package definition using 'plugin' is incompatible with the "
                "command/args contract; migrate or reinstall an updated package version",
            )
        if "transport" not in manifest:
            fail(location, "missing required field: transport")
        if transport not in TRANSPORTS:
            fail(location, f"unsupported transport {transport!r} (allowed: {sorted(TRANSPORTS)})")
        allowed = (
            MCP_STDIO_MANIFEST_KEYS
            if transport == "stdio"
            else MCP_STREAMABLE_HTTP_MANIFEST_KEYS
        )
    elif protocol == "openapi3":
        allowed = OPENAPI_MANIFEST_KEYS
    elif protocol == "graphql":
        allowed = GRAPHQL_MANIFEST_KEYS
    else:
        allowed = JSONRPC_MANIFEST_KEYS
    unknown = sorted(set(manifest) - allowed)
    reject_forbidden_keys(unknown, location, "manifest")
    if unknown:
        fail(location, f"unknown manifest fields: {', '.join(unknown)}")
    required = ["formatVersion", "id", "version", "name", "summary", "protocol", "requires"]
    if protocol == "openapi3":
        required += ["baseUrl", "apiSchema", "auth"]
    elif protocol == "mcp" and transport == "stdio":
        required += ["transport", "command", "args"]
    elif protocol == "mcp" and transport == "streamable_http":
        required += ["transport", "baseUrl", "auth", "permissions"]
    elif protocol == "graphql":
        required += ["baseUrl", "auth"]
    elif protocol == "jsonrpc":
        required += ["baseUrl", "apiSchema", "auth"]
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
    if "categories" in manifest:
        validate_categories_list(
            manifest["categories"],
            location,
            field="categories",
            allowed_slugs=allowed_categories,
        )
    if protocol == "openapi3":
        require_text(manifest["baseUrl"], location, "baseUrl")
        if not BASE_URL.match(manifest["baseUrl"]):
            fail(location, "baseUrl must be an https:// URL restricted to the catalog character set")
        validate_relative_path(manifest["apiSchema"], location, "apiSchema")
        if manifest["apiSchema"] in {"connector.yaml", "package-lock.json"}:
            fail(location, "apiSchema must not reference the manifest or lock file")
        validate_auth(manifest["auth"], location)
    elif protocol == "mcp" and transport == "stdio":
        validate_command_and_args(manifest["command"], manifest["args"], location)
        seen_env: set[str] = set()
        if "config" in manifest:
            validate_config(manifest["config"], location, seen_env)
        if "credentials" in manifest:
            validate_credential_slots(manifest["credentials"], location, seen_env)
        if "permissions" in manifest:
            validate_permissions(manifest["permissions"], location)
    elif protocol == "mcp" and transport == "streamable_http":
        require_text(manifest["baseUrl"], location, "baseUrl")
        if not BASE_URL.match(manifest["baseUrl"]):
            fail(location, "baseUrl must be an https:// URL restricted to the catalog character set")
        validate_auth(
            manifest["auth"],
            location,
            allowed_types=SIMPLE_AUTH_TYPES,
            allow_oauth_device_code=True,
        )
        validate_permissions(
            manifest["permissions"],
            location,
            allowed=REMOTE_MCP_PERMISSIONS,
            exact=REMOTE_MCP_PERMISSIONS,
        )
    elif protocol == "graphql":
        require_text(manifest["baseUrl"], location, "baseUrl")
        if not BASE_URL.match(manifest["baseUrl"]):
            fail(location, "baseUrl must be an https:// URL restricted to the catalog character set")
        validate_auth(manifest["auth"], location, allowed_types=SIMPLE_AUTH_TYPES)
    elif protocol == "jsonrpc":
        require_text(manifest["baseUrl"], location, "baseUrl")
        if not BASE_URL.match(manifest["baseUrl"]):
            fail(location, "baseUrl must be an https:// URL restricted to the catalog character set")
        validate_relative_path(manifest["apiSchema"], location, "apiSchema")
        if manifest["apiSchema"] in {"connector.yaml", "package-lock.json"}:
            fail(location, "apiSchema must not reference the manifest or lock file")
        if not manifest["apiSchema"].endswith(".json"):
            fail(location, "jsonrpc apiSchema must be a self-contained OpenRPC .json file")
        validate_auth(manifest["auth"], location, allowed_types=SIMPLE_AUTH_TYPES)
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
    if protocol == "openapi3":
        allowed_caps = OPENAPI3_CAPABILITIES
        exact_caps = None
        branch_label = "openapi3"
    elif protocol == "mcp" and transport == "stdio":
        allowed_caps = MCP_CAPABILITIES
        exact_caps = MCP_CAPABILITIES
        branch_label = "mcp/stdio"
    elif protocol == "mcp" and transport == "streamable_http":
        allowed_caps = MCP_STREAMABLE_HTTP_CAPABILITIES
        exact_caps = MCP_STREAMABLE_HTTP_CAPABILITIES
        branch_label = "mcp/streamable_http"
    elif protocol == "graphql":
        allowed_caps = GRAPHQL_CAPABILITIES
        exact_caps = GRAPHQL_CAPABILITIES
        branch_label = "graphql"
    else:
        allowed_caps = JSONRPC_CAPABILITIES
        exact_caps = JSONRPC_CAPABILITIES
        branch_label = "jsonrpc"
    seen = set()
    for capability in capabilities:
        require_text(capability, location, "requires.capabilities item")
        if not CAPABILITY.match(capability):
            fail(location, f"invalid capability name: {capability}")
        if capability not in allowed_caps:
            fail(location, f"capability {capability!r} is not allowed for "
                 f"{branch_label} definitions (allowed: {sorted(allowed_caps)})")
        if capability in seen:
            fail(location, f"duplicate capability: {capability}")
        seen.add(capability)
    if exact_caps is not None and seen != exact_caps:
        fail(location, f"{branch_label} definitions must require exactly the capabilities "
             f"{sorted(exact_caps)}")
    scan_credentials(
        manifest,
        location,
        {"credentials"} if (protocol == "mcp" and transport == "stdio") else frozenset(),
    )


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


def _resolve_json_pointer(document, pointer: str) -> bool:
    current = document
    for raw_part in pointer[2:].split("/"):
        part = raw_part.replace("~1", "/").replace("~0", "~")
        if isinstance(current, dict):
            if part not in current:
                return False
            current = current[part]
        elif isinstance(current, list):
            try:
                index = int(part)
            except ValueError:
                return False
            if index < 0 or index >= len(current):
                return False
            current = current[index]
        else:
            return False
    return True


def _check_in_document_refs(node, document, location: str, path: str = "") -> None:
    if isinstance(node, dict):
        for key, value in node.items():
            if key == "$ref":
                if not isinstance(value, str) or not value.startswith("#/"):
                    fail(
                        location,
                        f"external or invalid $ref at '{path}/$ref' ({value!r}): "
                        f"only self-contained in-document JSON pointers (#/...) are allowed",
                    )
                if not _resolve_json_pointer(document, value):
                    fail(location, f"unresolved local $ref at '{path}/$ref': {value!r}")
            else:
                _check_in_document_refs(value, document, location, f"{path}/{key}")
    elif isinstance(node, list):
        for idx, item in enumerate(node):
            _check_in_document_refs(item, document, location, f"{path}/{idx}")


def _url_origin(raw: str, location: str, label: str) -> tuple[str, str, int]:
    parsed = urlsplit(raw)
    if parsed.scheme not in {"http", "https"} or not parsed.hostname:
        fail(location, f"{label} must be an http/https URL with a host")
    if parsed.username is not None or parsed.password is not None or parsed.fragment:
        fail(location, f"{label} must not contain credentials or fragments")
    try:
        port = parsed.port
    except ValueError:
        fail(location, f"{label} has an invalid port")
    default_port = 443 if parsed.scheme == "https" else 80
    return (parsed.scheme, parsed.hostname.lower(), port if port is not None else default_port)


def validate_openrpc_schema(raw_bytes: bytes, base_url: str, location: str) -> dict:
    try:
        document = json.loads(raw_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        fail(location, f"OpenRPC schema must be valid UTF-8 JSON: {error}")
    if not isinstance(document, dict):
        fail(location, "OpenRPC schema must be a JSON object")
    scan_credentials(document, location)
    openrpc = document.get("openrpc")
    if not isinstance(openrpc, str) or not openrpc.startswith("1."):
        fail(location, "OpenRPC schema must declare openrpc version 1.x")
    _check_in_document_refs(document, document, location)
    base_origin = _url_origin(base_url, location, "baseUrl")
    base_parsed = urlsplit(base_url)
    base_path = base_parsed.path or "/"
    if "servers" in document:
        servers = document["servers"]
        if not isinstance(servers, list):
            fail(location, "OpenRPC servers must be an array")
        for index, server in enumerate(servers):
            if not isinstance(server, dict):
                fail(location, f"OpenRPC servers[{index}] must be an object")
            declared = server.get("url")
            if not isinstance(declared, str) or not declared.strip():
                fail(location, f"OpenRPC servers[{index}].url must be a non-empty string")
            if "{" in declared or "}" in declared:
                fail(location, f"OpenRPC servers[{index}].url must not use URL templates")
            resolved = urljoin(base_url, declared)
            resolved_parsed = urlsplit(resolved)
            if resolved_parsed.username is not None or resolved_parsed.password is not None:
                fail(location, f"OpenRPC servers[{index}].url must not embed credentials")
            if resolved_parsed.query or resolved_parsed.fragment:
                fail(location, f"OpenRPC servers[{index}].url must not include query or fragment")
            server_origin = _url_origin(resolved, location, f"OpenRPC servers[{index}].url")
            server_path = resolved_parsed.path or "/"
            if server_origin != base_origin or server_path != base_path:
                fail(
                    location,
                    f"OpenRPC servers[{index}].url ({declared!r}) resolves to {resolved!r}, "
                    f"which does not match baseUrl endpoint ({base_url!r})",
                )
    methods = document.get("methods")
    if not isinstance(methods, list) or not methods:
        fail(location, "OpenRPC schema must declare at least one valid method")
    seen_methods: set[str] = set()
    for index, method in enumerate(methods):
        if not isinstance(method, dict):
            fail(location, f"OpenRPC methods[{index}] must be an object")
        name = require_text(method.get("name"), location, f"OpenRPC methods[{index}].name")
        if any(ch.isspace() for ch in name):
            fail(location, f"OpenRPC methods[{index}].name must not contain whitespace")
        if name in seen_methods:
            fail(location, f"duplicate OpenRPC method name: {name}")
        seen_methods.add(name)
        if "params" in method:
            params = method["params"]
            if not isinstance(params, list):
                fail(location, f"OpenRPC method {name!r} params must be an array")
            for p_idx, param in enumerate(params):
                if not isinstance(param, dict):
                    fail(location, f"OpenRPC method {name!r} params[{p_idx}] must be an object")
                if "$ref" not in param:
                    require_text(
                        param.get("name"),
                        location,
                        f"OpenRPC method {name!r} params[{p_idx}].name",
                    )
    return document


def validate_version_dir(
    version_dir: Path,
    connector_id: str,
    version: str,
    *,
    allowed_categories: set[str] | None = None,
) -> dict:
    location = f"connectors/{connector_id}/{version}"
    if not VERSION.match(version):
        fail(location, "directory name must be a stable three-part version")
    manifest_path = version_dir / "connector.yaml"
    if manifest_path.is_symlink() or not manifest_path.is_file():
        fail(location, "missing non-symlink connector.yaml")
    manifest = YAML.parse_file(manifest_path)
    validate_manifest(
        manifest,
        connector_id,
        version,
        allowed_categories=allowed_categories,
    )
    description = manifest.get("description", "README.md")
    api_schema = manifest["apiSchema"] if manifest["protocol"] in {"openapi3", "jsonrpc"} else None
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
    if manifest["protocol"] == "openapi3":
        schema_document = YAML.parse_file(version_dir / str(api_schema))
        validate_api_schema(schema_document, f"{location}/{api_schema}")
    elif manifest["protocol"] == "jsonrpc":
        raw_bytes = (version_dir / str(api_schema)).read_bytes()
        validate_openrpc_schema(raw_bytes, manifest["baseUrl"], f"{location}/{api_schema}")
    return manifest


def validate_catalog(catalog: Path = CATALOG) -> dict:
    if catalog.is_symlink() or not catalog.is_dir():
        fail(str(catalog), "connector catalog directory is missing")
    check_no_symlinks(catalog)
    schema_path = catalog / "connector.schema.json"
    if not schema_path.is_file():
        fail(str(schema_path), "connector.schema.json is required")
    categories_registry = load_and_validate_categories_registry(catalog)
    allowed_categories = categories_registry["slug_set"]
    connectors = {}
    for entry in sorted(catalog.iterdir()):
        if entry.name in ALLOWED_ROOT_FILES:
            continue
        if entry.name == ICONS_DIR:
            validate_catalog_icons(catalog, entry)
            continue
        if not entry.is_dir():
            fail(str(entry), "only connector id directories and known files may exist at the catalog root")
        if not CONNECTOR_ID.match(entry.name):
            fail(str(entry), "invalid connector directory id")
        versions = {}
        for version_dir in sorted(entry.iterdir()):
            versions[version_dir.name] = validate_version_dir(
                version_dir,
                entry.name,
                version_dir.name,
                allowed_categories=allowed_categories,
            )
        if not versions:
            fail(str(entry), "connector declares no versions")
        connectors[entry.name] = versions
    if not connectors:
        fail(str(catalog), "connector catalog is empty")
    icons_dir = catalog / ICONS_DIR
    if icons_dir.exists():
        for icon in sorted(icons_dir.iterdir()):
            connector_id = icon.name[: -len(".png")]
            if connector_id not in connectors:
                fail(str(icon), f"catalog icon {icon.name!r} has no matching connector id")
    # Re-validate defaults against the actual connector id set so dangling ids fail.
    load_and_validate_categories_registry(catalog, set(connectors))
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
        if protocols == {"mcp"}:
            transports = {manifest["transport"] for manifest in versions.values()}
            if len(transports) > 1:
                switched = ", ".join(
                    f"{version}={manifest['transport']}"
                    for version, manifest in sorted(versions.items()))
                fail(f"connectors/{connector_id}",
                     f"MCP connector id {connector_id!r} switches transport across versions "
                     f"({switched}); an MCP id keeps one transport for every version, so "
                     f"publish the new transport under a new id")
    return connectors


def validate_catalog_icons(catalog: Path, icons_dir: Path) -> None:
    if icons_dir.is_symlink() or not icons_dir.is_dir():
        fail(str(icons_dir), "catalog icons entry must be a directory, not a symlink")
    for icon in sorted(icons_dir.iterdir()):
        if icon.is_symlink() or not icon.is_file():
            fail(str(icon), "catalog icons may contain only regular PNG files")
        name = icon.name
        if not name.endswith(".png") or not CONNECTOR_ID.fullmatch(name[: -len(".png")]):
            fail(str(icon), "catalog icon filename must be <connector-id>.png")
        data = icon.read_bytes()
        if len(data) > MAX_ICON_BYTES:
            fail(str(icon), f"catalog icon exceeds {MAX_ICON_BYTES} bytes")
        if len(data) < 24 or not data.startswith(PNG_SIGNATURE) or data[12:16] != b"IHDR":
            fail(str(icon), "catalog icon must be a PNG image")
        width, height = struct.unpack(">II", data[16:24])
        if (width, height) != (ICON_SIZE, ICON_SIZE):
            fail(str(icon), f"catalog icon must be {ICON_SIZE}x{ICON_SIZE} (got {width}x{height})")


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


# Narrow, auditable migration exception authorized in #5706:
# only the four superseded 0.1.0 AgentInbox MCP catalog version directories may
# be deleted once replaced by a newer valid version of the same connector id.
# This does not relax general historical-version immutability: no other
# versioned file may be deleted, and no surviving historical file (including
# these 0.1.0 files if still present) may ever be modified in place.
RETIRED_HISTORY_VERSION_FILES = frozenset({
    "connectors/agentinbox-email-mcp/0.1.0/README.md",
    "connectors/agentinbox-email-mcp/0.1.0/connector.yaml",
    "connectors/agentinbox-feishu-mcp/0.1.0/README.md",
    "connectors/agentinbox-feishu-mcp/0.1.0/connector.yaml",
    "connectors/agentinbox-github-mcp/0.1.0/README.md",
    "connectors/agentinbox-github-mcp/0.1.0/connector.yaml",
    "connectors/agentinbox-telegram-mcp/0.1.0/README.md",
    "connectors/agentinbox-telegram-mcp/0.1.0/connector.yaml",
})


def validate_history(base: str) -> None:
    base_files = catalog_files_at(base)
    head_files = catalog_files_at("HEAD")
    head_versions_by_id: dict[str, set[str]] = {}
    for relative in head_files:
        parts = Path(relative).parts
        if len(parts) >= 4:
            head_versions_by_id.setdefault(parts[1], set()).add(parts[2])
    errors = []
    for relative, blob in sorted(base_files.items()):
        if relative not in head_files:
            parts = Path(relative).parts
            connector_id = parts[1] if len(parts) >= 4 else ""
            version = parts[2] if len(parts) >= 4 else ""
            replacement_versions = head_versions_by_id.get(connector_id, set()) - {version}
            if relative in RETIRED_HISTORY_VERSION_FILES and replacement_versions:
                continue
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
