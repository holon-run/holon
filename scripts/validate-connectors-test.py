#!/usr/bin/env python3
"""Regression tests for the connector catalog validator and YAML subset parser."""

import json
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path


HERE = Path(__file__).resolve().parent
REPO = HERE.parent
VALIDATOR = runpy.run_path(str(HERE / "validate-connectors.py"))
YAML = runpy.run_path(str(HERE / "yaml_subset.py"))


def copy_catalog(target: Path) -> Path:
    shutil.copytree(REPO / "connectors", target / "connectors")
    return target / "connectors"


TEST_CATEGORIES_JSON = json.dumps(
    {
        "schema": 1,
        "categories": [
            {"slug": "finance", "labels": {"en": "Finance & Markets", "zh-CN": "金融行情"}},
            {"slug": "blockchain", "labels": {"en": "Blockchain", "zh-CN": "区块链"}},
            {"slug": "developer-tools", "labels": {"en": "Developer Tools", "zh-CN": "开发工具"}},
            {"slug": "communication", "labels": {"en": "Communication", "zh-CN": "通讯协作"}},
            {"slug": "productivity", "labels": {"en": "Productivity", "zh-CN": "办公效率"}},
            {"slug": "business", "labels": {"en": "Business", "zh-CN": "商业服务"}},
        ],
        "defaults": {},
    },
    indent=2,
) + "\n"


def write(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


MANIFEST = """formatVersion: 1
id: billing
version: 1.0.0
name: Billing
summary: Example billing service.
description: README.md
protocol: openapi3
baseUrl: https://api.billing.example.com
apiSchema: openapi.yaml
auth:
  type: bearer
requires:
  capabilities:
    - http
    - openapi3
"""


OPENAPI = """openapi: 3.0.3
info:
  title: Billing API
  version: 1.0.0
paths:
  /invoices:
    get:
      operationId: listInvoices
      responses:
        '200':
          description: OK
"""


# Isolated MCP stdio fixture: literal command + pinned args, fake credential
# slot names, no network target, no executable, no real secret. Real presets
# migrate into the catalog in a later stage; fixtures stay in tests only.
MCP_MANIFEST = """formatVersion: 1
id: demo-mcp
version: 1.0.0
name: Demo MCP
summary: Isolated stdio MCP fixture.
description: README.md
protocol: mcp
transport: stdio
command: npx
args:
  - -y
  - '@holon-run/demo-mcp@1.2.3'
config:
  - name: logLevel
    type: enum
    env: DEMO_LOG_LEVEL
    required: false
    values:
      - debug
      - info
    default: info
credentials:
  - name: apiToken
    sensitive: true
    env: DEMO_API_TOKEN
    required: true
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
"""


DESCRIPTION = "# Billing\n\nExample service.\n"

HEADER_AUTH = """type: headers
  fields:
    - name: clientId
      sensitive: true
    - name: clientSecret
      sensitive: true
  headers:
    - name: X-Client-Id
      template: '{{clientId}}'
    - name: X-Client-Secret
      template: '{{clientSecret}}'"""


class YamlSubsetTests(unittest.TestCase):
    def parse(self, text):
        return YAML["parse"](text)

    def test_parses_manifest_shape(self) -> None:
        document = self.parse(MANIFEST)
        self.assertEqual(document["id"], "billing")
        self.assertEqual(document["auth"], {"type": "bearer"})
        self.assertEqual(document["requires"]["capabilities"], ["http", "openapi3"])

    def test_parses_comments_and_quotes(self) -> None:
        document = self.parse("# lead\nkey: 'value' # trailing\nother: \"double\"\nempty: []\n")
        self.assertEqual(document, {"key": "value", "other": "double", "empty": "[]"})

    def test_parses_nested_sequences_of_mappings(self) -> None:
        document = self.parse("items:\n  - name: a\n  - name: b\n")
        self.assertEqual(document["items"], [{"name": "a"}, {"name": "b"}])

    def test_rejects_flow_collections_anchors_tabs_and_documents(self) -> None:
        for bad in ("a: [1, 2]\n", "a: &anchor 1\n", "\ta: 1\n", "---\na: 1\n", "a: b: c\n"):
            with self.subTest(bad=bad):
                with self.assertRaises(YAML["YamlError"]):
                    self.parse(bad)


class CatalogValidationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="connectors-test-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def validate(self, catalog: Path):
        return VALIDATOR["validate_catalog"](catalog)

    def test_accepts_the_checked_in_catalog(self) -> None:
        connectors = self.validate(REPO / "connectors")
        self.assertEqual(
            sorted(connectors),
            [
                            "agentinbox-email-mcp",
                            "agentinbox-feishu-mcp",
                            "agentinbox-gitea-mcp",
                            "agentinbox-github-mcp",
                            "agentinbox-telegram-mcp",
                            "agentinbox-wecom-mcp",
                            "battle-training-mcp",
                            "billing",
                            "bitget-public",
                            "blockscout",
                            "bybit-public",
                            "chainbase",
                            "chrome-devtools-mcp",
                            "coinapi",
                            "coingecko",
                            "context7-mcp",
                            "crypto-com-mcp",
                            "deepwiki-mcp",
                            "defillama",
                            "defillama-prices",
                            "defillama-yields",
                            "dexscreener",
                            "ethereum-jsonrpc",
                            "etherscan-mcp",
                            "fxtwitter",
                            "goldrush-mcp",
                            "grafana-mcp",
                            "helius",
                            "hive-mcp",
                            "kraken-public",
                            "kucoin-public",
                            "lifi-mcp",
                            "matrix",
                            "mempool-space",
                            "microsandbox-mcp",
                            "moralis",
                            "near-jsonrpc",
                            "nodit",
                            "notion",
                            "okx-mcp",
                            "playwright-mcp",
                            "readwise-mcp",
                            "slack",
                            "todoist-mcp",
                            "upbit-public",
                            "weibo",
            ],
        )
        self.assertEqual(sorted(connectors["billing"]), ["1.0.0", "2.0.0"])
        self.assertEqual(sorted(connectors["agentinbox-github-mcp"]), ["0.2.0", "0.3.0"])
        self.assertEqual(sorted(connectors["agentinbox-email-mcp"]), ["0.2.0"])
        self.assertEqual(sorted(connectors["agentinbox-telegram-mcp"]), ["0.2.0", "0.3.0"])
        self.assertEqual(sorted(connectors["agentinbox-feishu-mcp"]), ["0.2.0", "0.3.0"])
        self.assertEqual(sorted(connectors["agentinbox-wecom-mcp"]), ["0.1.0"])
        self.assertEqual(sorted(connectors["agentinbox-gitea-mcp"]), ["0.1.0"])
        self.assertEqual(sorted(connectors["weibo"]), ["0.1.0", "0.1.1"])
        self.assertEqual(connectors["weibo"]["0.1.0"]["auth"], {"type": "oauth"})
        self.assertEqual(
            connectors["weibo"]["0.1.1"]["auth"],
            {
                "type": "oauth",
                "deviceCode": {
                    "issuer": "https://cli.weibo.com",
                    "deviceAuthorizationEndpoint": "https://open.weibo.com/cli/api/oauth/device/code",
                },
            },
        )

        github = connectors["agentinbox-github-mcp"]["0.2.0"]
        self.assertEqual(github["protocol"], "mcp")
        self.assertEqual(github["command"], "npx")
        self.assertEqual(
            github["args"],
            ["-y", "@holon-run/agentinbox-plugin-github@0.2.0"],
        )
        self.assertEqual(
            [(slot["name"], slot["env"], slot.get("required", "true")) for slot in github["credentials"]],
            [("githubToken", "GITHUB_TOKEN", "false")],
        )

        email = connectors["agentinbox-email-mcp"]["0.2.0"]
        self.assertEqual(email["protocol"], "mcp")
        self.assertEqual(email["command"], "npx")
        self.assertEqual(
            email["args"],
            ["-y", "@holon-run/agentinbox-plugin-email@0.2.0"],
        )
        self.assertEqual(
            [field["name"] for field in email["config"]],
            ["emailProvider", "imapHost", "imapPort", "mailbox"],
        )
        provider_field = email["config"][0]
        self.assertEqual(provider_field["type"], "enum")
        self.assertEqual(provider_field["values"], ["imap"])
        self.assertEqual(provider_field["default"], "imap")
        self.assertEqual(
            [(slot["name"], slot["env"], slot.get("required", "true")) for slot in email["credentials"]],
            [
                ("emailUsername", "EMAIL_USERNAME", "true"),
                ("emailPassword", "EMAIL_PASSWORD", "true"),
            ],
        )

        telegram = connectors["agentinbox-telegram-mcp"]["0.2.0"]
        self.assertEqual(telegram["protocol"], "mcp")
        self.assertEqual(telegram["command"], "npx")
        self.assertEqual(
            telegram["args"],
            ["-y", "@holon-run/agentinbox-plugin-telegram@0.2.0"],
        )
        self.assertEqual(
            [(slot["name"], slot["env"], slot.get("required", "true")) for slot in telegram["credentials"]],
            [("botToken", "TELEGRAM_BOT_TOKEN", "true")],
        )

        feishu = connectors["agentinbox-feishu-mcp"]["0.2.0"]
        self.assertEqual(feishu["protocol"], "mcp")
        self.assertEqual(feishu["command"], "npx")
        self.assertEqual(
            feishu["args"],
            ["-y", "@holon-run/agentinbox-plugin-feishu@0.2.0"],
        )
        self.assertEqual([field["name"] for field in feishu["config"]], ["feishuApiBase"])
        feishu_region = feishu["config"][0]
        self.assertEqual(feishu_region["type"], "enum")
        self.assertEqual(feishu_region["env"], "FEISHU_API_BASE")
        self.assertEqual(
            feishu_region["values"],
            [
                "https://open.feishu.cn/open-apis",
                "https://open.larksuite.com/open-apis",
            ],
        )
        self.assertEqual(feishu_region["default"], "https://open.feishu.cn/open-apis")
        self.assertEqual(
            [(slot["name"], slot["env"], slot.get("required", "true")) for slot in feishu["credentials"]],
            [
                ("app_id", "FEISHU_APP_ID", "true"),
                ("app_secret", "FEISHU_APP_SECRET", "true"),
            ],
        )

        # wecom 0.1.0 is the first official preset whose optional config field
        # carries no default: leaving WECOM_GATEWAY_TOOLS unset is how the
        # office gateway tools stay disabled.
        wecom = connectors["agentinbox-wecom-mcp"]["0.1.0"]
        self.assertEqual(wecom["protocol"], "mcp")
        self.assertEqual(wecom["command"], "npx")
        self.assertEqual(
            wecom["args"],
            ["-y", "@holon-run/agentinbox-plugin-wecom@0.1.0"],
        )
        self.assertEqual([field["name"] for field in wecom["config"]], ["wecomGatewayTools"])
        gateway_tools = wecom["config"][0]
        self.assertEqual(gateway_tools["type"], "string")
        self.assertEqual(gateway_tools["env"], "WECOM_GATEWAY_TOOLS")
        self.assertIn(gateway_tools["required"], (False, "false"))
        self.assertNotIn("default", gateway_tools)
        self.assertEqual(
            [(slot["name"], slot["env"], slot.get("required", "true")) for slot in wecom["credentials"]],
            [
                ("wecomBotId", "WECOM_BOT_ID", "true"),
                ("wecomBotSecret", "WECOM_BOT_SECRET", "true"),
            ],
        )

        # gitea 0.1.0 is the first official preset with a boolean config field:
        # the comment write opt-in carries an explicit "false" string default,
        # so add_comment stays disabled until the field is set to true.
        gitea = connectors["agentinbox-gitea-mcp"]["0.1.0"]
        self.assertEqual(gitea["protocol"], "mcp")
        self.assertEqual(gitea["command"], "npx")
        self.assertEqual(
            gitea["args"],
            ["-y", "@holon-run/agentinbox-plugin-gitea@0.1.0"],
        )
        self.assertEqual(
            [(field["name"], field["type"], field["env"]) for field in gitea["config"]],
            [
                ("giteaUrl", "string", "GITEA_URL"),
                ("giteaAllowComments", "boolean", "GITEA_ALLOW_COMMENTS"),
            ],
        )
        self.assertIn(gitea["config"][0]["required"], (True, "true"))
        allow_comments = gitea["config"][1]
        self.assertIn(allow_comments["required"], (False, "false"))
        self.assertEqual(allow_comments["default"], "false")
        self.assertEqual(
            [(slot["name"], slot["env"], slot.get("required", "true")) for slot in gitea["credentials"]],
            [("giteaToken", "GITEA_TOKEN", "false")],
        )
        self.assertEqual(gitea["permissions"], ["tools"])
        self.assertEqual(gitea["requires"]["capabilities"], ["mcp", "mcp-stdio"])

        # 0.3.0 only re-pins the package for github, telegram, and feishu: the
        # config, credential, and permission boundaries stay as released in 0.2.0.
        for plugin in ("github", "telegram", "feishu"):
            connector = connectors[f"agentinbox-{plugin}-mcp"]
            previous = connector["0.2.0"]
            current = connector["0.3.0"]
            self.assertEqual(current["version"], "0.3.0")
            self.assertEqual(
                current["args"],
                ["-y", f"@holon-run/agentinbox-plugin-{plugin}@0.3.0"],
            )
            for field in (
                "id",
                "protocol",
                "transport",
                "command",
                "requires",
                "permissions",
                "config",
                "credentials",
            ):
                self.assertEqual(current[field], previous[field], f"{plugin}: {field}")

    def test_accepts_a_minimal_catalog(self) -> None:
        catalog = self.root / "connectors"
        write(catalog / "connector.schema.json", "{}\n")
        write(catalog / "categories.json", TEST_CATEGORIES_JSON)
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST)
        write(catalog / "billing/1.0.0/README.md", DESCRIPTION)
        write(catalog / "billing/1.0.0/openapi.yaml", OPENAPI)
        self.assertEqual(sorted(self.validate(catalog)), ["billing"])

    def test_auth_declarations(self):
        catalog = self.prepare()
        path = catalog / "billing/1.0.0/connector.yaml"
        combo = HEADER_AUTH.replace("X-Client-Id", "Authorization").replace(
            "{{clientId}}", "Bearer {{clientId}}")
        literal = "\n    - name: X-Revision\n      template: '2026-03-11'"
        for auth in ["type: none", "type: basic", HEADER_AUTH, combo,
                     HEADER_AUTH + literal, combo + literal.replace("X-Revision", "Notion-Version")]:
            with self.subTest(auth=auth):
                write(path, MANIFEST.replace("type: bearer", auth))
                self.validate(catalog)
        for auth in [
                *[combo + literal.replace("X-Revision", name) for name in
                  ("x-client-secret", "Host", "X-Forwarded-Host", "X_Auth_Token", "X-ApiKey",
                   "X-Signature", "X-Client-Secret", "Authorization")],
                *[combo + literal.replace("2026-03-11", value) for value in
                  (" ", " leading", "tail ", "{{bad}}", "{bad}", "${VAR}", "env:KEY", "Bearer fixture",
                   "sk-fixture", "ghp_fixture", "Basic abc", "bad\x7fvalue")],
                combo + "".join(literal.replace("Revision", f"Revision{i}") for i in range(15)),
                "type: arbitrary", "type: basic\n  password: bad",
                HEADER_AUTH.replace("true", "false"),
                HEADER_AUTH.replace("clientId", "refresh_token"),
                HEADER_AUTH.replace("{{clientId}}", "{{env.KEY}}"),
                HEADER_AUTH.replace("{{clientId}}", "{{clientSecret}}"),
                HEADER_AUTH.replace("{{clientId}}", "literal"),
                HEADER_AUTH.replace("X-Client-Id", "Authorization"),
                HEADER_AUTH.replace("X-Client-Id", "HoSt"),
                HEADER_AUTH.replace("X-Client-Id", "x-client-secret"),
                HEADER_AUTH.replace("X-Client-Id", "Invalid Name"),
                HEADER_AUTH.replace("type: headers", "type: none\n  type: headers"),
        ]:
            with self.subTest(auth=auth):
                write(path, MANIFEST.replace("type: bearer", auth))
                self.assert_rejected(catalog, "auth|duplicate")

    def assert_rejected(self, catalog: Path, pattern: str):
        with self.assertRaisesRegex(ValueError, pattern):
            self.validate(catalog)

    def prepare(self):
        catalog = self.root / "connectors"
        if catalog.exists():
            shutil.rmtree(catalog)
        write(catalog / "connector.schema.json", "{}\n")
        write(catalog / "categories.json", TEST_CATEGORIES_JSON)
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST)
        write(catalog / "billing/1.0.0/README.md", DESCRIPTION)
        write(catalog / "billing/1.0.0/openapi.yaml", OPENAPI)
        return catalog

    def test_rejects_identity_mismatch(self) -> None:
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST.replace("id: billing", "id: other"))
        self.assert_rejected(catalog, "does not match directory id")
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST.replace("version: 1.0.0", "version: 1.0.1"))
        self.assert_rejected(catalog, "does not match directory version")

    def test_rejects_unstable_version_directory(self) -> None:
        catalog = self.prepare()
        moved = catalog / "billing/1.0"
        shutil.move(str(catalog / "billing/1.0.0"), str(moved))
        self.assert_rejected(catalog, "stable three-part version")

    def test_rejects_missing_reference(self) -> None:
        catalog = self.prepare()
        (catalog / "billing/1.0.0/openapi.yaml").unlink()
        self.assert_rejected(catalog, "referenced file is missing")

    def test_rejects_undeclared_file_and_subdirectory(self) -> None:
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/extra.yaml", "a: b\n")
        self.assert_rejected(catalog, "not declared by connector.yaml")
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/nested/file.yaml", "a: b\n")
        self.assert_rejected(catalog, "subdirectories")

    def test_rejects_symlinks(self) -> None:
        catalog = self.prepare()
        (catalog / "billing/1.0.0/openapi.yaml").unlink()
        (catalog / "billing/1.0.0/openapi.yaml").symlink_to(catalog / "connector.schema.json")
        self.assert_rejected(catalog, "symlinks are not allowed")

    def test_rejects_path_traversal_and_unsupported_fields(self) -> None:
        catalog = self.prepare()
        for field, value in (
            ("apiSchema: openapi.yaml", "apiSchema: ../README.md"),
            ("description: README.md", "description: ../../connector.yaml"),
            ("baseUrl: https://api.billing.example.com", "baseUrl: http://api.billing.example.com"),
            ("protocol: openapi3", "protocol: grpc"),
            ("type: bearer", "type: api_key"),
        ):
            with self.subTest(value=value):
                write(catalog / "billing/1.0.0/connector.yaml", MANIFEST.replace(field, value))
                with self.assertRaises(ValueError):
                    self.validate(catalog)

    def test_rejects_credential_fields(self) -> None:
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST + "apiKey: something\n")
        self.assert_rejected(catalog, "unknown manifest fields")
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/openapi.yaml", OPENAPI + "x-credential: abc\n")
        self.assert_rejected(catalog, "credential-like field")

    def test_rejects_invalid_openapi_documents(self) -> None:
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/openapi.yaml", "swagger: '2.0'\n")
        self.assert_rejected(catalog, "OpenAPI 3")
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/openapi.yaml", "openapi: 3.0.3\npaths: []\n")
        self.assert_rejected(catalog, "at least one path")
        catalog = self.prepare()
        document = OPENAPI.replace("      operationId: listInvoices\n", "")
        write(catalog / "billing/1.0.0/openapi.yaml", document)
        self.assert_rejected(catalog, "operationId")

    def test_rejects_unknown_cross_protocol_and_duplicate_capabilities(self) -> None:
        catalog = self.prepare()
        manifest = MANIFEST.replace("    - http\n", "    - http\n    - teleport\n")
        write(catalog / "billing/1.0.0/connector.yaml", manifest)
        self.assert_rejected(catalog, "not allowed for openapi3")
        catalog = self.prepare()
        manifest = MANIFEST.replace("    - http\n", "    - http\n    - mcp-stdio\n")
        write(catalog / "billing/1.0.0/connector.yaml", manifest)
        self.assert_rejected(catalog, "not allowed for openapi3")
        catalog = self.prepare()
        manifest = MANIFEST.replace("    - http\n", "    - http\n    - http\n")
        write(catalog / "billing/1.0.0/connector.yaml", manifest)
        self.assert_rejected(catalog, "duplicate capability")

    def test_rejects_invalid_yaml_syntax(self) -> None:
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST + "broken: [1, 2]\n")
        self.assert_rejected(catalog, "flow collections")

    def test_rejects_empty_catalog_and_root_files(self) -> None:
        catalog = self.root / "connectors"
        write(catalog / "connector.schema.json", "{}\n")
        write(catalog / "categories.json", TEST_CATEGORIES_JSON)
        self.assert_rejected(catalog, "catalog is empty")
        catalog = self.prepare()
        write(catalog / "loose.yaml", "a: b\n")
        self.assert_rejected(catalog, "catalog root")

    def test_validates_catalog_level_icons(self) -> None:
        def png_header(width: int = 128, height: int = 128) -> bytes:
            return (
                b"\x89PNG\r\n\x1a\n"
                + (13).to_bytes(4, "big")
                + b"IHDR"
                + width.to_bytes(4, "big")
                + height.to_bytes(4, "big")
            )

        catalog = self.prepare()
        write(catalog / "icons/billing.png", "")
        (catalog / "icons/billing.png").write_bytes(png_header())
        self.validate(catalog)

        catalog = self.prepare()
        icons = catalog / "icons"
        icons.mkdir()
        (icons / "billing.png").write_bytes(png_header(64, 64))
        self.assert_rejected(catalog, "must be 128x128")

        (icons / "billing.png").write_bytes(png_header() + b"x" * (64 * 1024))
        self.assert_rejected(catalog, "exceeds")

        (icons / "billing.png").write_bytes(png_header())
        (icons / "other.png").write_bytes(png_header())
        self.assert_rejected(catalog, "no matching connector id")

        (icons / "other.png").write_bytes(png_header())
        (icons / "other.png").rename(icons / "other.svg")
        self.assert_rejected(catalog, "filename must be <connector-id>.png")


class McpCatalogValidationTests(unittest.TestCase):
    """MCP stdio definitions: isolated fixtures, protocol-strict validation."""

    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="connectors-mcp-test-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def validate(self, catalog: Path):
        return VALIDATOR["validate_catalog"](catalog)

    def assert_rejected(self, catalog: Path, pattern: str):
        with self.assertRaisesRegex(ValueError, pattern):
            self.validate(catalog)

    def prepare(self, manifest: str = MCP_MANIFEST):
        catalog = self.root / "connectors"
        if catalog.exists():
            shutil.rmtree(catalog)
        write(catalog / "connector.schema.json", "{}\n")
        write(catalog / "categories.json", TEST_CATEGORIES_JSON)
        write(catalog / "demo-mcp/1.0.0/connector.yaml", manifest)
        write(catalog / "demo-mcp/1.0.0/README.md", DESCRIPTION)
        return catalog

    def prepare_mixed(self):
        catalog = self.prepare()
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST)
        write(catalog / "billing/1.0.0/README.md", DESCRIPTION)
        write(catalog / "billing/1.0.0/openapi.yaml", OPENAPI)
        return catalog

    def replace(self, catalog: Path, *edits):
        manifest = MCP_MANIFEST
        for old, new in edits:
            assert old in manifest, old
            manifest = manifest.replace(old, new)
        write(catalog / "demo-mcp/1.0.0/connector.yaml", manifest)
        return manifest

    def test_accepts_an_isolated_mcp_stdio_definition(self) -> None:
        connectors = self.validate(self.prepare())
        self.assertEqual(sorted(connectors), ["demo-mcp"])
        self.assertEqual(sorted(connectors["demo-mcp"]), ["1.0.0"])

    def test_accepts_a_mixed_catalog(self) -> None:
        connectors = self.validate(self.prepare_mixed())
        self.assertEqual(sorted(connectors), ["billing", "demo-mcp"])

    def test_rejects_same_id_switching_protocol_across_versions(self) -> None:
        catalog = self.prepare_mixed()
        write(catalog / "billing/2.0.0/connector.yaml", MCP_MANIFEST.replace(
            "id: demo-mcp", "id: billing").replace("version: 1.0.0", "version: 2.0.0"))
        write(catalog / "billing/2.0.0/README.md", DESCRIPTION)
        self.assert_rejected(catalog, "switches protocol across versions")
        self.assert_rejected(catalog, "publish the new protocol under a new id")

    def test_rejects_legacy_plugin_and_forbidden_fields(self) -> None:
        catalog = self.prepare()
        legacy = MCP_MANIFEST.replace(
            "command: npx\nargs:\n  - -y\n  - '@holon-run/demo-mcp@1.2.3'\n",
            "plugin:\n  id: demo-plugin\n  version: 1.2.3\n",
        )
        write(catalog / "demo-mcp/1.0.0/connector.yaml", legacy)
        self.assert_rejected(catalog, "legacy MCP package definition")

        catalog = self.prepare()
        for key in ("cmd", "script", "shell", "argv", "env",
                    "url", "download", "npm", "npx"):
            with self.subTest(key=key):
                write(catalog / "demo-mcp/1.0.0/connector.yaml",
                      MCP_MANIFEST + f"{key}: npx -y demo-plugin\n")
                self.assert_rejected(catalog, "must not declare command, script, argument")
        with self.subTest(subject="openapi-command-forbidden"):
            write(catalog / "demo-mcp/1.0.0/connector.yaml",
                  MANIFEST.replace("id: billing", "id: demo-mcp") + "command: echo\n")
            self.assert_rejected(catalog, "must not declare command, script, argument")

    def test_rejects_shell_commands_templates_and_floating_package_versions(self) -> None:
        catalog = self.prepare()
        for bad_cmd in ("sh", "/bin/bash", "zsh", "cmd.exe", "pwsh"):
            with self.subTest(bad_cmd=bad_cmd):
                self.replace(catalog, ("command: npx", f"command: {bad_cmd}"))
                self.assert_rejected(catalog, "shell interpreter")
        self.replace(catalog, ("command: npx", "command: '{{bin}}'"))
        self.assert_rejected(catalog, "template placeholders")
        self.replace(catalog, ("  - '@holon-run/demo-mcp@1.2.3'", "  - '{{apiToken}}'"))
        self.assert_rejected(catalog, "template placeholders")
        for bad_spec in (
            "@holon-run/demo-mcp",
            "@holon-run/demo-mcp@latest",
            "@holon-run/demo-mcp@^1.2.3",
            "@holon-run/demo-mcp@~1.2.3",
            "@holon-run/demo-mcp@1.x",
            "@holon-run/demo-mcp@1.2",
            "demo-mcp@*",
        ):
            with self.subTest(bad_spec=bad_spec):
                self.replace(catalog, ("  - '@holon-run/demo-mcp@1.2.3'", f"  - '{bad_spec}'"))
                self.assert_rejected(catalog, "exact three-part version")
        self.replace(
            catalog,
            ("command: npx\nargs:\n  - -y\n  - '@holon-run/demo-mcp@1.2.3'",
             "command: npx\nargs:\n  - -c\n  - 'echo hi'"),
        )
        self.assert_rejected(catalog, "shell execution flag")

    def test_accepts_literal_args_with_spaces_special_chars_and_empty_args(self) -> None:
        catalog = self.prepare()
        self.replace(
            catalog,
            ("command: npx\nargs:\n  - -y\n  - '@holon-run/demo-mcp@1.2.3'",
             "command: demo-mcp-bin\nargs:\n  - '--label=hello world; a&b: c'\n  - 'two words'"),
        )
        connectors = self.validate(catalog)
        self.assertEqual(
            connectors["demo-mcp"]["1.0.0"]["args"],
            ["--label=hello world; a&b: c", "two words"],
        )
        self.replace(
            catalog,
            ("command: npx\nargs:\n  - -y\n  - '@holon-run/demo-mcp@1.2.3'",
             "command: demo-mcp-bin\nargs: []"),
        )
        self.validate(catalog)

    def test_rejects_unknown_transport_or_missing_command_or_args(self) -> None:
        catalog = self.prepare()
        self.replace(catalog, ("transport: stdio", "transport: sse"))
        self.assert_rejected(catalog, "unsupported transport")
        self.replace(catalog, ("transport: stdio\n", ""))
        self.assert_rejected(catalog, "missing required field: transport")
        self.replace(catalog, ("command: npx\n", ""))
        self.assert_rejected(catalog, "missing required field: command")
        self.replace(catalog, ("args:\n  - -y\n  - '@holon-run/demo-mcp@1.2.3'\n", ""))
        self.assert_rejected(catalog, "missing required field: args")

    def test_rejects_protocol_field_mixing(self) -> None:
        catalog = self.prepare()
        write(catalog / "demo-mcp/1.0.0/connector.yaml",
              MCP_MANIFEST + "baseUrl: https://api.example.com\n")
        self.assert_rejected(catalog, "unknown manifest fields: baseUrl")
        catalog = self.prepare()
        write(catalog / "demo-mcp/1.0.0/connector.yaml",
              MANIFEST + "transport: stdio\n")
        self.assert_rejected(catalog, "unknown manifest fields: transport")

    def test_rejects_invalid_config_declarations(self) -> None:
        catalog = self.prepare()
        values_block = "    values:\n      - debug\n      - info\n"
        for edits, pattern in (
            ((("type: enum", "type: colour"),), "unknown config field type"),
            (((values_block, ""),), "must declare unique non-empty values"),
            ((("      - info", "      - debug"),), "must declare unique non-empty values"),
            ((("type: enum", "type: string"),), "must declare values only for enum type"),
            ((("default: info", "default: verbose"),), "default must be one of its values"),
            ((("type: enum", "type: boolean"), (values_block, ""),
              ("default: info", "default: maybe")), "default must be true or false"),
            ((("type: enum", "type: integer"), (values_block, "")), "default must be an integer"),
            ((("name: logLevel", "name: token"),), "reserved, or duplicate config field"),
            ((("    env: DEMO_LOG_LEVEL\n", ""),), "missing required key: env"),
            ((("env: DEMO_LOG_LEVEL", "env: PATH"),), "reserved and cannot be overwritten"),
            ((("env: DEMO_LOG_LEVEL", "env: NODE_OPTIONS"),), "reserved and cannot be overwritten"),
            ((("env: DEMO_LOG_LEVEL", "env: NODE_TLS_REJECT_UNAUTHORIZED"),), "reserved and cannot be overwritten"),
            ((("env: DEMO_LOG_LEVEL", "env: node_use_env_proxy"),), "reserved and cannot be overwritten"),
            ((("env: DEMO_LOG_LEVEL", "env: DEMO_API_TOKEN"),), "duplicate env target"),
            ((("env: DEMO_LOG_LEVEL", "env: demo_api_token"),), "duplicate env target"),
            ((("required: false", "required: maybe"),), "must be true or false"),
        ):
            with self.subTest(edits=edits):
                self.replace(catalog, *edits)
                self.assert_rejected(catalog, pattern)
        with self.subTest(case="duplicate names"):
            duplicate = ("  - name: logLevel\n    type: enum\n    env: DEMO_LOG_LEVEL\n"
                         + values_block + "    default: info\n"
                         "  - name: logLevel\n    type: string\n    env: DEMO_LOG_LEVEL_2\n")
            self.replace(catalog, ("config:\n  - name: logLevel\n    type: enum\n    env: DEMO_LOG_LEVEL\n    required: false\n"
                                   + values_block + "    default: info\n",
                                   "config:\n" + duplicate))
            self.assert_rejected(catalog, "duplicate config field")

    def test_rejects_invalid_credential_slots(self) -> None:
        catalog = self.prepare()
        slot = "- name: apiToken\n    sensitive: true\n    env: DEMO_API_TOKEN\n    required: true"
        for edits, pattern in (
            ((("sensitive: true", "sensitive: false"),), "credential slot"),
            ((("name: apiToken", "name: password"),), "credential slot"),
            ((("    env: DEMO_API_TOKEN\n", ""),), "missing required key: env"),
            ((("env: DEMO_API_TOKEN", "env: LD_PRELOAD"),), "reserved and cannot be overwritten"),
            (((slot, slot + "\n  - name: apiToken\n    sensitive: true\n    env: OTHER_TOKEN"),),
             "credential slot"),
            (((slot, slot + "\n    token: smuggled"),),
             "credential slot supports only name, sensitive, env, and required"),
        ):
            with self.subTest(edits=edits):
                self.replace(catalog, *edits)
                self.assert_rejected(catalog, pattern)

    def test_rejects_unknown_and_duplicate_permissions(self) -> None:
        catalog = self.prepare()
        self.replace(catalog, ("permissions:\n  - tools", "permissions:\n  - network"))
        self.assert_rejected(catalog, "unknown permission")
        self.replace(catalog, ("permissions:\n  - tools", "permissions:\n  - tools\n  - tools"))
        self.assert_rejected(catalog, "duplicate permission")

    def test_mcp_requires_exactly_the_mcp_client_capabilities(self) -> None:
        catalog = self.prepare()
        self.replace(catalog, ("    - mcp\n    - mcp-stdio", "    - http\n    - openapi3"))
        self.assert_rejected(catalog, "not allowed for mcp")
        self.replace(catalog, ("    - mcp\n    - mcp-stdio", "    - mcp\n    - teleport"))
        self.assert_rejected(catalog, "not allowed for mcp")
        self.replace(catalog, ("    - mcp\n    - mcp-stdio", "    - mcp\n"))
        self.assert_rejected(catalog, "must require exactly the capabilities")
        self.replace(catalog, ("    - mcp\n    - mcp-stdio", "    - mcp\n    - mcp-stdio\n    - http"))
        self.assert_rejected(catalog, "not allowed for mcp")

    def test_rejects_undeclared_files_in_mcp_versions(self) -> None:
        catalog = self.prepare()
        write(catalog / "demo-mcp/1.0.0/openapi.yaml", OPENAPI)
        self.assert_rejected(catalog, "not declared by connector.yaml")

    def test_catalog_validation_spawns_no_subprocess(self) -> None:
        catalog = self.prepare_mixed()

        def forbidden(*arguments, **keywords):
            raise AssertionError("catalog validation must never spawn a subprocess")

        with mock.patch.multiple("subprocess", run=forbidden, Popen=forbidden,
                                 check_output=forbidden, check_call=forbidden):
            connectors = self.validate(catalog)
        self.assertEqual(sorted(connectors), ["billing", "demo-mcp"])


class HistoryValidationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="connectors-history-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.catalog = copy_catalog(self.root)
        self.run_git("init", "--initial-branch=main")
        self.run_git("config", "user.email", "test@example.com")
        self.run_git("config", "user.name", "Connector Test")
        self.run_git("add", "connectors")
        self.run_git("commit", "-m", "initial catalog")
        self.base = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=self.root, check=True, capture_output=True, text=True
        ).stdout.strip()

    def run_git(self, *arguments):
        return subprocess.run(["git", *arguments], cwd=self.root, check=True, capture_output=True)

    def validator(self, *arguments):
        return subprocess.run(
            [sys.executable, str(HERE / "validate-connectors.py"),
             "--root", str(self.root), *arguments],
            cwd=self.root, capture_output=True, text=True,
        )

    def test_history_check_passes_without_changes(self) -> None:
        result = self.validator("--base", self.base)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_history_check_passes_when_adding_a_new_version(self) -> None:
        shutil.copytree(self.catalog / "billing/2.0.0", self.catalog / "billing/3.0.0")
        manifest = (self.catalog / "billing/3.0.0/connector.yaml").read_text()
        (self.catalog / "billing/3.0.0/connector.yaml").write_text(
            manifest.replace("version: 2.0.0", "version: 3.0.0")
        )
        self.run_git("add", "connectors")
        self.run_git("commit", "-m", "add 3.0.0")
        result = self.validator("--base", self.base)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_history_check_rejects_modification_and_deletion(self) -> None:
        path = self.catalog / "billing/1.0.0/openapi.yaml"
        path.write_text(path.read_text() + "# touched\n")
        self.run_git("add", "connectors")
        self.run_git("commit", "-m", "rewrite history")
        result = self.validator("--base", self.base)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("historical connector content changed", result.stderr)

        self.run_git("rm", "-r", "connectors/billing/2.0.0")
        self.run_git("commit", "-m", "delete history")
        result = self.validator("--base", self.base)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("historical connector file was deleted", result.stderr)

    def test_history_check_allows_only_retired_agentinbox_0_1_0_migration(self) -> None:
        # Simulate a base repo that starts with the superseded 0.1.0 directories.
        for connector_id in (
            "agentinbox-email-mcp",
            "agentinbox-feishu-mcp",
            "agentinbox-github-mcp",
            "agentinbox-telegram-mcp",
        ):
            v02 = self.catalog / connector_id / "0.2.0"
            v01 = self.catalog / connector_id / "0.1.0"
            shutil.copytree(v02, v01)
            manifest = (v01 / "connector.yaml").read_text(encoding="utf-8")
            (v01 / "connector.yaml").write_text(
                manifest.replace("version: 0.2.0", "version: 0.1.0").replace("@0.2.0", "@0.1.0"),
                encoding="utf-8",
            )
            shutil.rmtree(v02)
        self.run_git("add", "-A", "connectors")
        self.run_git("commit", "-m", "seed 0.1.0 baseline")
        v01_base = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=self.root, check=True, capture_output=True, text=True
        ).stdout.strip()

        # In-place modification of a retired 0.1.0 file is still forbidden.
        readme = self.catalog / "agentinbox-github-mcp/0.1.0/README.md"
        readme.write_text(readme.read_text(encoding="utf-8") + "edited\n", encoding="utf-8")
        self.run_git("add", "connectors")
        self.run_git("commit", "-m", "edit retired 0.1.0 in place")
        edited = self.validator("--base", v01_base)
        self.assertNotEqual(edited.returncode, 0)
        self.assertIn("historical connector content changed", edited.stderr)

        # Reset and replace the four retired 0.1.0 directories with 0.2.0.
        self.run_git("reset", "--hard", v01_base)
        for connector_id in (
            "agentinbox-email-mcp",
            "agentinbox-feishu-mcp",
            "agentinbox-github-mcp",
            "agentinbox-telegram-mcp",
        ):
            v01 = self.catalog / connector_id / "0.1.0"
            v02 = self.catalog / connector_id / "0.2.0"
            shutil.copytree(v01, v02)
            manifest = (v02 / "connector.yaml").read_text(encoding="utf-8")
            (v02 / "connector.yaml").write_text(
                manifest.replace("version: 0.1.0", "version: 0.2.0").replace("@0.1.0", "@0.2.0"),
                encoding="utf-8",
            )
            shutil.rmtree(v01)
        self.run_git("add", "-A", "connectors")
        self.run_git("commit", "-m", "migrate retired 0.1.0 to 0.2.0")
        migrated = self.validator("--base", v01_base)
        self.assertEqual(migrated.returncode, 0, migrated.stderr)
        v02_base = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=self.root, check=True, capture_output=True, text=True
        ).stdout.strip()

        # Deleting a non-allowlisted 0.2.0 version (even when adding a newer
        # version) stays rejected.
        v02 = self.catalog / "agentinbox-github-mcp/0.2.0"
        v04 = self.catalog / "agentinbox-github-mcp/0.4.0"
        shutil.copytree(v02, v04)
        manifest = (v04 / "connector.yaml").read_text(encoding="utf-8")
        (v04 / "connector.yaml").write_text(
            manifest.replace("version: 0.2.0", "version: 0.4.0").replace("@0.2.0", "@0.4.0"),
            encoding="utf-8",
        )
        shutil.rmtree(v02)
        self.run_git("add", "-A", "connectors")
        self.run_git("commit", "-m", "delete non-allowlisted 0.2.0")
        rejected = self.validator("--base", v02_base)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("historical connector file was deleted", rejected.stderr)


REMOTE_MCP_MANIFEST = """formatVersion: 1
id: demo-remote-mcp
version: 1.0.0
name: Demo Remote MCP
summary: Isolated Streamable HTTP MCP fixture.
description: README.md
protocol: mcp
transport: streamable_http
baseUrl: https://mcp.example.invalid/v1/mcp
auth:
  type: bearer
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-streamable-http
"""

GRAPHQL_MANIFEST = """formatVersion: 1
id: demo-graphql
version: 1.0.0
name: Demo GraphQL
summary: Isolated GraphQL fixture.
description: README.md
protocol: graphql
baseUrl: https://api.example.invalid/graphql
auth:
  type: bearer
requires:
  capabilities:
    - http
    - graphql
"""

JSONRPC_MANIFEST = """formatVersion: 1
id: demo-jsonrpc
version: 1.0.0
name: Demo JSON-RPC
summary: Isolated JSON-RPC OpenRPC fixture.
description: README.md
protocol: jsonrpc
baseUrl: https://rpc.example.invalid/v1/rpc
apiSchema: openrpc.json
auth:
  type: none
requires:
  capabilities:
    - http
    - jsonrpc
"""

OPENRPC_DOC = """{
  "openrpc": "1.2.6",
  "info": {
    "title": "Demo JSON-RPC",
    "version": "1.0.0"
  },
  "servers": [
    {
      "name": "default",
      "url": "/v1/rpc"
    }
  ],
  "methods": [
    {
      "name": "ping",
      "params": [
        {
          "name": "message",
          "schema": { "$ref": "#/components/schemas/Message" }
        }
      ]
    }
  ],
  "components": {
    "schemas": {
      "Message": { "type": "string" }
    }
  }
}
"""


class MultiProtocolCatalogValidationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="multi-proto-connectors-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def make_five_protocol_catalog(self) -> Path:
        catalog = self.root / "catalog"
        write(catalog / "connector.schema.json", "{}\n")
        write(catalog / "categories.json", TEST_CATEGORIES_JSON)
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST)
        write(catalog / "billing/1.0.0/README.md", DESCRIPTION)
        write(catalog / "billing/1.0.0/openapi.yaml", OPENAPI)
        write(catalog / "demo-mcp/1.0.0/connector.yaml", MCP_MANIFEST)
        write(catalog / "demo-mcp/1.0.0/README.md", DESCRIPTION)
        write(catalog / "demo-remote-mcp/1.0.0/connector.yaml", REMOTE_MCP_MANIFEST)
        write(catalog / "demo-remote-mcp/1.0.0/README.md", DESCRIPTION)
        write(catalog / "demo-graphql/1.0.0/connector.yaml", GRAPHQL_MANIFEST)
        write(catalog / "demo-graphql/1.0.0/README.md", DESCRIPTION)
        write(catalog / "demo-jsonrpc/1.0.0/connector.yaml", JSONRPC_MANIFEST)
        write(catalog / "demo-jsonrpc/1.0.0/README.md", DESCRIPTION)
        write(catalog / "demo-jsonrpc/1.0.0/openrpc.json", OPENRPC_DOC)
        return catalog

    def assert_rejected(self, catalog: Path, fragment: str) -> None:
        with self.assertRaisesRegex(ValueError, fragment):
            VALIDATOR["validate_catalog"](catalog)

    def test_accepts_all_five_protocol_branches(self) -> None:
        catalog = self.make_five_protocol_catalog()
        connectors = VALIDATOR["validate_catalog"](catalog)
        self.assertEqual(
            sorted(connectors),
            ["billing", "demo-graphql", "demo-jsonrpc", "demo-mcp", "demo-remote-mcp"],
        )

    def test_rejects_remote_mcp_cross_branch_and_capability_errors(self) -> None:
        catalog = self.make_five_protocol_catalog()
        target = catalog / "demo-remote-mcp/1.0.0/connector.yaml"

        write(target, REMOTE_MCP_MANIFEST + "command: npx\n")
        self.assert_rejected(catalog, "must not declare command")

        write(target, REMOTE_MCP_MANIFEST + "config:\n  - name: region\n    type: string\n    env: REGION\n")
        self.assert_rejected(catalog, "unknown manifest fields: config")

        write(target, REMOTE_MCP_MANIFEST + "credentials:\n  - name: apiKey\n    sensitive: true\n    env: API_KEY\n")
        self.assert_rejected(catalog, "unknown manifest fields: credentials")

        write(target, REMOTE_MCP_MANIFEST.replace("  - tools\n", "  - tools\n  - resources\n"))
        self.assert_rejected(catalog, "unknown permission 'resources'")

        write(target, REMOTE_MCP_MANIFEST.replace("type: bearer", "type: basic"))
        self.assert_rejected(catalog, "unsupported auth type")

        write(target, REMOTE_MCP_MANIFEST.replace("mcp-streamable-http", "mcp-stdio"))
        self.assert_rejected(catalog, "not allowed for mcp/streamable_http")

        write(target, REMOTE_MCP_MANIFEST.replace("  - mcp-streamable-http\n", ""))
        self.assert_rejected(catalog, "must require exactly the capabilities")

    def test_accepts_remote_mcp_oauth_auth(self) -> None:
        catalog = self.make_five_protocol_catalog()
        target = catalog / "demo-remote-mcp/1.0.0/connector.yaml"
        write(target, REMOTE_MCP_MANIFEST.replace("type: bearer", "type: oauth"))
        connectors = VALIDATOR["validate_catalog"](catalog)
        self.assertIn("demo-remote-mcp", connectors)

    def test_rejects_same_id_mcp_transport_switch(self) -> None:
        catalog = self.make_five_protocol_catalog()
        write(
            catalog / "demo-mcp/2.0.0/connector.yaml",
            REMOTE_MCP_MANIFEST.replace("id: demo-remote-mcp", "id: demo-mcp").replace(
                "version: 1.0.0", "version: 2.0.0"
            ),
        )
        write(catalog / "demo-mcp/2.0.0/README.md", DESCRIPTION)
        self.assert_rejected(catalog, "switches transport across versions")

    def test_rejects_graphql_invalid_fields_auth_and_capabilities(self) -> None:
        catalog = self.make_five_protocol_catalog()
        target = catalog / "demo-graphql/1.0.0/connector.yaml"

        write(target, GRAPHQL_MANIFEST + "apiSchema: schema.graphql\n")
        self.assert_rejected(catalog, "unknown manifest fields: apiSchema")

        write(target, GRAPHQL_MANIFEST.replace("type: bearer", "type: headers"))
        self.assert_rejected(catalog, "unsupported auth type")

        write(target, GRAPHQL_MANIFEST.replace("  - graphql\n", ""))
        self.assert_rejected(catalog, "must require exactly the capabilities")

        write(target, GRAPHQL_MANIFEST.replace("https://api.example.invalid/graphql", "http://api.example.invalid/graphql"))
        self.assert_rejected(catalog, "baseUrl must be an https:// URL")

    def test_rejects_jsonrpc_external_refs_cross_origin_and_empty_methods(self) -> None:
        catalog = self.make_five_protocol_catalog()
        schema_path = catalog / "demo-jsonrpc/1.0.0/openrpc.json"
        manifest_path = catalog / "demo-jsonrpc/1.0.0/connector.yaml"

        write(schema_path, OPENRPC_DOC.replace("#/components/schemas/Message", "https://evil.invalid/schema.json"))
        self.assert_rejected(catalog, "external or invalid \\$ref")

        write(schema_path, OPENRPC_DOC.replace('"/v1/rpc"', '"https://other.example.invalid/v1/rpc"'))
        self.assert_rejected(catalog, "does not match baseUrl endpoint")

        # Same-origin relative and absolute different paths, plus query/fragment, must be rejected.
        write(schema_path, OPENRPC_DOC.replace('"/v1/rpc"', '"/team-b/rpc"'))
        self.assert_rejected(catalog, "does not match baseUrl endpoint")

        write(schema_path, OPENRPC_DOC.replace('"/v1/rpc"', '"https://rpc.example.invalid/team-b/rpc"'))
        self.assert_rejected(catalog, "does not match baseUrl endpoint")

        write(schema_path, OPENRPC_DOC.replace('"/v1/rpc"', '"/v1/rpc?tenant=b"'))
        self.assert_rejected(catalog, "must not include query or fragment")

        write(schema_path, '{"openrpc": "1.2.6", "info": {"title": "Empty", "version": "1.0.0"}, "methods": []}\n')
        self.assert_rejected(catalog, "at least one valid method")

        write(schema_path, OPENRPC_DOC)
        write(manifest_path, JSONRPC_MANIFEST.replace("openrpc.json", "../openrpc.json"))
        self.assert_rejected(catalog, "must not contain empty, '.', or '..' segments")

        write(manifest_path, JSONRPC_MANIFEST.replace("openrpc.json", "openrpc.yaml"))
        self.assert_rejected(catalog, "must be a self-contained OpenRPC .json file")

    def test_rejects_future_unknown_protocol_and_transport_in_validator(self) -> None:
        catalog = self.make_five_protocol_catalog()
        write(
            catalog / "future-proto/1.0.0/connector.yaml",
            GRAPHQL_MANIFEST.replace("id: demo-graphql", "id: future-proto").replace(
                "protocol: graphql", "protocol: future_protocol"
            ),
        )
        write(catalog / "future-proto/1.0.0/README.md", DESCRIPTION)
        self.assert_rejected(catalog, "unsupported protocol 'future_protocol'")

        shutil.rmtree(catalog / "future-proto")
        write(
            catalog / "future-mcp/1.0.0/connector.yaml",
            REMOTE_MCP_MANIFEST.replace("id: demo-remote-mcp", "id: future-mcp").replace(
                "transport: streamable_http", "transport: future_transport"
            ),
        )
        write(catalog / "future-mcp/1.0.0/README.md", DESCRIPTION)
        self.assert_rejected(catalog, "unsupported transport 'future_transport'")

    def test_official_catalog_categories_cover_every_checked_in_connector(self) -> None:
        connectors = VALIDATOR["validate_catalog"](REPO / "connectors")
        registry = VALIDATOR["load_and_validate_categories_registry"](
            REPO / "connectors", set(connectors)
        )
        self.assertEqual(
            [item["slug"] for item in registry["categories"]],
            [
                "finance",
                "blockchain",
                "developer-tools",
                "communication",
                "productivity",
                "business",
            ],
        )
        self.assertEqual(set(registry["defaults"]), set(connectors))
        self.assertEqual(registry["defaults"]["coingecko"], ["finance"])
        self.assertEqual(registry["defaults"]["playwright-mcp"], ["developer-tools"])
        self.assertEqual(registry["defaults"]["agentinbox-email-mcp"], ["communication"])
        self.assertEqual(registry["defaults"]["agentinbox-wecom-mcp"], ["communication"])
        self.assertEqual(registry["defaults"]["agentinbox-gitea-mcp"], ["developer-tools"])

    def test_validates_explicit_categories_across_all_five_protocols_and_rejects_invalid(self) -> None:
        catalog = self.make_five_protocol_catalog()
        # Add explicit categories across all 5 protocol branches (single and multi-category).
        branch_categories = {
            "billing/1.0.0/connector.yaml": "categories:\n  - business\n  - finance\n",
            "demo-mcp/1.0.0/connector.yaml": "categories:\n  - developer-tools\n",
            "demo-remote-mcp/1.0.0/connector.yaml": "categories:\n  - communication\n  - productivity\n",
            "demo-graphql/1.0.0/connector.yaml": "categories:\n  - blockchain\n  - finance\n",
            "demo-jsonrpc/1.0.0/connector.yaml": "categories:\n  - blockchain\n  - developer-tools\n  - finance\n",
        }
        for rel, cat_block in branch_categories.items():
            path = catalog / rel
            path.write_text(path.read_text(encoding="utf-8") + cat_block, encoding="utf-8")
        VALIDATOR["validate_catalog"](catalog)

        # Unregistered slug in official catalog must fail build/validation.
        billing_path = catalog / "billing/1.0.0/connector.yaml"
        write(billing_path, MANIFEST + "categories:\n  - ai-agents\n")
        self.assert_rejected(catalog, "unregistered category slug 'ai-agents'")

        # Invalid category shapes and values must be rejected.
        invalid_cases = [
            ("categories: null\n", "non-empty list"),
            ("categories: []\n", "non-empty list"),
            ("categories:\n", "non-empty list"),
            ("categories: finance\n", "non-empty list"),
            ("categories:\n  - finance\n  - finance\n", "duplicate category slug"),
            ("categories:\n  - finance\n  - blockchain\n  - business\n  - productivity\n", "1 to 3"),
            ("categories:\n  - Finance\n", "invalid category slug"),
            ("categories:\n  - dev_tools\n", "invalid category slug"),
            ("categories:\n  - 1finance\n", "invalid category slug"),
            ("categories:\n  - a--b\n", "invalid category slug"),
            ("categories:\n  - " + ("a" * 33) + "\n", "invalid category slug"),
        ]
        for cat_block, pattern in invalid_cases:
            with self.subTest(cat_block=cat_block):
                write(billing_path, MANIFEST + cat_block)
                self.assert_rejected(catalog, pattern)

        # Forbidden manifest fields are still rejected alongside valid categories.
        write(billing_path, MANIFEST + "categories:\n  - finance\nscript: evil.sh\n")
        self.assert_rejected(catalog, "must not declare command, script")

    def test_validates_categories_registry_integrity_and_dangling_ids(self) -> None:
        catalog = self.make_five_protocol_catalog()
        registry_path = catalog / "categories.json"

        # Dangling default id must fail.
        bad = json.loads(TEST_CATEGORIES_JSON)
        bad["defaults"]["nonexistent-connector"] = ["finance"]
        write(registry_path, json.dumps(bad) + "\n")
        self.assert_rejected(catalog, "dangling connector id")

        # Unregistered slug in defaults must fail.
        bad = json.loads(TEST_CATEGORIES_JSON)
        bad["defaults"]["billing"] = ["unregistered-slug"]
        write(registry_path, json.dumps(bad) + "\n")
        self.assert_rejected(catalog, "unregistered category slug")

        # Duplicate slug in vocabulary must fail.
        bad = json.loads(TEST_CATEGORIES_JSON)
        bad["categories"].append({"slug": "finance", "labels": {"en": "Dup", "zh-CN": "重复"}})
        write(registry_path, json.dumps(bad) + "\n")
        self.assert_rejected(catalog, "duplicate category slug")

        # Non-string / implicit coercion / null / duplicate in defaults must fail.
        for invalid_value in (None, [], [123], [True], ["finance", "finance"], ["finance", "blockchain", "business", "productivity"]):
            with self.subTest(invalid_value=invalid_value):
                bad = json.loads(TEST_CATEGORIES_JSON)
                bad["defaults"]["billing"] = invalid_value
                write(registry_path, json.dumps(bad) + "\n")
                self.assert_rejected(catalog, "categories|slug|1 to 3|string")

    def test_remote_mcp_oauth_device_code_validation_and_guardrails(self) -> None:
        catalog = self.make_five_protocol_catalog()
        remote_manifest = catalog / "demo-remote-mcp/1.0.0/connector.yaml"

        valid_manifest = """formatVersion: 1
id: demo-remote-mcp
version: 1.0.0
name: Demo Remote MCP
summary: Remote MCP with optional OAuth Device Code fallback.
description: README.md
protocol: mcp
transport: streamable_http
baseUrl: https://cli.weibo.example/mcp
auth:
  type: oauth
  deviceCode:
    issuer: https://cli.weibo.example
    deviceAuthorizationEndpoint: https://open.weibo.example/cli/api/oauth/device/code
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-streamable-http
"""
        write(remote_manifest, valid_manifest)
        VALIDATOR["validate_catalog"](catalog)

        # Reject auth.deviceCode on bearer/none, extra fields, missing fields, and non-public/unsafe URLs.
        invalid_auth_blocks = [
            (
                "auth:\n  type: bearer\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://open.weibo.example/device\n",
                "unexpected auth field",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n",
                "issuer and deviceAuthorizationEndpoint",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://open.weibo.example/device\n    extra: nope\n",
                "issuer and deviceAuthorizationEndpoint",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: http://cli.weibo.example\n    deviceAuthorizationEndpoint: https://open.weibo.example/device\n",
                "public https:// URL",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: http://open.weibo.example/device\n",
                "public https:// URL",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://user:pass@open.weibo.example/device\n",
                "public https:// URL",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://open.weibo.example/device?foo=bar\n",
                "public https:// URL",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://open.weibo.example/device#frag\n",
                "public https:// URL",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://localhost/device\n",
                "public HTTPS domain",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://127.0.0.1/device\n",
                "non-public IP",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://10.0.0.1/device\n",
                "non-public IP",
            ),
            (
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://cli.weibo.example\n    deviceAuthorizationEndpoint: https://169.254.169.254/latest\n",
                "non-public IP",
            ),
        ]
        prefix = valid_manifest.split("auth:\n", 1)[0]
        suffix = "permissions:\n" + valid_manifest.split("permissions:\n", 1)[1]
        for auth_block, pattern in invalid_auth_blocks:
            with self.subTest(auth_block=auth_block):
                write(remote_manifest, prefix + auth_block + suffix)
                self.assert_rejected(catalog, pattern)

        # Restore valid remote MCP manifest and confirm GraphQL / JSON-RPC reject auth.deviceCode.
        write(remote_manifest, valid_manifest)
        graphql_manifest = catalog / "demo-graphql/1.0.0/connector.yaml"
        original_graphql = graphql_manifest.read_text(encoding="utf-8")
        write(
            graphql_manifest,
            original_graphql.replace(
                "auth:\n  type: bearer",
                "auth:\n  type: oauth\n  deviceCode:\n    issuer: https://gql.example\n    deviceAuthorizationEndpoint: https://auth.gql.example/device",
            ),
        )
        self.assert_rejected(catalog, "only allowed for remote MCP oauth packages")


if __name__ == "__main__":
    unittest.main()
