#!/usr/bin/env python3
"""Regression tests for the isolated official connector catalog build.

Run with Python 3.11+ from any working directory. All fixtures are temporary;
the real generator and catalog validator are loaded without invoking their CLIs.
"""

import hashlib
import importlib.util
import json
import re
import shutil
import tempfile
import unittest
from unittest import mock
from pathlib import Path


SCRIPT = Path(__file__).resolve().with_name("build-connector-catalog.py")
SPEC = importlib.util.spec_from_file_location("build_connector_catalog", SCRIPT)
BUILDER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BUILDER)
SHA = "0123456789abcdef" * 2 + "01234567"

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
# slot, no network target, no executable. Real presets migrate into the
# catalog in a later stage; fixtures stay in tests only.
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


class ConnectorCatalogTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="connector-catalog-test-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.repo = self.root / "repo"
        self.site = self.repo / "docs/website"
        self.connectors = self.repo / "connectors"
        self.output = self.root / "content"
        self.site.mkdir(parents=True)
        self.output.mkdir(parents=True)
        self.write(self.connectors / "connector.schema.json", "{}\n")
        self.write(self.connectors / "categories.json", TEST_CATEGORIES_JSON)
        self.add_version("billing", "1.0.0")
        self.add_mcp_version()
        self.add_version("billing", "2.0.0", base_url="https://api.billing-v2.example.com")
        # v2 adds a write operation, mirroring the checked-in Billing sample.
        self.write(self.connectors / "billing/2.0.0/openapi.yaml", OPENAPI.replace(
            "      responses:",
            "      responses:\n        '200':\n          description: OK\n"
            "    post:\n      operationId: createInvoice\n      responses:",
        ))
        # 10.0.0 sorts after 2.0.0 semantically; lexicographic order would
        # place it first and break the "last version is latest" invariant.
        self.add_version("billing", "10.0.0", base_url="https://api.billing-v10.example.com")

    def write(self, path, value):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value, encoding="utf-8")
        return path

    def add_version(self, connector_id, version, *, base_url="https://api.billing.example.com"):
        directory = self.connectors / connector_id / version
        self.write(directory / "connector.yaml", MANIFEST.replace(
            "version: 1.0.0", f"version: {version}"
        ).replace("https://api.billing.example.com", base_url))
        self.write(directory / "README.md", DESCRIPTION)
        self.write(directory / "openapi.yaml", OPENAPI)
        return directory

    def add_mcp_version(self, connector_id="demo-mcp", version="1.0.0", *, package_version="1.2.3"):
        directory = self.connectors / connector_id / version
        self.write(directory / "connector.yaml", MCP_MANIFEST.replace(
            "version: 1.0.0", f"version: {version}"
        ).replace("@1.2.3", f"@{package_version}"))
        self.write(directory / "README.md", DESCRIPTION)
        return directory

    def build(self):
        return BUILDER.build(self.repo, self.output, SHA)

    def test_publishes_only_dynamic_mapping_in_index_and_full_manifest(self):
        manifest = self.connectors / "billing/1.0.0/connector.yaml"
        self.write(manifest, MANIFEST.replace("type: bearer", """type: headers
  fields:
    - name: appKey
      sensitive: true
  headers:
    - name: X-App-Key
      template: '{{appKey}}'
    - name: X-Protocol-Version
      template: '2026-03-11'"""))
        version = self.build()["connectors"][0]["versions"][0]
        published = self.output / "connectors/billing/1.0.0/connector.yaml"
        self.assertEqual(published.read_bytes(), manifest.read_bytes())
        self.assertEqual(version["auth"], {
            "type": "headers",
            "fields": [{"name": "appKey", "sensitive": True}],
            "headers": [{"name": "X-App-Key", "template": "{{appKey}}"}],
        })

    def test_builds_pages_index_and_byte_identical_resources(self):
        catalog = self.build()
        self.assertEqual(catalog["schema"], 1)
        self.assertEqual(catalog["source"]["sha"], SHA)
        self.assertEqual(catalog["connectors"][0]["id"], "billing")
        self.assertEqual(catalog["connectors"][0]["protocol"], "openapi3")
        self.assertEqual(
            [version["version"] for version in catalog["connectors"][0]["versions"]],
            ["1.0.0", "2.0.0", "10.0.0"],
        )
        for locale in ("", "zh-CN/"):
            directory = self.output / locale / "connectors/README.md"
            self.assertIn("connector-directory", directory.read_text(encoding="utf-8"))
            detail = self.output / locale / "connectors/billing/README.md"
            text = detail.read_text(encoding="utf-8")
            self.assertIn("1.0.0", text)
            self.assertIn("2.0.0", text)
            self.assertIn("api.billing-v2.example.com", text)
            self.assertIn("POST", text)
            self.assertIn("/connectors/billing/1.0.0/connector.yaml", text)
        index = json.loads((self.output / "connectors/index.json").read_text(encoding="utf-8"))
        self.assertEqual(index["basePath"], "/connectors/")
        self.assertEqual(index["connectors"][0]["versions"][1]["baseUrl"],
                         "https://api.billing-v2.example.com")
        self.assertEqual(index["connectors"][0]["versions"][2]["baseUrl"],
                         "https://api.billing-v10.example.com")
        self.assertEqual(index["connectors"][0]["versions"][1]["auth"], {"type": "bearer"})
        self.assertEqual(index["connectors"][0]["versions"][1]["requires"]["capabilities"],
                         ["http", "openapi3"])
        for version in index["connectors"][0]["versions"]:
            for file in version["files"]:
                data = (self.output / "connectors" / file["path"]).read_bytes()
                self.assertEqual(len(data), file["bytes"])
                self.assertEqual(hashlib.sha256(data).hexdigest(), file["sha256"])

    def test_resources_match_repository_bytes(self):
        self.build()
        for version in ("1.0.0", "2.0.0", "10.0.0"):
            for name in ("connector.yaml", "README.md", "openapi.yaml"):
                source = (self.connectors / "billing" / version / name).read_bytes()
                published = (self.output / "connectors" / "billing" / version / name).read_bytes()
                self.assertEqual(source, published)

    def test_rejects_invalid_catalog_before_publishing(self):
        self.write(self.connectors / "billing/1.0.0/connector.yaml",
                   MANIFEST.replace("id: billing", "id: other"))
        with self.assertRaises(ValueError):
            self.build()

    def test_rejects_output_that_replaces_sources(self):
        with self.assertRaises(ValueError):
            BUILDER.build(self.repo, self.connectors, SHA)
        with self.assertRaises(ValueError):
            BUILDER.build(self.repo, self.site, SHA)

    def test_single_protocol_catalog_renders_without_partition_headings(self):
        shutil.rmtree(self.connectors / "demo-mcp")
        self.build()
        for locale in ("", "zh-CN/"):
            text = (self.output / locale / "connectors/README.md").read_text(encoding="utf-8")
            self.assertNotIn("connector-protocol", text)
        index = json.loads((self.output / "connectors/index.json").read_text(encoding="utf-8"))
        self.assertNotIn("mcp", index)
        self.assertTrue(all(entry["protocol"] == "openapi3" for entry in index["connectors"]))
        self.assert_single_array_client_view(index)

    def assert_single_array_client_view(self, index):
        """Mirror the v1 client's parse rules over the single connectors array."""
        self.assertEqual(index["schema"], 1)
        self.assertEqual(index["basePath"], "/connectors/")
        self.assertNotIn("mcp", index)
        self.assertTrue(index["connectors"])
        for entry in index["connectors"]:
            self.assertIn(entry["protocol"], ("openapi3", "mcp"))
            self.assertTrue(entry["versions"])
            for version in entry["versions"]:
                self.assertNotIn("protocol", version)
                self.assertTrue(version["requires"]["capabilities"])
                self.assertTrue(version["files"])
                if entry["protocol"] == "openapi3":
                    self.assertTrue(version["baseUrl"].startswith("https://"))
        billing = next(entry for entry in index["connectors"] if entry["id"] == "billing")
        self.assertEqual(billing["protocol"], "openapi3")
        for version in billing["versions"]:
            self.assertTrue(version["baseUrl"].startswith("https://"))

    def test_single_index_array_branches_on_explicit_protocol(self):
        self.build()
        index = json.loads((self.output / "connectors/index.json").read_text(encoding="utf-8"))
        # One non-empty array, two explicit entry-level protocols: clients
        # distinguish them by the entry protocol, and version entries carry
        # no protocol of their own.
        self.assert_single_array_client_view(index)
        self.assertEqual(sorted(entry["id"] for entry in index["connectors"]),
                         ["billing", "demo-mcp"])
        billing = next(entry for entry in index["connectors"] if entry["id"] == "billing")
        demo = next(entry for entry in index["connectors"] if entry["id"] == "demo-mcp")
        self.assertEqual(billing["protocol"], "openapi3")
        self.assertEqual(demo["protocol"], "mcp")
        mcp = demo["versions"][0]
        self.assertEqual(mcp["transport"], "stdio")
        self.assertEqual(mcp["command"], "npx")
        self.assertEqual(mcp["args"], ["-y", "@holon-run/demo-mcp@1.2.3"])
        self.assertEqual(mcp["requires"]["capabilities"], ["mcp", "mcp-stdio"])
        self.assertEqual(mcp["permissions"], ["tools"])
        self.assertEqual(mcp["credentials"], [{
            "name": "apiToken",
            "sensitive": True,
            "env": "DEMO_API_TOKEN",
            "required": True,
        }])
        self.assertIs(mcp["credentials"][0]["sensitive"], True)
        self.assertIs(mcp["credentials"][0]["required"], True)
        self.assertEqual(mcp["config"], [{
            "name": "logLevel",
            "type": "enum",
            "env": "DEMO_LOG_LEVEL",
            "required": False,
            "values": ["debug", "info"],
            "default": "info",
        }])
        for forbidden in ("baseUrl", "auth", "operations", "plugin"):
            self.assertNotIn(forbidden, mcp)
        openapi = billing["versions"][0]
        self.assertEqual(openapi["auth"], {"type": "bearer"})
        for forbidden in ("transport", "command", "args", "plugin"):
            self.assertNotIn(forbidden, openapi)
        self.assertNotEqual(billing["protocol"], demo["protocol"])

    def test_pages_distinguish_protocols_in_the_mixed_catalog(self):
        self.build()
        for locale in ("", "zh-CN/"):
            directory = self.output / locale / "connectors/README.md"
            text = directory.read_text(encoding="utf-8")
            self.assertIn("Demo MCP", text)
            self.assertIn("Billing", text)
            self.assertIn("OpenAPI", text)
            self.assertIn("MCP stdio", text)
            detail = self.output / locale / "connectors/demo-mcp/README.md"
            mcp_text = detail.read_text(encoding="utf-8")
            self.assertIn("stdio", mcp_text)
            self.assertIn("<code>npx</code>", mcp_text)
            self.assertIn("<code>-y</code>", mcp_text)
            self.assertIn("<code>@holon-run/demo-mcp@1.2.3</code>", mcp_text)
            self.assertIn("logLevel", mcp_text)
            self.assertIn("DEMO_LOG_LEVEL", mcp_text)
            self.assertIn("apiToken", mcp_text)
            self.assertIn("DEMO_API_TOKEN", mcp_text)
            self.assertIn("tools", mcp_text)
            self.assertNotIn("connector-operations", mcp_text)
            self.assertNotIn("Base URL", mcp_text)
            self.assertNotIn("目标地址", mcp_text)
            billing = self.output / locale / "connectors/billing/README.md"
            billing_text = billing.read_text(encoding="utf-8")
            self.assertIn("api.billing.example.com", billing_text)
            self.assertIn("connector-operations", billing_text)

    def test_index_digests_detect_tampering_across_protocols(self):
        first = self.build()
        for entry in first["connectors"]:
            published = entry["versions"][0]["files"][0]
            target = self.output / "connectors" / published["path"]
            target.write_bytes(b"tampered bytes\n")
            digest = hashlib.sha256(target.read_bytes()).hexdigest()
            self.assertNotEqual(digest, published["sha256"],
                                "a tampered published file must not match its recorded digest")
        # A source change becomes a digest change on rebuild: the index
        # always pins the bytes it publishes.
        source = self.connectors / "demo-mcp/1.0.0/README.md"
        source.write_text(DESCRIPTION + "changed\n", encoding="utf-8")
        second = self.build()
        first_mcp = next(e for e in first["connectors"] if e["id"] == "demo-mcp")
        second_mcp = next(e for e in second["connectors"] if e["id"] == "demo-mcp")
        self.assertNotEqual(second_mcp["versions"][0]["files"][1]["sha256"],
                            first_mcp["versions"][0]["files"][1]["sha256"])

    def test_rejects_invalid_mcp_catalog_before_publishing(self):
        self.add_mcp_version(package_version="latest")
        with self.assertRaises(ValueError):
            self.build()

    def test_rejects_mcp_only_official_catalog(self):
        shutil.rmtree(self.connectors / "billing")
        with self.assertRaisesRegex(ValueError, "at least one openapi3"):
            self.build()

    def test_rejects_same_id_switching_protocol_before_publishing(self):
        self.write(self.connectors / "billing/2.0.0/connector.yaml", MCP_MANIFEST.replace(
            "id: demo-mcp", "id: billing").replace("version: 1.0.0", "version: 2.0.0"))
        self.write(self.connectors / "billing/2.0.0/README.md", DESCRIPTION)
        (self.connectors / "billing/2.0.0/openapi.yaml").unlink()
        with self.assertRaisesRegex(ValueError, "switches protocol"):
            self.build()

    def test_generator_build_spawns_no_subprocess(self):
        def forbidden(*arguments, **keywords):
            raise AssertionError("the isolated catalog build must never spawn a subprocess")

        with mock.patch.multiple("subprocess", run=forbidden, Popen=forbidden,
                                 check_output=forbidden, check_call=forbidden):
            catalog = self.build()
        self.assertEqual(sorted(entry["id"] for entry in catalog["connectors"]),
                         ["billing", "demo-mcp"])
        billing = next(entry for entry in catalog["connectors"] if entry["id"] == "billing")
        demo = next(entry for entry in catalog["connectors"] if entry["id"] == "demo-mcp")
        self.assertEqual(len(billing["versions"]), 3)
        self.assertEqual(len(demo["versions"]), 1)

    def test_builds_checked_in_official_catalog_with_all_official_mcp_presets(self):
        real_repo = SCRIPT.parents[3]
        out = self.root / "checked-in-content"
        out.mkdir()
        catalog = BUILDER.build(real_repo, out, SHA)
        ids = [entry["id"] for entry in catalog["connectors"]]
        self.assertEqual(
            sorted(ids),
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
        by_id = {e["id"]: e for e in catalog["connectors"]}
        # github, telegram, and feishu keep 0.2.0 installable below the latest 0.3.0.
        self.assertEqual(
            [v["version"] for v in by_id["agentinbox-github-mcp"]["versions"]],
            ["0.2.0", "0.3.0"],
        )
        self.assertEqual(
            [v["version"] for v in by_id["agentinbox-email-mcp"]["versions"]],
            ["0.2.0"],
        )
        self.assertEqual(
            [v["version"] for v in by_id["agentinbox-telegram-mcp"]["versions"]],
            ["0.2.0", "0.3.0"],
        )
        self.assertEqual(
            [v["version"] for v in by_id["agentinbox-feishu-mcp"]["versions"]],
            ["0.2.0", "0.3.0"],
        )
        self.assertEqual(
            [v["version"] for v in by_id["agentinbox-wecom-mcp"]["versions"]],
            ["0.1.0"],
        )
        self.assertEqual(
            [v["version"] for v in by_id["agentinbox-gitea-mcp"]["versions"]],
            ["0.1.0"],
        )
        self.assertEqual(
            [v["version"] for v in by_id["weibo"]["versions"]],
            ["0.1.0", "0.1.1"],
        )
        for weibo_version in by_id["weibo"]["versions"]:
            self.assertEqual(weibo_version["auth"], {"type": "oauth"})
        weibo_011 = next(v for v in by_id["weibo"]["versions"] if v["version"] == "0.1.1")
        self.assertIn("weibo/0.1.1/connector.yaml", [f["path"] for f in weibo_011["files"]])
        self.assertIn("weibo/0.1.1/README.md", [f["path"] for f in weibo_011["files"]])
        self.assertEqual(
            [(v["version"], v["args"]) for v in by_id["agentinbox-github-mcp"]["versions"]],
            [
                ("0.2.0", ["-y", "@holon-run/agentinbox-plugin-github@0.2.0"]),
                ("0.3.0", ["-y", "@holon-run/agentinbox-plugin-github@0.3.0"]),
            ],
        )
        self.assertEqual(by_id["agentinbox-email-mcp"]["versions"][0]["args"], ["-y", "@holon-run/agentinbox-plugin-email@0.2.0"])
        self.assertEqual(
            [(v["version"], v["args"]) for v in by_id["agentinbox-wecom-mcp"]["versions"]],
            [("0.1.0", ["-y", "@holon-run/agentinbox-plugin-wecom@0.1.0"])],
        )
        self.assertEqual(
            [(v["version"], v["args"]) for v in by_id["agentinbox-gitea-mcp"]["versions"]],
            [("0.1.0", ["-y", "@holon-run/agentinbox-plugin-gitea@0.1.0"])],
        )
        self.assertEqual(
            [(v["version"], v["args"]) for v in by_id["agentinbox-telegram-mcp"]["versions"]],
            [
                ("0.2.0", ["-y", "@holon-run/agentinbox-plugin-telegram@0.2.0"]),
                ("0.3.0", ["-y", "@holon-run/agentinbox-plugin-telegram@0.3.0"]),
            ],
        )
        self.assertEqual(
            [(v["version"], v["args"]) for v in by_id["agentinbox-feishu-mcp"]["versions"]],
            [
                ("0.2.0", ["-y", "@holon-run/agentinbox-plugin-feishu@0.2.0"]),
                ("0.3.0", ["-y", "@holon-run/agentinbox-plugin-feishu@0.3.0"]),
            ],
        )
        self.assertEqual(
            [f["name"] for f in by_id["agentinbox-email-mcp"]["versions"][0]["config"]],
            ["emailProvider", "imapHost", "imapPort", "mailbox"],
        )
        self.assertEqual(
            [s["name"] for s in by_id["agentinbox-email-mcp"]["versions"][0]["credentials"]],
            ["emailUsername", "emailPassword"],
        )
        wecom_config = by_id["agentinbox-wecom-mcp"]["versions"][0]["config"]
        self.assertEqual([f["name"] for f in wecom_config], ["wecomGatewayTools"])
        # No default keeps the office gateway tools disabled until granted explicitly.
        self.assertNotIn("default", wecom_config[0])
        self.assertEqual(
            [s["name"] for s in by_id["agentinbox-wecom-mcp"]["versions"][0]["credentials"]],
            ["wecomBotId", "wecomBotSecret"],
        )
        gitea_config = by_id["agentinbox-gitea-mcp"]["versions"][0]["config"]
        self.assertEqual(
            [(f["name"], f["type"], f["env"]) for f in gitea_config],
            [
                ("giteaUrl", "string", "GITEA_URL"),
                ("giteaAllowComments", "boolean", "GITEA_ALLOW_COMMENTS"),
            ],
        )
        # The comment write opt-in defaults to the string "false", so add_comment stays disabled.
        self.assertEqual(gitea_config[1]["default"], "false")
        self.assertEqual(
            [s["name"] for s in by_id["agentinbox-gitea-mcp"]["versions"][0]["credentials"]],
            ["giteaToken"],
        )
        self.assertEqual(
            by_id["moralis"]["versions"][0]["baseUrl"],
            "https://deep-index.moralis.io/api/v2.2",
        )
        self.assertEqual(
            by_id["moralis"]["versions"][0]["auth"]["headers"][0]["template"],
            "{{moralisKey}}",
        )
        self.assertEqual(
            [s["name"] for s in by_id["goldrush-mcp"]["versions"][0]["credentials"]],
            ["goldrushApiKey"],
        )
        self.assertEqual(
            by_id["agentinbox-feishu-mcp"]["versions"][0]["config"][0]["values"],
            ["https://open.feishu.cn/open-apis", "https://open.larksuite.com/open-apis"],
        )
        for locale in ("", "zh-CN/"):
            directory = (out / locale / "connectors/README.md").read_text(encoding="utf-8")
            self.assertIn("data-connector-category-filters", directory)
            self.assertIn('data-connector-category=""', directory)
            if locale == "zh-CN/":
                self.assertIn("金融行情", directory)
                self.assertIn("开发工具", directory)
                self.assertIn("清除筛选", directory)
            else:
                self.assertIn("Finance &amp; Markets", directory)
                self.assertIn("Developer Tools", directory)
                self.assertIn("Clear filters", directory)
            self.assertIn('src="/connectors/icons/notion.png"', directory)
            for cid in ids:
                detail = (out / locale / "connectors" / cid / "README.md").read_text(encoding="utf-8")
                self.assertIn('class="connector-detail"', detail)
                self.assertIn('class="connector-categories"', detail)
                self.assertIn(cid, detail)
        # Existing clients reject unknown connector-entry keys: the published
        # official index keeps its original key set even though the website
        # renders catalog-level icons from the canonical icons/<id>.png path.
        published_index = json.loads((out / "connectors/index.json").read_text(encoding="utf-8"))
        for entry in published_index["connectors"]:
            self.assertEqual(
                set(entry.keys()),
                {"id", "name", "summary", "protocol", "versions"},
                f"official index entry {entry['id']} must keep original key set",
            )
            for version in entry["versions"]:
                self.assertNotIn("categories", version)
        self.assertTrue((out / "connectors/icons/notion.png").is_file())
        for entry in catalog["connectors"]:
            for version in entry["versions"]:
                for file in version["files"]:
                    data = (out / "connectors" / file["path"]).read_bytes()
                    self.assertEqual(len(data), file["bytes"])
                    self.assertEqual(hashlib.sha256(data).hexdigest(), file["sha256"])

    def test_builds_mixed_five_protocol_catalog_and_detail_pages(self):
        self.write(
            self.connectors / "demo-remote-mcp/1.0.0/connector.yaml",
            """formatVersion: 1
id: demo-remote-mcp
version: 1.0.0
name: Demo Remote MCP
summary: Remote Streamable HTTP MCP fixture.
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
""",
        )
        self.write(self.connectors / "demo-remote-mcp/1.0.0/README.md", DESCRIPTION)
        self.write(
            self.connectors / "demo-graphql/1.0.0/connector.yaml",
            """formatVersion: 1
id: demo-graphql
version: 1.0.0
name: Demo GraphQL
summary: GraphQL fixture.
description: README.md
protocol: graphql
baseUrl: https://api.example.invalid/graphql
auth:
  type: bearer
requires:
  capabilities:
    - http
    - graphql
""",
        )
        self.write(self.connectors / "demo-graphql/1.0.0/README.md", DESCRIPTION)
        self.write(
            self.connectors / "demo-jsonrpc/1.0.0/connector.yaml",
            """formatVersion: 1
id: demo-jsonrpc
version: 1.0.0
name: Demo JSON-RPC
summary: JSON-RPC fixture.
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
""",
        )
        self.write(self.connectors / "demo-jsonrpc/1.0.0/README.md", DESCRIPTION)
        self.write(
            self.connectors / "demo-jsonrpc/1.0.0/openrpc.json",
            json.dumps({
                "openrpc": "1.2.6",
                "info": {"title": "Demo RPC", "version": "1.0.0"},
                "servers": [{"url": "/v1/rpc"}],
                "methods": [{"name": "ping", "params": []}],
            }) + "\n",
        )

        catalog = self.build()
        by_id = {entry["id"]: entry for entry in catalog["connectors"]}
        self.assertEqual(
            sorted(by_id),
            ["billing", "demo-graphql", "demo-jsonrpc", "demo-mcp", "demo-remote-mcp"],
        )

        remote = by_id["demo-remote-mcp"]["versions"][0]
        self.assertEqual(remote["transport"], "streamable_http")
        self.assertEqual(remote["baseUrl"], "https://mcp.example.invalid/v1/mcp")
        self.assertEqual(remote["auth"], {"type": "bearer"})
        self.assertEqual(remote["permissions"], ["tools"])
        self.assertEqual(remote["requires"]["capabilities"], ["mcp", "mcp-streamable-http"])
        for forbidden in ("command", "args", "config", "credentials", "operations", "methods", "apiSchema"):
            self.assertNotIn(forbidden, remote)

        gql = by_id["demo-graphql"]["versions"][0]
        self.assertEqual(gql["baseUrl"], "https://api.example.invalid/graphql")
        self.assertEqual(gql["auth"], {"type": "bearer"})
        self.assertEqual(gql["requires"]["capabilities"], ["http", "graphql"])
        for forbidden in ("apiSchema", "operations", "methods", "transport", "command"):
            self.assertNotIn(forbidden, gql)

        rpc = by_id["demo-jsonrpc"]["versions"][0]
        self.assertEqual(rpc["baseUrl"], "https://rpc.example.invalid/v1/rpc")
        self.assertEqual(rpc["apiSchema"], "openrpc.json")
        self.assertEqual(rpc["auth"], {"type": "none"})
        self.assertEqual(rpc["methods"], ["ping"])
        self.assertEqual(rpc["requires"]["capabilities"], ["http", "jsonrpc"])
        self.assertNotIn("operations", rpc)

        for locale in ("", "zh-CN/"):
            directory = (self.output / locale / "connectors/README.md").read_text(encoding="utf-8")
            for cid in ("demo-remote-mcp", "demo-graphql", "demo-jsonrpc"):
                self.assertIn(cid, directory)
                detail = (self.output / locale / "connectors" / cid / "README.md").read_text(encoding="utf-8")
                self.assertIn('class="connector-detail"', detail)
            remote_detail = (self.output / locale / "connectors/demo-remote-mcp/README.md").read_text(encoding="utf-8")
            self.assertIn("streamable_http", remote_detail)
            self.assertIn("https://mcp.example.invalid/v1/mcp", remote_detail)
            self.assertNotIn("connector-operations", remote_detail)
            gql_detail = (self.output / locale / "connectors/demo-graphql/README.md").read_text(encoding="utf-8")
            self.assertIn("https://api.example.invalid/graphql", gql_detail)
            self.assertNotIn("connector-operations", gql_detail)
            rpc_detail = (self.output / locale / "connectors/demo-jsonrpc/README.md").read_text(encoding="utf-8")
            self.assertIn("openrpc.json", rpc_detail)
            self.assertIn("ping", rpc_detail)

    def test_generator_rejects_undefined_future_protocol_and_transport(self):
        self.write(
            self.connectors / "future-proto/1.0.0/connector.yaml",
            """formatVersion: 1
id: future-proto
version: 1.0.0
name: Future Protocol
summary: Undefined protocol.
description: README.md
protocol: future_protocol
baseUrl: https://future.example.invalid/api
auth:
  type: none
requires:
  capabilities:
    - future
""",
        )
        self.write(self.connectors / "future-proto/1.0.0/README.md", DESCRIPTION)
        with self.assertRaisesRegex(ValueError, "unsupported protocol 'future_protocol'"):
            self.build()

        shutil.rmtree(self.connectors / "future-proto")
        self.write(
            self.connectors / "future-mcp/1.0.0/connector.yaml",
            """formatVersion: 1
id: future-mcp
version: 1.0.0
name: Future MCP
summary: Undefined MCP transport.
description: README.md
protocol: mcp
transport: future_transport
baseUrl: https://future.example.invalid/mcp
auth:
  type: none
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-future
""",
        )
        self.write(self.connectors / "future-mcp/1.0.0/README.md", DESCRIPTION)
        with self.assertRaisesRegex(ValueError, "unsupported transport 'future_transport'"):
            self.build()

    def test_categories_precedence_version_changes_bilingual_rendering_and_dedup(self):
        # Set up isolated fixtures covering:
        # - billing: default ["business"], v1.0.0 has explicit ["finance"],
        #   v2.0.0 has explicit ["finance", "blockchain"], v10.0.0 omits categories
        #   -> index omits categories (latest wins, no merge); pages fall back to default ["business"]
        # - explicit-win: default ["business"], latest explicit ["finance", "blockchain"]
        #   -> index emits ["finance", "blockchain"]; explicit beats default on pages
        # - uncategorized-mcp: no default, no explicit -> uncategorized, visible in All
        # - version-change: v1.0.0 ["finance"], v2.0.0 ["developer-tools"] -> index emits ["developer-tools"] only
        categories_doc = json.loads(TEST_CATEGORIES_JSON)
        categories_doc["defaults"] = {
            "billing": ["business"],
            "explicit-win": ["business"],
        }
        self.write(self.connectors / "categories.json", json.dumps(categories_doc, indent=2) + "\n")

        self.write(
            self.connectors / "billing/1.0.0/connector.yaml",
            MANIFEST + "categories:\n  - finance\n",
        )
        self.write(
            self.connectors / "billing/2.0.0/connector.yaml",
            MANIFEST.replace("version: 1.0.0", "version: 2.0.0")
            .replace("https://api.billing.example.com", "https://api.billing-v2.example.com")
            + "categories:\n  - finance\n  - blockchain\n",
        )
        # billing/10.0.0 omits categories intentionally.

        self.add_version("explicit-win", "1.0.0")
        self.write(
            self.connectors / "explicit-win/1.0.0/connector.yaml",
            MANIFEST.replace("id: billing", "id: explicit-win")
            .replace("name: Billing", "name: Explicit Win")
            + "categories:\n  - finance\n  - blockchain\n",
        )

        self.add_version("version-change", "1.0.0")
        self.write(
            self.connectors / "version-change/1.0.0/connector.yaml",
            MANIFEST.replace("id: billing", "id: version-change")
            .replace("name: Billing", "name: Version Change")
            + "categories:\n  - finance\n",
        )
        self.add_version("version-change", "2.0.0")
        self.write(
            self.connectors / "version-change/2.0.0/connector.yaml",
            MANIFEST.replace("id: billing", "id: version-change")
            .replace("name: Billing", "name: Version Change")
            .replace("version: 1.0.0", "version: 2.0.0")
            + "categories:\n  - developer-tools\n",
        )

        catalog = self.build()
        by_id = {entry["id"]: entry for entry in catalog["connectors"]}
        # billing latest (10.0.0) omits categories -> omitted in index.json (no merge from 1.0.0/2.0.0, no default written back)
        self.assertNotIn("categories", by_id["billing"])
        # demo-mcp has no explicit and no default -> omitted in index.json
        self.assertNotIn("categories", by_id["demo-mcp"])
        # explicit-win emits explicit categories (never repeated in version rows)
        self.assertEqual(by_id["explicit-win"]["categories"], ["finance", "blockchain"])
        for version in by_id["explicit-win"]["versions"]:
            self.assertNotIn("categories", version)
        # version-change takes highest semantic version only
        self.assertEqual(by_id["version-change"]["categories"], ["developer-tools"])
        for version in by_id["version-change"]["versions"]:
            self.assertNotIn("categories", version)

        # Bilingual directory & detail pages:
        for locale, finance_label, business_label, dev_label, all_label in (
            ("", "Finance &amp; Markets", "Business", "Developer Tools", "All"),
            ("zh-CN/", "金融行情", "商业服务", "开发工具", "全部"),
        ):
            directory = (self.output / locale / "connectors/README.md").read_text(encoding="utf-8")
            self.assertIn(f'data-connector-category="" aria-pressed="true">{all_label}', directory)
            # Only categories present in current catalog appear in filter bar (communication & productivity absent).
            self.assertIn('data-connector-category="finance"', directory)
            self.assertIn('data-connector-category="blockchain"', directory)
            self.assertIn('data-connector-category="developer-tools"', directory)
            self.assertIn('data-connector-category="business"', directory)
            self.assertNotIn('data-connector-category="communication"', directory)
            self.assertNotIn('data-connector-category="productivity"', directory)
            self.assertIn(finance_label, directory)
            self.assertIn(business_label, directory)
            self.assertIn(dev_label, directory)
            # Multi-category entry appears exactly once (no duplication).
            self.assertEqual(directory.count('data-connector-id="explicit-win"'), 1)
            self.assertIn('data-connector-id="explicit-win" data-branch="openapi3" data-connector-categories="finance blockchain"', directory)
            # Uncategorized entry is present in DOM with empty categories attribute (visible in All).
            self.assertIn('data-connector-id="demo-mcp" data-branch="mcp:stdio" data-connector-categories=""', directory)
            # Explicit overrides default on detail page (explicit-win shows finance/blockchain, NOT business).
            explicit_detail = (self.output / locale / "connectors/explicit-win/README.md").read_text(encoding="utf-8")
            self.assertIn('data-category-slug="finance"', explicit_detail)
            self.assertIn('data-category-slug="blockchain"', explicit_detail)
            self.assertNotIn('data-category-slug="business"', explicit_detail)
            # Billing falls back to default business on detail page.
            billing_detail = (self.output / locale / "connectors/billing/README.md").read_text(encoding="utf-8")
            self.assertIn('data-category-slug="business"', billing_detail)
            # Uncategorized detail omits category block.
            demo_detail = (self.output / locale / "connectors/demo-mcp/README.md").read_text(encoding="utf-8")
            self.assertNotIn('class="connector-categories"', demo_detail)

        # Unregistered slug fails official build.
        self.write(
            self.connectors / "explicit-win/1.0.0/connector.yaml",
            MANIFEST.replace("id: billing", "id: explicit-win")
            .replace("name: Billing", "name: Explicit Win")
            + "categories:\n  - future-unregistered\n",
        )
        with self.assertRaisesRegex(ValueError, "unregistered category slug 'future-unregistered'"):
            self.build()

    def test_literal_all_category_slug_stays_distinct_from_unfiltered_reset_button(self):
        categories_doc = json.loads(TEST_CATEGORIES_JSON)
        categories_doc["categories"].append(
            {"slug": "all", "labels": {"en": "Literal All", "zh-CN": "字面量 All"}}
        )
        self.write(self.connectors / "categories.json", json.dumps(categories_doc, indent=2) + "\n")
        self.write(
            self.connectors / "billing/10.0.0/connector.yaml",
            MANIFEST.replace("version: 1.0.0", "version: 10.0.0")
            .replace("https://api.billing.example.com", "https://api.billing-v10.example.com")
            + "categories:\n  - all\n",
        )
        self.build()
        for locale, all_label, literal_label in (
            ("", "All", "Literal All"),
            ("zh-CN/", "全部", "字面量 All"),
        ):
            directory = (self.output / locale / "connectors/README.md").read_text(encoding="utf-8")
            self.assertIn(f'data-connector-category="" aria-pressed="true">{all_label}', directory)
            self.assertIn(f'data-connector-category="all" aria-pressed="false">{literal_label}', directory)
            self.assertIn('data-connector-id="billing" data-branch="openapi3" data-connector-categories="all"', directory)
            self.assertIn('data-connector-id="demo-mcp" data-branch="mcp:stdio" data-connector-categories=""', directory)

    def test_preferred_category_order_descending_versions_and_display_overrides(self):
        real_repo = SCRIPT.parents[3]
        out = self.root / "display-check-content"
        out.mkdir()
        BUILDER.build(real_repo, out, SHA)

        zh_dir = (out / "zh-CN/connectors/README.md").read_text(encoding="utf-8")
        en_dir = (out / "connectors/README.md").read_text(encoding="utf-8")
        # Engineering & collaboration categories appear ahead of finance & blockchain pills.
        self.assertLess(
            zh_dir.index('data-connector-category="developer-tools"'),
            zh_dir.index('data-connector-category="finance"'),
        )
        self.assertLess(
            en_dir.index('data-connector-category="communication"'),
            en_dir.index('data-connector-category="blockchain"'),
        )
        # Event-wake quick filter and localized Chinese summary appear on zh-CN directory.
        self.assertIn("data-connector-events-only", zh_dir)
        self.assertIn("支持事件唤醒", zh_dir)
        self.assertIn("官方 GitHub MCP 连接器", zh_dir)

        # Multi-version detail page renders newest version (0.3.0) open ahead of collapsed 0.2.0.
        gh_detail = (out / "zh-CN/connectors/agentinbox-github-mcp/README.md").read_text(encoding="utf-8")
        self.assertLess(gh_detail.index("0.3.0"), gh_detail.index("历史版本 0.2.0"))
        self.assertIn("holon config connector install agentinbox-github-mcp --version 0.3.0", gh_detail)

        # Stateful browser MCP detail includes recommended --idle-ttl-secs 300 flag.
        pw_detail = (out / "zh-CN/connectors/playwright-mcp/README.md").read_text(encoding="utf-8")
        self.assertIn("--idle-ttl-secs 300", pw_detail)

        # Packages with required slots (e.g. Telegram botToken, Feishu config + credentials)
        # separate registration from launch approval/sync in both locales, warn against reusing
        # an existing instance ID, and require binding credentials/config before approve-launch.
        for prefix, overwrite_word in (("", "overwrites"), ("zh-CN/", "覆盖")):
            tg_detail = (out / f"{prefix}connectors/agentinbox-telegram-mcp/README.md").read_text(encoding="utf-8")
            blocks = re.findall(r"<pre><code>([\s\S]*?)</code></pre>", tg_detail)
            self.assertEqual(len(blocks), 2, f"{prefix}telegram detail must split registration and launch blocks")
            register_block, launch_block = blocks
            self.assertIn("holon config connector install agentinbox-telegram-mcp --version 0.3.0", register_block)
            self.assertIn("holon config connector add &lt;CONNECTOR_ID&gt;", register_block)
            self.assertIn("--credential &lt;CREDENTIAL_PROFILE&gt;", register_block)
            self.assertNotIn("approve-launch", register_block)
            self.assertNotIn("connector sync", register_block)
            self.assertIn("holon config connector show &lt;CONNECTOR_ID&gt;", launch_block)
            self.assertIn("holon config connector approve-launch &lt;CONNECTOR_ID&gt;", launch_block)
            self.assertIn("holon config connector sync &lt;CONNECTOR_ID&gt;", launch_block)
            self.assertLess(
                launch_block.index("connector show"),
                launch_block.index("approve-launch"),
            )
            self.assertLess(
                launch_block.index("approve-launch"),
                launch_block.index("connector sync"),
            )
            install_section = tg_detail.split('<section class="connector-install-box">', 1)[1].split("</section>", 1)[0]
            self.assertIn("<code>botToken</code>", install_section)
            self.assertIn(overwrite_word, install_section)

            feishu_detail = (out / f"{prefix}connectors/agentinbox-feishu-mcp/README.md").read_text(encoding="utf-8")
            feishu_register = re.findall(r"<pre><code>([\s\S]*?)</code></pre>", feishu_detail)[0]
            self.assertIn("--config feishuApiBase=&lt;FEISHU_API_BASE&gt;", feishu_register)
            self.assertIn("--credential &lt;CREDENTIAL_PROFILE&gt;", feishu_register)

    def test_remote_mcp_device_code_manifest_keeps_v1_index_compatible(self) -> None:
        temp = Path(tempfile.mkdtemp(prefix="holon-catalog-device-code-"))
        self.addCleanup(shutil.rmtree, temp, True)
        repo = temp / "repo"
        shutil.copytree(BUILDER.REPO / "connectors", repo / "connectors")
        self.write(
            repo / "connectors/weibo-device-demo/0.1.0/connector.yaml",
            """formatVersion: 1
id: weibo-device-demo
version: 0.1.0
name: Weibo Device Demo
summary: Remote MCP OAuth package with deviceCode fallback.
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
""",
        )
        self.write(repo / "connectors/weibo-device-demo/0.1.0/README.md", "# Weibo Device Demo\n")
        categories_path = repo / "connectors/categories.json"
        categories = json.loads(categories_path.read_text(encoding="utf-8"))
        categories["defaults"]["weibo-device-demo"] = ["communication"]
        categories_path.write_text(json.dumps(categories, indent=2) + "\n", encoding="utf-8")

        catalog = BUILDER.read_catalog(repo, SHA)
        entry = next(c for c in catalog["connectors"] if c["id"] == "weibo-device-demo")
        version = entry["versions"][0]
        # Index keeps simple { "type": "oauth" } so older clients do not break
        # while the digest-pinned connector.yaml preserves auth.deviceCode.
        self.assertEqual(version["auth"], {"type": "oauth"})
        self.assertIn("weibo-device-demo/0.1.0/connector.yaml", [f["path"] for f in version["files"]])


if __name__ == "__main__":
    unittest.main()
