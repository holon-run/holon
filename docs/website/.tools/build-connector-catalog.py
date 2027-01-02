#!/usr/bin/env python3
"""Render the official connector catalog into the isolated mdorigin content root.

Requires Python 3.11+. Reads repository data only: every definition is
re-validated (same rules as CI) before it is published, and version files are
copied byte-for-byte so the site serves exactly what the repository contains.

Generated surfaces (per locale for pages, single copy for data):

- ``/connectors/``            searchable directory page
- ``/connectors/<id>/``       shareable service detail page
- ``/connectors/index.json``  version-1 index with per-file size and SHA-256,
                              protocol-branched: one non-empty ``connectors``
                              array where every entry declares its protocol
                              explicitly; there is no top-level ``mcp`` array
                              and no compatibility fallback
- ``/connectors/<id>/<version>/<file>`` byte-identical fixed resources

The catalog distributes auditable configuration templates only. MCP stdio
definitions declare literal ``command`` and ``args`` plus typed config and
credential env targets; the host never downloads executable code on its own
and requires explicit launch approval before executing any local command.
"""

from __future__ import annotations

import hashlib
import html
import importlib.util
import json
import re
import subprocess
import sys
from pathlib import Path


REPO = Path(__file__).resolve().parents[3]
GITHUB = "https://github.com/holon-run/holon"
TEXT_METHODS = ("get", "put", "post", "delete", "options", "head", "patch")
PREFERRED_CATEGORY_ORDER = (
    "developer-tools",
    "communication",
    "productivity",
    "business",
    "finance",
    "blockchain",
)


def load_display_overrides(repo: Path, connector_ids: set[str]) -> dict[str, dict]:
    display_path = repo / "docs/website/connector-display.json"
    if not display_path.exists() and not display_path.is_symlink():
        return {}
    regular(display_path)
    data = json.loads(display_path.read_text(encoding="utf-8"))
    if (
        not isinstance(data, dict)
        or type(data.get("schema")) is not int
        or data["schema"] != 1
        or not isinstance(data.get("connectors"), dict)
    ):
        raise ValueError("invalid connector display schema")
    overrides = data["connectors"]
    stale = set(overrides) - connector_ids
    if stale:
        raise ValueError(f"stale connector display overrides: {', '.join(sorted(stale))}")
    for cid, entry in overrides.items():
        if not isinstance(entry, dict):
            raise ValueError(f"{cid}: connector display entry must be an object")
        allowed_top = {"supportsEvents", "recommendedIdleTtlSecs", "en", "zh-CN"}
        if set(entry) - allowed_top:
            raise ValueError(f"{cid}: unknown connector display keys {sorted(set(entry) - allowed_top)}")
        if "supportsEvents" in entry and type(entry["supportsEvents"]) is not bool:
            raise ValueError(f"{cid}: supportsEvents must be a boolean")
        if "recommendedIdleTtlSecs" in entry and (
            type(entry["recommendedIdleTtlSecs"]) is not int or entry["recommendedIdleTtlSecs"] <= 0
        ):
            raise ValueError(f"{cid}: recommendedIdleTtlSecs must be a positive integer")
        for locale_key in ("en", "zh-CN"):
            if locale_key in entry:
                loc = entry[locale_key]
                if not isinstance(loc, dict) or set(loc) - {"summary", "note"}:
                    raise ValueError(f"{cid}.{locale_key}: invalid localized connector display fields")
                for field_key, val in loc.items():
                    if not isinstance(val, str) or not val.strip() or any(ord(ch) < 32 for ch in val):
                        raise ValueError(f"{cid}.{locale_key}.{field_key}: expected non-empty single-line text")
    return overrides


def localized_connector_summary(connector: dict, display_overrides: dict | None, locale: str) -> str:
    if display_overrides:
        loc = display_overrides.get(connector["id"], {}).get(locale, {})
        if isinstance(loc.get("summary"), str) and loc["summary"].strip():
            return loc["summary"]
    return connector["summary"]


def localized_connector_note(connector: dict, display_overrides: dict | None, locale: str) -> str:
    if display_overrides:
        loc = display_overrides.get(connector["id"], {}).get(locale, {})
        if isinstance(loc.get("note"), str) and loc["note"].strip():
            return loc["note"]
    return ""


def connector_supports_events(connector: dict, display_overrides: dict | None) -> bool:
    if not display_overrides:
        return False
    return bool(display_overrides.get(connector["id"], {}).get("supportsEvents", False))


def connector_recommended_idle_ttl(connector: dict, display_overrides: dict | None) -> int | None:
    if not display_overrides:
        return None
    ttl = display_overrides.get(connector["id"], {}).get("recommendedIdleTtlSecs")
    return ttl if type(ttl) is int and ttl > 0 else None


def load_validator():
    spec = importlib.util.spec_from_file_location(
        "connector_validator", REPO / "scripts/validate-connectors.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


if sys.version_info < (3, 11):
    raise SystemExit("Connector catalog requires Python 3.11+.")

VALIDATOR = load_validator()
YAML = VALIDATOR.YAML


def regular(path: Path, directory=False):
    if path.is_symlink() or not (path.is_dir() if directory else path.is_file()):
        raise ValueError(f"{path}: expected a non-symlink {'directory' if directory else 'file'}")


def escape(value):
    return html.escape(str(value), quote=True)


def operations(schema: dict):
    result = []
    for path, item in (schema.get("paths") or {}).items():
        for method in TEXT_METHODS:
            if method in item:
                result.append({
                    "method": method.upper(),
                    "path": path,
                    "operationId": item[method].get("operationId", ""),
                })
    return result


def version_key(version: str):
    """Sort key for three-part package versions (semantic, not lexicographic)."""
    parts = []
    for part in version.split("."):
        try:
            parts.append((0, int(part), ""))
        except ValueError:
            parts.append((1, 0, part))
    return parts


def version_files(version_dir: Path, connector_id: str, version: str) -> list:
    files = []
    for relative in ["connector.yaml"] + sorted(
        path.name for path in version_dir.iterdir() if path.name != "connector.yaml"
    ):
        data = (version_dir / relative).read_bytes()
        files.append({
            "path": f"{connector_id}/{version}/{relative}",
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        })
    return files


def display_connectors(catalog: dict) -> list:
    """One record per connector id; the single index array is already merged.

    The array order follows catalog["connectors"], which read_catalog builds
    alphabetically and build() reorders by the registry's displayOrder ranking
    (ids absent from displayOrder stay alphabetical after the ranked ones).
    """
    connectors = list(catalog["connectors"])
    for connector in connectors:
        connector["versions"].sort(key=lambda version: version_key(version["version"]))
    return connectors


def apply_display_order(catalog: dict, registry: dict | None) -> None:
    if registry is None:
        return
    ranking = {connector_id: rank for rank, connector_id in enumerate(registry.get("display_order", []))}
    if not ranking:
        return
    catalog["connectors"].sort(
        key=lambda connector: (ranking.get(connector["id"], len(ranking)), connector["id"])
    )


def read_catalog(repo: Path, sha: str) -> dict:
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("source SHA must be a full lowercase commit SHA")
    VALIDATOR.validate_catalog(repo / "connectors")
    root = repo / "connectors"
    connectors = []
    for connector_id in sorted(entry.name for entry in root.iterdir() if entry.is_dir()):
        if connector_id == "icons":
            continue
        versions = []
        manifests = {}
        protocol = None
        mcp_transport = None
        for version in sorted((path.name for path in (root / connector_id).iterdir()), key=version_key):
            version_dir = root / connector_id / version
            manifest = YAML.parse_file(version_dir / "connector.yaml")
            manifests[version] = manifest
            if protocol is None:
                protocol = manifest["protocol"]
            elif manifest["protocol"] != protocol:
                # Unreachable after validate_catalog enforces protocol fixity
                # per id; kept explicit so the generator contract is total.
                raise ValueError(
                    f"connectors/{connector_id}: versions switch protocol "
                    f"({protocol} -> {manifest['protocol']}); publish a new id instead")
            if protocol == "mcp":
                current_transport = manifest["transport"]
                if mcp_transport is None:
                    mcp_transport = current_transport
                elif current_transport != mcp_transport:
                    raise ValueError(
                        f"connectors/{connector_id}: MCP versions switch transport "
                        f"({mcp_transport} -> {current_transport}); publish a new id instead")
            entry = {"version": version}
            if protocol == "openapi3":
                # The restricted YAML reader returns strings. The validated
                # `sensitive: true` flag must be a boolean in the public index.
                for field in manifest["auth"].get("fields", []):
                    field["sensitive"] = field["sensitive"] == "true"
                schema = YAML.parse_file(version_dir / str(manifest["apiSchema"]))
                entry["baseUrl"] = manifest["baseUrl"]
                # The v1 index remains readable by dynamic-only clients. The
                # complete declaration lives in the digest-pinned manifest.
                auth = manifest["auth"].copy()
                if auth["type"] == "headers":
                    auth["headers"] = [h for h in auth["headers"] if "{" in h["template"]]
                entry["auth"] = auth
            elif protocol == "mcp" and manifest["transport"] == "stdio":
                entry["transport"] = manifest["transport"]
                entry["command"] = manifest["command"]
                entry["args"] = VALIDATOR.normalize_mcp_args(
                    manifest["args"], f"connectors/{connector_id}/{version}/connector.yaml"
                )
            elif protocol == "mcp" and manifest["transport"] == "streamable_http":
                entry["transport"] = manifest["transport"]
                entry["baseUrl"] = manifest["baseUrl"]
                # Keep v1 index entries compatible with older clients that
                # only accept { "type": "none" | "bearer" | "oauth" }.
                # Optional auth.deviceCode lives in the digest-pinned manifest.
                entry["auth"] = {"type": manifest["auth"]["type"]}
                entry["permissions"] = manifest["permissions"]
            elif protocol == "graphql":
                entry["baseUrl"] = manifest["baseUrl"]
                entry["auth"] = manifest["auth"]
            elif protocol == "jsonrpc":
                openrpc_doc = json.loads((version_dir / str(manifest["apiSchema"])).read_text(encoding="utf-8"))
                entry["baseUrl"] = manifest["baseUrl"]
                entry["apiSchema"] = manifest["apiSchema"]
                entry["auth"] = manifest["auth"]
            else:
                raise ValueError(f"connectors/{connector_id}/{version}: unsupported protocol branch")
            entry["requires"] = manifest["requires"]
            entry["description"] = manifest.get("description", "README.md")
            entry["files"] = version_files(version_dir, connector_id, version)
            if protocol == "openapi3":
                entry["operations"] = operations(schema)
            elif protocol == "jsonrpc":
                entry["methods"] = [method["name"] for method in openrpc_doc["methods"]]
            elif protocol == "mcp" and manifest["transport"] == "stdio":
                if "config" in manifest:
                    entry["config"] = [
                        {
                            "name": field["name"],
                            "type": field["type"],
                            "env": field["env"],
                            "required": field.get("required") in ("true", True),
                            **(
                                {"values": field["values"]}
                                if "values" in field and field["values"] not in (None, "")
                                else {}
                            ),
                            **(
                                {"default": field["default"]}
                                if "default" in field
                                else {}
                            ),
                        }
                        for field in manifest["config"]
                    ]
                if "credentials" in manifest:
                    # The restricted YAML reader returns strings. Emit the
                    # validated boolean flags as JSON booleans to match
                    # connectors/index.schema.json.
                    entry["credentials"] = [
                        {
                            "name": slot["name"],
                            "sensitive": slot["sensitive"] in ("true", True),
                            "env": slot["env"],
                            "required": slot.get("required", "true") in ("true", True),
                        }
                        for slot in manifest["credentials"]
                    ]
                if "permissions" in manifest:
                    entry["permissions"] = manifest["permissions"]
            entry["sourcePath"] = f"connectors/{connector_id}/{version}"
            versions.append(entry)
        latest = manifests[versions[-1]["version"]]
        connector_entry = {
            "id": connector_id,
            "name": latest["name"],
            "summary": latest["summary"],
            "protocol": protocol,
            "versions": versions,
        }
        icon = root / "icons" / f"{connector_id}.png"
        if icon.is_file():
            connector_entry["icon"] = f"icons/{connector_id}.png"
        if "categories" in latest:
            connector_entry["categories"] = list(latest["categories"])
        connectors.append(connector_entry)
    if not connectors:
        raise ValueError("official connector catalog is empty")
    if not any(connector["protocol"] == "openapi3" for connector in connectors):
        # Content rule for the official site, not a schema limit: one protocol
        # may express a pure MCP catalog, but holon.run also publishes OpenAPI.
        raise ValueError("official connector catalog must publish at least "
                         "one openapi3 connector")
    return {"schema": 1, "basePath": "/connectors/",
            "source": {"repo": "holon-run/holon", "ref": sha, "sha": sha},
            "connectors": connectors}


def _connector_branch_key(connector: dict) -> str:
    protocol = connector["protocol"]
    if protocol == "mcp":
        transport = connector["versions"][-1].get("transport", "stdio")
        return f"mcp:{transport}"
    return protocol


def effective_categories(connector: dict, registry: dict | None) -> list[str]:
    """Resolve display categories: explicit latest manifest wins over official default."""
    explicit = connector.get("categories")
    if isinstance(explicit, list) and explicit:
        return list(explicit)
    if registry is None:
        return []
    return list(registry["defaults"].get(connector["id"], []))


def category_label(slug: str, registry: dict | None, locale: str) -> str:
    if registry is not None:
        labels = registry["labels_by_slug"].get(slug)
        if labels:
            return labels["zh-CN" if locale == "zh-CN" else "en"]
    return slug


def available_categories(connectors: list[dict], registry: dict | None) -> list[str]:
    present: set[str] = set()
    for connector in connectors:
        present.update(effective_categories(connector, registry))
    ordered: list[str] = []
    for slug in PREFERRED_CATEGORY_ORDER:
        if slug in present:
            ordered.append(slug)
            present.remove(slug)
    if registry is not None:
        for item in registry["categories"]:
            slug = item["slug"]
            if slug in present:
                ordered.append(slug)
                present.remove(slug)
    ordered.extend(sorted(present))
    return ordered


def render_category_badges(categories: list[str], registry: dict | None, locale: str) -> str:
    if not categories:
        return ""
    tags = "".join(
        f'<span class="connector-category" data-category-slug="{escape(slug)}">'
        f'{escape(category_label(slug, registry, locale))}</span>'
        for slug in categories
    )
    return f'<div class="connector-categories">{tags}</div>'


CATALOG_PUBLIC_BASE = "/connectors/"


def render_logo(connector: dict, *, size: int = 32) -> str:
    icon = connector.get("icon")
    if not icon:
        return ""
    return (
        f'<img class="connector-logo" src="{CATALOG_PUBLIC_BASE}{escape(icon)}" width="{size}" height="{size}" '
        'alt="" aria-hidden="true" loading="lazy" decoding="async">'
    )


def _protocol_chip_label(branch_key: str, zh: bool) -> str:
    labels = {
        "mcp:stdio": ("MCP stdio", "MCP stdio"),
        "mcp:streamable_http": ("Remote MCP", "远程 MCP"),
        "openapi3": ("OpenAPI", "OpenAPI"),
        "graphql": ("GraphQL", "GraphQL"),
        "jsonrpc": ("JSON-RPC", "JSON-RPC"),
    }
    pair = labels.get(branch_key)
    if pair:
        return pair[1 if zh else 0]
    return branch_key


def render_directory(
    catalog: dict,
    locale: str,
    registry: dict | None = None,
    display_overrides: dict | None = None,
) -> str:
    zh = locale == "zh-CN"
    base = "/zh-CN" if zh else ""
    title = "连接器目录" if zh else "Connector Catalog"
    summary = (
        "将外部研发协作、办公通讯与数据服务接入你的常驻 Agent，按需调用工具或订阅事件唤醒。"
        if zh else
        "Connect external engineering, messaging, and data services to your agents with scoped tools and event wakes."
    )
    notice = ("这是构建快照，不是实时注册表。安装前请检查目标地址、认证方式与所需客户端能力；目录只分发声明式数据，不含可执行代码或凭据。" if zh else
              "This is a build snapshot, not a live registry. Review the target, authentication, and required client capabilities before installing. The catalog distributes declarative data only: no executable code, no credentials.")
    connectors = catalog["connectors"]
    branch_labels = [
        ("mcp:stdio", "MCP stdio", "MCP stdio"),
        ("mcp:streamable_http", "Remote MCP", "远程 MCP"),
        ("openapi3", "OpenAPI", "OpenAPI"),
        ("graphql", "GraphQL", "GraphQL"),
        ("jsonrpc", "JSON-RPC", "JSON-RPC"),
    ]
    sections = [
        (branch_key, en_label, zh_label, [c for c in connectors if _connector_branch_key(c) == branch_key])
        for branch_key, en_label, zh_label in branch_labels
    ]
    sections = [(bk, en_label, zh_label, entries) for bk, en_label, zh_label, entries in sections if entries]
    categories_present = available_categories(connectors, registry)
    category_buttons = [
        f'<button type="button" class="connector-filter-btn" data-connector-category="" aria-pressed="true">'
        f'{"全部" if zh else "All"} <span>{len(connectors)}</span></button>'
    ]
    for slug in categories_present:
        count = sum(1 for c in connectors if slug in effective_categories(c, registry))
        label = category_label(slug, registry, locale)
        category_buttons.append(
            f'<button type="button" class="connector-filter-btn" data-connector-category="{escape(slug)}" aria-pressed="false">'
            f'{escape(label)} <span>{count}</span></button>'
        )
    event_count = sum(1 for c in connectors if connector_supports_events(c, display_overrides))
    events_toggle = ""
    if event_count > 0:
        events_toggle = (
            f'<button type="button" class="connector-filter-btn connector-filter-btn--events" '
            f'data-connector-events-only aria-pressed="false">'
            f'{"支持事件唤醒" if zh else "Event wake"} <span>{event_count}</span></button>'
        )
    protocol_select = ""
    if len(sections) > 1:
        options = [f'<option value="all">{"全部协议" if zh else "All protocols"}</option>']
        for branch_key, en_label, zh_label, _entries in sections:
            options.append(
                f'<option value="{escape(branch_key)}">{escape(zh_label if zh else en_label)}</option>'
            )
        protocol_select = (
            '<div class="connector-branch-filter" data-branch-wrap hidden>'
            f'<label for="connector-branch-select">{"协议" if zh else "Protocol"}</label>'
            '<select id="connector-branch-select" data-branch-filter>'
            + "".join(options)
            + '</select></div>'
        )
    guide_links = (
        f'<p class="connector-guide-links">'
        f'<a href="{base}/concepts/connectors-and-access">{"连接器与访问控制 →" if zh else "Connectors and access →"}</a>'
        f'<span>·</span>'
        f'<a href="{base}/guides/connect-mcp-event-sources">{"如何接入 MCP 事件源与工具 →" if zh else "Connect MCP event sources & tools →"}</a>'
        f'<span>·</span>'
        f'<a href="{base}/guides/connect-http-connectors">{"如何接入 HTTP API 连接器 →" if zh else "Connect HTTP APIs as agent tools →"}</a>'
        f'</p>'
    )
    result = [
        "---\n"
        f'title: {json.dumps(title, ensure_ascii=False)}\n'
        f'summary: {json.dumps(summary, ensure_ascii=False)}\n---\n',
        '<div class="connector-directory">',
        '<header class="connector-directory-heading">'
        f'<p class="template-eyebrow">{"外部工具与事件源" if zh else "TOOLS & EVENT SOURCES"}</p>'
        f'<h1>{title}</h1><p>{escape(summary)}</p>{guide_links}</header>',
        '<div class="connector-toolbar">'
        '<div class="connector-controls">'
        '<div class="connector-search" data-connector-search hidden>'
        f'<label for="connector-query">{"搜索连接器" if zh else "Search connectors"}</label>'
        f'<input id="connector-query" type="search" placeholder="{"搜索名称、ID、简介或分类…" if zh else "Search names, IDs, summaries, or categories…"}" '
        'autocomplete="off" aria-controls="connector-catalog"></div>'
        f'{protocol_select}'
        f'{events_toggle}'
        '</div>'
        f'<div class="connector-filters" role="group" aria-label="{"连接器分类" if zh else "Connector categories"}" data-connector-category-filters>'
        + "".join(category_buttons)
        + '</div></div>',
        '<p class="connector-results" role="status" data-connector-results hidden></p>',
        '<div class="connector-catalog" id="connector-catalog">',
    ]
    for branch_key, en_label, zh_label, entries in sections:
        result.append(f'<section class="connector-section" data-connector-section="{escape(branch_key)}">')
        if len(sections) > 1:
            heading = f'{zh_label} 连接器' if zh else f'{en_label} connectors'
            result.append(
                f'<div class="connector-section-head">'
                f'<h2 class="connector-protocol">{escape(heading)}</h2>'
                f'<span class="connector-section-count">{len(entries)}</span></div>'
            )
        result.append('<ul class="connector-list">')
        for connector in entries:
            href = f'{base}/connectors/{connector["id"]}/'
            latest_ver = connector["versions"][-1]["version"]
            ver_count = len(connector["versions"])
            ver_label = (
                f'v{latest_ver}（共 {ver_count} 版）' if (zh and ver_count > 1)
                else f'v{latest_ver} ({ver_count} versions)' if ver_count > 1
                else f'v{latest_ver}'
            )
            cats = effective_categories(connector, registry)
            cat_attr = " ".join(cats)
            cat_labels = " ".join(category_label(slug, registry, locale) for slug in cats)
            summary_text = localized_connector_summary(connector, display_overrides, locale)
            supports_events = connector_supports_events(connector, display_overrides)
            search_blob = " ".join(
                part for part in (
                    connector["id"],
                    connector["name"],
                    connector["summary"],
                    summary_text if summary_text != connector["summary"] else "",
                    connector["protocol"],
                    branch_key,
                    cat_attr,
                    cat_labels,
                    "events event-wake 事件唤醒 inbox" if supports_events else "",
                ) if part
            )
            badges_html = render_category_badges(cats, registry, locale)
            logo_html = render_logo(connector)
            chip_html = f'<span class="connector-kind-chip">{escape(_protocol_chip_label(branch_key, zh))}</span>'
            event_html = (
                f'<span class="connector-event-badge">{"支持事件唤醒" if zh else "Event wake"}</span>'
                if supports_events else ""
            )
            result.append(
                f'<li class="connector-entry" data-connector-id="{escape(connector["id"])}" '
                f'data-branch="{escape(branch_key)}" '
                f'data-connector-categories="{escape(cat_attr)}" '
                f'data-connector-events="{"true" if supports_events else "false"}" '
                f'data-connector-search="{escape(search_blob)}">'
                f'<div class="connector-card-top">{chip_html}{event_html}</div>'
                f'<div class="connector-entry-head">{logo_html}'
                f'<h2><a href="{href}">{escape(connector["name"])}</a></h2></div>'
                f'{badges_html}'
                f'<p class="connector-summary">{escape(summary_text)}</p>'
                f'<p class="connector-meta"><code>{escape(connector["id"])}</code>'
                f'<span>{escape(ver_label)}</span></p></li>'
            )
        result.append('</ul>')
        result.append('</section>')
    result.extend([
        '</div>',
        '<div class="connector-empty" data-connector-empty hidden>'
        f'<p>{"没有符合当前筛选条件的连接器。" if zh else "No connectors match the current filters."}</p>'
        f'<button type="button" class="connector-clear-btn" data-connector-clear>'
        f'{"清除筛选" if zh else "Clear filters"}</button></div>',
        '<details class="connector-snapshot">'
        f'<summary>{"目录索引与构建快照信息" if zh else "Catalog index and build snapshot"}</summary>'
        f'<p>{escape(notice)}</p>'
        '<p><a href="/connectors/index.json">/connectors/index.json</a> · '
        f'<a href="{GITHUB}/tree/{catalog["source"]["sha"]}/connectors">{"目录源码" if zh else "Catalog source"}</a> · '
        f'<code>{catalog["source"]["sha"]}</code></p></details>',
        '</div>\n<script src="/assets/connector-catalog.js" defer></script>\n',
    ])
    return "\n\n".join(result)


def _render_quick_install(
    connector: dict,
    latest: dict,
    locale: str,
    display_overrides: dict | None,
) -> str:
    zh = locale == "zh-CN"
    base = "/zh-CN" if zh else ""
    cid = connector["id"]
    ver = latest["version"]
    is_mcp = connector["protocol"] == "mcp"
    is_stdio = is_mcp and latest.get("transport") == "stdio"

    req_configs = [field for field in latest.get("config", []) if field.get("required")]
    req_creds = [slot for slot in latest.get("credentials", []) if slot.get("required", True)]
    opt_creds = [slot for slot in latest.get("credentials", []) if not slot.get("required", True)]
    http_auth_type = (
        latest.get("auth", {}).get("type", "none")
        if isinstance(latest.get("auth"), dict)
        else "none"
    )
    needs_credential = bool(req_creds) or (not is_stdio and http_auth_type != "none")
    idle_ttl = connector_recommended_idle_ttl(connector, display_overrides)

    add_parts = [f"holon config connector add <CONNECTOR_ID>", f"  --package {cid}@{ver}"]
    for field in req_configs:
        add_parts.append(f"  --config {field['name']}=<{field['env']}>")
    if needs_credential:
        add_parts.append("  --credential <CREDENTIAL_PROFILE>")
    if idle_ttl:
        add_parts.append(f"  --idle-ttl-secs {idle_ttl}")

    register_lines = [f"holon config connector install {cid} --version {ver}"]
    if opt_creds and not needs_credential:
        slot_list = ", ".join(slot["name"] for slot in opt_creds)
        register_lines.append(
            f"# 可选凭据槽 ({slot_list})：如需认证可追加 --credential <CREDENTIAL_PROFILE>"
            if zh else
            f"# Optional credential slot ({slot_list}): append --credential <CREDENTIAL_PROFILE> if needed"
        )
    register_lines.append(" \\\n".join(add_parts))
    register_commands = "\n".join(register_lines)

    req_cred_html = ", ".join(f"<code>{escape(slot['name'])}</code>" for slot in req_creds)
    req_cfg_html = ", ".join(f"<code>{escape(field['name'])}</code>" for field in req_configs)

    if zh:
        overwrite_clause = (
            "请将 <code>&lt;CONNECTOR_ID&gt;</code> 替换为新的实例 ID；对已有同名实例重新执行 "
            "<code>add</code> 会覆盖原凭据绑定与配置"
            + ("，并重置启动审批。" if is_stdio else "。")
        )
        if req_creds and req_configs:
            req_clause = (
                f"此包包含必填配置（{req_cfg_html}）与必填凭据槽（{req_cred_html}），"
                "请先创建宿主机凭据配置并在注册时一并传入。"
            )
        elif req_creds:
            req_clause = (
                f"此包包含必填凭据槽（{req_cred_html}），请先在宿主机创建凭据配置并通过 "
                "<code>--credential</code> 绑定。"
            )
        elif req_configs:
            req_clause = f"此包包含必填类型化配置（{req_cfg_html}），请在注册时通过 <code>--config</code> 传入。"
        elif needs_credential:
            req_clause = (
                f"此连接器需要 <code>{escape(http_auth_type)}</code> 凭据配置，请先在宿主机创建并通过 "
                "<code>--credential</code> 绑定。"
            )
        else:
            req_clause = "安装与注册不会直接启动本地命令或授予 Agent 权限。"
        step1_title = "1. 安装包并注册新实例"
        step1_note = f"{overwrite_clause}{req_clause}"
    else:
        overwrite_clause = (
            "Replace <code>&lt;CONNECTOR_ID&gt;</code> with a new instance ID; re-running "
            "<code>add</code> on an existing ID overwrites its stored credential binding and configuration"
            + (" and resets launch approval." if is_stdio else ".")
        )
        if req_creds and req_configs:
            req_clause = (
                f" Create a host credential profile first and pass both the required configuration "
                f"({req_cfg_html}) and required credential slots ({req_cred_html})."
            )
        elif req_creds:
            req_clause = (
                f" Create a host credential profile for the required credential slot ({req_cred_html}) "
                "and bind it with <code>--credential</code>."
            )
        elif req_configs:
            req_clause = (
                f" Supply the required typed configuration ({req_cfg_html}) with <code>--config</code>."
            )
        elif needs_credential:
            req_clause = (
                f" Create a compatible <code>{escape(http_auth_type)}</code> credential profile first "
                "and bind it with <code>--credential</code>."
            )
        else:
            req_clause = " Installing and registering a package never launches commands or grants agent access."
        step1_title = "1. Install package and register a new instance"
        step1_note = f"{overwrite_clause}{req_clause}"

    if is_stdio:
        activate_commands = "\n".join([
            "holon config connector show <CONNECTOR_ID>",
            "holon config connector approve-launch <CONNECTOR_ID>",
            "holon config connector sync <CONNECTOR_ID>",
        ])
        step2_title = "2. 核对启动命令、审批并同步" if zh else "2. Review command, approve launch, and sync"
        step2_note = (
            "确认必填凭据与配置均已绑定后，先用 <code>show</code> 核对包声明的启动命令、参数与环境变量映射，"
            "再执行启动审批与同步（缺少必填凭据或配置时，<code>approve-launch</code> 会直接拒绝）："
            if zh else
            "Once required credentials and configuration are bound, run <code>show</code> to verify the "
            "declared command, arguments, and environment mappings before approving local launch and syncing "
            "(missing required slots cause <code>approve-launch</code> to fail closed):"
        )
    else:
        activate_commands = "\n".join([
            "holon config connector show <CONNECTOR_ID>",
            "holon config connector sync <CONNECTOR_ID>",
        ])
        step2_title = "2. 核对配置并同步" if zh else "2. Review configuration and sync"
        step2_note = (
            "先用 <code>show</code> 核对端点与凭据绑定，再同步可用工具定义："
            if zh else
            "Run <code>show</code> to verify the endpoint and credential binding, then sync available tools:"
        )

    guide_href = f"{base}/guides/connect-mcp-event-sources" if is_mcp else f"{base}/guides/connect-http-connectors"
    guide_label = (
        ("接入 MCP 事件源与工具指南" if zh else "Connect MCP event sources & tools")
        if is_mcp
        else ("接入 HTTP API 连接器指南" if zh else "Connect HTTP APIs as agent tools")
    )
    heading = "快速安装与启用" if zh else "Quick install and activation"
    hint = (
        f'也可在 <strong>Web GUI → 设置 → 连接器</strong> 中按上述顺序完成安装、凭据绑定、启动审批与 Agent 授权；完整说明参见'
        f'<a href="{guide_href}">{escape(guide_label)}</a>。'
        if zh else
        f'You can also complete installation, credential binding, launch approval, and agent access in '
        f'<strong>Web GUI → Settings → Connectors</strong>. See <a href="{guide_href}">{escape(guide_label)}</a> for full setup.'
    )
    return (
        f'<section class="connector-install-box">'
        f'<h2>{heading}</h2>'
        f'<div class="connector-install-step">'
        f'<h3>{step1_title}</h3>'
        f'<p class="connector-install-note">{step1_note}</p>'
        f'<pre><code>{escape(register_commands)}</code></pre>'
        f'</div>'
        f'<div class="connector-install-step">'
        f'<h3>{step2_title}</h3>'
        f'<p class="connector-install-note">{step2_note}</p>'
        f'<pre><code>{escape(activate_commands)}</code></pre>'
        f'</div>'
        f'<p class="connector-install-hint">{hint}</p>'
        f'</section>'
    )


def render_detail(
    catalog: dict,
    connector: dict,
    locale: str,
    registry: dict | None = None,
    display_overrides: dict | None = None,
) -> str:
    zh = locale == "zh-CN"
    base = "/zh-CN" if zh else ""
    title = f'{connector["name"]} · {"连接器" if zh else "Connector"}'
    summary_text = localized_connector_summary(connector, display_overrides, locale)
    note_text = localized_connector_note(connector, display_overrides, locale)
    supports_events = connector_supports_events(connector, display_overrides)
    branch_key = _connector_branch_key(connector)
    cats = effective_categories(connector, registry)
    badges_html = render_category_badges(cats, registry, locale)
    logo_html = render_logo(connector, size=48)
    latest = connector["versions"][-1]
    chip_html = f'<span class="connector-kind-chip">{escape(_protocol_chip_label(branch_key, zh))}</span>'
    event_html = (
        f'<span class="connector-event-badge">{"支持事件唤醒" if zh else "Event wake"}</span>'
        if supports_events else ""
    )
    latest_badge = f'<span class="connector-version-chip">v{escape(latest["version"])}</span>'
    result = [
        "---\n"
        f'title: {json.dumps(title, ensure_ascii=False)}\n'
        f'summary: {json.dumps(summary_text, ensure_ascii=False)}\n---\n',
        '<div class="connector-detail">',
        f'<a class="connector-back" href="{base}/connectors/">← {"全部连接器" if zh else "All connectors"}</a>',
        f'<div class="connector-card-top">{chip_html}{event_html}{latest_badge}</div>',
        f'<div class="connector-heading">{logo_html}'
        f'<h1>{escape(connector["name"])}</h1></div>',
        f'<p class="connector-lead-summary">{escape(summary_text)}</p>',
        f'<p class="connector-meta"><code>{escape(connector["id"])}</code></p>',
    ]
    if badges_html:
        result.append(badges_html)
    if note_text:
        result.append(f'<p class="connector-callout">{escape(note_text)}</p>')
    result.append(_render_quick_install(connector, latest, locale, display_overrides))

    versions_desc = list(reversed(connector["versions"]))
    for idx, version in enumerate(versions_desc):
        is_latest = idx == 0
        capabilities = '</code> <code>'.join(
            escape(capability) for capability in version["requires"]["capabilities"]
        )
        facts = [
            f'<dt>{"协议" if zh else "Protocol"}</dt><dd><code>{escape(connector["protocol"])}</code></dd>',
        ]
        tail = []
        if connector["protocol"] == "openapi3":
            facts.append(
                f'<dt>{"目标地址" if zh else "Base URL"}</dt><dd><code>{escape(version["baseUrl"])}</code></dd>')
            facts.append(
                f'<dt>{"认证" if zh else "Authentication"}</dt><dd><code>{escape(version["auth"]["type"])}</code></dd>')
            facts.append(
                f'<dt>{"所需能力" if zh else "Required capabilities"}</dt><dd><code>{capabilities}</code></dd>')
            tail.append(f'<h3>{"操作" if zh else "Operations"}</h3>')
            tail.append('<ul class="connector-operations">')
            for operation in version["operations"]:
                tail.append(
                    f'<li><code>{escape(operation["method"])}</code> <code>{escape(operation["path"])}</code>'
                    f' — <code>{escape(operation["operationId"])}</code></li>'
                )
            tail.append('</ul>')
        elif connector["protocol"] == "graphql":
            facts.append(
                f'<dt>{"目标地址" if zh else "Base URL"}</dt><dd><code>{escape(version["baseUrl"])}</code></dd>')
            facts.append(
                f'<dt>{"认证" if zh else "Authentication"}</dt><dd><code>{escape(version["auth"]["type"])}</code></dd>')
            facts.append(
                f'<dt>{"所需能力" if zh else "Required capabilities"}</dt><dd><code>{capabilities}</code></dd>')
            discovery_note = (
                "工具集在运行时通过 GraphQL introspection 动态发现；配置认证时，introspection 请求会向该端点发送凭据。包锁定的是端点与认证定义，不锁定远端动态工具集。"
                if zh else
                "Tools are discovered dynamically at runtime via GraphQL introspection; when authentication is configured, introspection requests may send credentials to this endpoint. The package locks the endpoint and auth definition, not the remote dynamic toolset."
            )
            tail.append(f'<p class="connector-dynamic-note">{escape(discovery_note)}</p>')
        elif connector["protocol"] == "jsonrpc":
            facts.append(
                f'<dt>{"目标地址" if zh else "Base URL"}</dt><dd><code>{escape(version["baseUrl"])}</code></dd>')
            facts.append(
                f'<dt>{"描述文件" if zh else "API schema"}</dt><dd><code>{escape(version["apiSchema"])}</code></dd>')
            facts.append(
                f'<dt>{"认证" if zh else "Authentication"}</dt><dd><code>{escape(version["auth"]["type"])}</code></dd>')
            facts.append(
                f'<dt>{"所需能力" if zh else "Required capabilities"}</dt><dd><code>{capabilities}</code></dd>')
            tail.append(f'<h3>{"方法" if zh else "Methods"}</h3>')
            tail.append('<ul class="connector-methods">')
            for method_name in version["methods"]:
                tail.append(f'<li><code>{escape(method_name)}</code></li>')
            tail.append('</ul>')
        elif connector["protocol"] == "mcp" and version["transport"] == "streamable_http":
            facts.append(
                f'<dt>{"传输" if zh else "Transport"}</dt><dd><code>{escape(version["transport"])}</code></dd>')
            facts.append(
                f'<dt>{"目标地址" if zh else "Base URL"}</dt><dd><code>{escape(version["baseUrl"])}</code></dd>')
            facts.append(
                f'<dt>{"认证" if zh else "Authentication"}</dt><dd><code>{escape(version["auth"]["type"])}</code></dd>')
            facts.append(
                f'<dt>{"所需能力" if zh else "Required capabilities"}</dt><dd><code>{capabilities}</code></dd>')
            permissions = '</code> <code>'.join(
                escape(permission) for permission in version["permissions"]
            )
            facts.append(
                f'<dt>{"所需权限" if zh else "Required permissions"}</dt><dd><code>{permissions}</code></dd>')
            discovery_note = (
                "工具集在运行时通过远端 MCP 端点动态发现；包不启动本地进程，锁定的是端点、认证与权限定义而非远端动态工具集。"
                if zh else
                "Tools are discovered dynamically at runtime through the remote MCP endpoint; this package never launches a local subprocess and locks the endpoint, auth, and permission definition rather than the remote dynamic toolset."
            )
            tail.append(f'<p class="connector-dynamic-note">{escape(discovery_note)}</p>')
        else:
            facts.append(
                f'<dt>{"传输" if zh else "Transport"}</dt><dd><code>{escape(version["transport"])}</code></dd>')
            facts.append(
                f'<dt>{"命令" if zh else "Command"}</dt>'
                f'<dd><code>{escape(version["command"])}</code></dd>')
            if version.get("args"):
                args_html = " ".join(f'<code>{escape(arg)}</code>' for arg in version["args"])
            else:
                args_html = f'<em>{"无参数" if zh else "no arguments"}</em>'
            facts.append(
                f'<dt>{"参数" if zh else "Arguments"}</dt><dd>{args_html}</dd>')
            facts.append(
                f'<dt>{"所需能力" if zh else "Required capabilities"}</dt><dd><code>{capabilities}</code></dd>')
            if "permissions" in version:
                permissions = '</code> <code>'.join(
                    escape(permission) for permission in version["permissions"]
                )
                facts.append(
                    f'<dt>{"所需权限" if zh else "Required permissions"}</dt><dd><code>{permissions}</code></dd>')
            if "config" in version:
                tail.append(f'<h3>{"类型化配置" if zh else "Typed configuration"}</h3>')
                tail.append('<ul class="connector-config">')
                for field in version["config"]:
                    req_label = (
                        ("必填" if zh else "required")
                        if field.get("required")
                        else ("可选" if zh else "optional")
                    )
                    line = (
                        f'<li><code>{escape(field["name"])}</code> · <code>{escape(field["type"])}</code>'
                        f' · {"环境变量" if zh else "env"}: <code>{escape(field["env"])}</code> · {req_label}'
                    )
                    if field.get("values"):
                        values = ", ".join(escape(value) for value in field["values"])
                        line += f' · {"取值" if zh else "values"}: {values}'
                    if field.get("default"):
                        line += f' · {"默认" if zh else "default"}: <code>{escape(field["default"])}</code>'
                    tail.append(line + '</li>')
                tail.append('</ul>')
            if "credentials" in version:
                tail.append(f'<h3>{"凭据槽" if zh else "Credential slots"}</h3>')
                tail.append('<ul class="connector-credentials">')
                for slot in version["credentials"]:
                    req_label = (
                        ("必填" if zh else "required")
                        if slot.get("required", True)
                        else ("可选" if zh else "optional")
                    )
                    tail.append(
                        f'<li><code>{escape(slot["name"])}</code> · '
                        f'{"环境变量" if zh else "env"}: <code>{escape(slot["env"])}</code> · {req_label} · '
                        f'{"仅槽名与目标变量，值保存在宿主凭据库" if zh else "slot name and target env only; values stay in the host credential store"}</li>'
                    )
                tail.append('</ul>')

        files_items = "".join(
            f'<li><a href="/connectors/{file["path"]}"><code>/connectors/{escape(file["path"])}</code></a> '
            f'({file["bytes"]} {"字节" if zh else "bytes"}, SHA-256 <code>{escape(file["sha256"])}</code>)</li>'
            for file in version["files"]
        )
        resources_block = (
            f'<details class="connector-collapsible">'
            f'<summary>{"固定资源与 SHA-256 校验（" if zh else "Fixed resources & SHA-256 digests ("}'
            f'{len(version["files"])}{" 个文件）" if zh else " files)"}</summary>'
            f'<ul class="connector-files">{files_items}</ul>'
            f'<p><a href="{GITHUB}/tree/{catalog["source"]["sha"]}/{version["sourcePath"]}">'
            f'{"该版本源码（快照）" if zh else "Version source (snapshot)"}</a></p>'
            f'</details>'
        )

        if is_latest:
            latest_pill = f' <span class="connector-latest-pill">{"当前最新" if zh else "Latest"}</span>'
            result.extend([
                f'<h2>{escape(version["version"])}{latest_pill}</h2>',
                '<dl class="connector-facts">',
                *facts,
                '</dl>',
                *tail,
                resources_block,
            ])
        else:
            older_body = "\n".join([
                f'<h3>{escape(version["version"])}</h3>',
                '<dl class="connector-facts">',
                *facts,
                '</dl>',
                *tail,
                resources_block,
            ])
            result.append(
                f'<details class="connector-collapsible connector-older-version">'
                f'<summary>{"历史版本 " if zh else "Older version "}{escape(version["version"])}</summary>'
                f'{older_body}</details>'
            )
    result.append('</div>\n')
    return "\n\n".join(result)


def build(repo: Path, output: Path, sha: str):
    site = repo / "docs/website"
    regular(site, directory=True)
    if output.is_symlink():
        raise ValueError("output must not be a symlink")
    output = output.resolve()
    if output == site.resolve() or output in site.resolve().parents or output == repo.resolve():
        raise ValueError("output must not replace source content")
    if site.resolve() in output.parents and output.relative_to(site.resolve()).parts[0] != ".tools":
        raise ValueError("output inside the website must be under .tools")
    connectors_source = (repo / "connectors").resolve()
    if output == connectors_source or connectors_source in output.parents:
        raise ValueError("output must not replace connector sources")
    catalog = read_catalog(repo, sha)
    connector_ids = {entry["id"] for entry in catalog["connectors"]}
    categories_registry = VALIDATOR.load_and_validate_categories_registry(
        repo / "connectors",
        connector_ids,
    )
    display_overrides = load_display_overrides(repo, connector_ids)
    apply_display_order(catalog, categories_registry)
    content = output
    for locale in ("en", "zh-CN"):
        prefix = content / "zh-CN" if locale == "zh-CN" else content
        directory = prefix / "connectors"
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "README.md").write_text(
            render_directory(catalog, locale, categories_registry, display_overrides), encoding="utf-8"
        )
        for connector in display_connectors(catalog):
            detail = directory / connector["id"]
            detail.mkdir(exist_ok=True)
            (detail / "README.md").write_text(
                render_detail(catalog, connector, locale, categories_registry, display_overrides), encoding="utf-8"
            )
    data = content / "connectors"
    # Existing clients reject unknown connector-entry keys in index.json.
    # Keep the published key set unchanged; the website and runtime resolve
    # the canonical icons/<id>.png convention from catalog-level assets.
    published_catalog = dict(catalog)
    published_catalog["connectors"] = [
        {key: value for key, value in connector.items() if key != "icon"}
        for connector in catalog["connectors"]
    ]
    (data / "index.json").write_text(
        json.dumps(published_catalog, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    root = repo / "connectors"
    for connector in display_connectors(catalog):
        for version in connector["versions"]:
            version_dir = data / connector["id"] / version["version"]
            version_dir.mkdir(parents=True, exist_ok=True)
            source_dir = root / connector["id"] / version["version"]
            for file in version["files"]:
                name = file["path"].split("/", 2)[2]
                (version_dir / name).write_bytes((source_dir / name).read_bytes())
    icons_output = data / "icons"
    for connector in display_connectors(catalog):
        icon = connector.get("icon")
        if not icon:
            continue
        icons_output.mkdir(parents=True, exist_ok=True)
        filename = icon.split("/", 1)[1]
        (icons_output / filename).write_bytes((root / "icons" / filename).read_bytes())
    return catalog


def main():
    try:
        sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip()
        output = REPO / "docs/website/.tools/dist/content"
        if not output.is_dir():
            raise ValueError("run build-template-catalog.py first: the content root must exist")
        catalog = build(REPO, output, sha)
    except (OSError, ValueError, subprocess.CalledProcessError, YAML.YamlError) as error:
        print(f"Connector catalog build failed: {error}", file=sys.stderr)
        return 1
    count = sum(len(connector["versions"]) for connector in catalog["connectors"])
    print(f"Rendered {len(catalog['connectors'])} connector(s), {count} version(s) at {sha} into {output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
