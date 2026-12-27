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
                entry["auth"] = manifest["auth"]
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


def render_directory(catalog: dict, locale: str, registry: dict | None = None) -> str:
    zh = locale == "zh-CN"
    base = "/zh-CN" if zh else ""
    title = "连接器目录" if zh else "Connector Catalog"
    summary = ("发现可安装的服务连接器，按版本获取固定资源。" if zh else
               "Discover installable service connectors and fetch versioned, fixed resources.")
    notice = ("这是构建快照，不是实时注册表。安装前请检查目标地址、认证方式与所需客户端能力；目录只分发声明式数据，不含可执行代码或凭据。" if zh else
              "This is a build snapshot, not a live registry. Review the target, authentication, and required client capabilities before installing. The catalog distributes declarative data only: no executable code, no credentials.")
    connectors = catalog["connectors"]
    branch_labels = [
        ("openapi3", "OpenAPI", "OpenAPI"),
        ("mcp:stdio", "MCP stdio", "MCP stdio"),
        ("mcp:streamable_http", "Remote MCP", "远程 MCP"),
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
    result = [
        "---\n"
        f'title: {json.dumps(title, ensure_ascii=False)}\n'
        f'summary: {json.dumps(summary, ensure_ascii=False)}\n---\n',
        '<div class="connector-directory">',
        f'<h1>{title}</h1><p>{escape(summary)}</p>',
        '<div class="connector-toolbar">'
        '<div class="connector-controls">'
        '<div class="connector-search" data-connector-search hidden>'
        f'<label for="connector-query">{"搜索连接器" if zh else "Search connectors"}</label>'
        f'<input id="connector-query" type="search" placeholder="{"搜索名称、ID、简介或分类…" if zh else "Search names, IDs, summaries, or categories…"}" '
        'autocomplete="off" aria-controls="connector-catalog"></div>'
        f'{protocol_select}'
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
            result.append(f'<h2 class="connector-protocol">{escape(heading)}</h2>')
        result.append('<ul class="connector-list">')
        for connector in entries:
            href = f'{base}/connectors/{connector["id"]}/'
            versions = ", ".join(version["version"] for version in connector["versions"])
            cats = effective_categories(connector, registry)
            cat_attr = " ".join(cats)
            cat_labels = " ".join(category_label(slug, registry, locale) for slug in cats)
            search_blob = " ".join(
                part for part in (
                    connector["id"],
                    connector["name"],
                    connector["summary"],
                    connector["protocol"],
                    branch_key,
                    cat_attr,
                    cat_labels,
                ) if part
            )
            badges_html = render_category_badges(cats, registry, locale)
            logo_html = render_logo(connector)
            result.append(
                f'<li class="connector-entry" data-connector-id="{escape(connector["id"])}" '
                f'data-branch="{escape(branch_key)}" '
                f'data-connector-categories="{escape(cat_attr)}" '
                f'data-connector-search="{escape(search_blob)}">'
                f'<div class="connector-entry-head">{logo_html}'
                f'<h2><a href="{href}">{escape(connector["name"])}</a></h2></div>'
                f'{badges_html}'
                f'<p>{escape(connector["summary"])}</p>'
                f'<p class="connector-meta"><code>{escape(connector["id"])}</code> · '
                f'{"版本" if zh else "versions"}: {escape(versions)}</p></li>'
            )
        result.append('</ul>')
        result.append('</section>')
    result.extend([
        '</div>',
        '<div class="connector-empty" data-connector-empty hidden>'
        f'<p>{"没有符合当前筛选条件的连接器。" if zh else "No connectors match the current filters."}</p>'
        f'<button type="button" class="connector-clear-btn" data-connector-clear>'
        f'{"清除筛选" if zh else "Clear filters"}</button></div>',
        '<p><a href="/connectors/index.json">/connectors/index.json</a> · '
        f'<a href="{GITHUB}/tree/{catalog["source"]["sha"]}/connectors">{"目录源码" if zh else "Catalog source"}</a> · '
        f'<code>{catalog["source"]["sha"]}</code></p>',
        f'<p class="connector-note">{escape(notice)}</p>',
        '</div>\n<script src="/assets/connector-catalog.js" defer></script>\n',
    ])
    return "\n\n".join(result)


def render_detail(catalog: dict, connector: dict, locale: str, registry: dict | None = None) -> str:
    zh = locale == "zh-CN"
    base = "/zh-CN" if zh else ""
    title = f'{connector["name"]} · {"连接器" if zh else "Connector"}'
    cats = effective_categories(connector, registry)
    badges_html = render_category_badges(cats, registry, locale)
    logo_html = render_logo(connector, size=48)
    result = [
        "---\n"
        f'title: {json.dumps(title, ensure_ascii=False)}\n'
        f'summary: {json.dumps(connector["summary"], ensure_ascii=False)}\n---\n',
        '<div class="connector-detail">',
        f'<a class="connector-back" href="{base}/connectors/">← {"全部连接器" if zh else "All connectors"}</a>',
        f'<div class="connector-detail-head">{logo_html}'
        f'<h1>{escape(connector["name"])}</h1></div>',
        f'<p>{escape(connector["summary"])}</p>',
        f'<p class="connector-meta"><code>{escape(connector["id"])}</code></p>',
    ]
    if badges_html:
        result.append(badges_html)
    for version in connector["versions"]:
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
        result.extend([
            f'<h2>{escape(version["version"])}</h2>',
            '<dl class="connector-facts">',
            *facts,
            '</dl>',
            *tail,
        ])
        result.append(f'<h3>{"固定资源" if zh else "Fixed resources"}</h3>')
        result.append('<ul class="connector-files">')
        for file in version["files"]:
            result.append(
                f'<li><a href="/connectors/{file["path"]}"><code>/connectors/{escape(file["path"])}</code></a> '
                f'({file["bytes"]} {"字节" if zh else "bytes"}, SHA-256 <code>{escape(file["sha256"])}</code>)</li>'
            )
        result.append('</ul>')
        result.append(
            f'<p><a href="{GITHUB}/tree/{catalog["source"]["sha"]}/{version["sourcePath"]}">'
            f'{"该版本源码（快照）" if zh else "Version source (snapshot)"}</a></p>'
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
    categories_registry = VALIDATOR.load_and_validate_categories_registry(
        repo / "connectors",
        {entry["id"] for entry in catalog["connectors"]},
    )
    apply_display_order(catalog, categories_registry)
    content = output
    for locale in ("en", "zh-CN"):
        prefix = content / "zh-CN" if locale == "zh-CN" else content
        directory = prefix / "connectors"
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "README.md").write_text(
            render_directory(catalog, locale, categories_registry), encoding="utf-8"
        )
        for connector in display_connectors(catalog):
            detail = directory / connector["id"]
            detail.mkdir(exist_ok=True)
            (detail / "README.md").write_text(
                render_detail(catalog, connector, locale, categories_registry), encoding="utf-8"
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
