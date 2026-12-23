#!/usr/bin/env python3
"""Regression tests for the isolated official connector catalog build.

Run with Python 3.11+ from any working directory. All fixtures are temporary;
the real generator and catalog validator are loaded without invoking their CLIs.
"""

import hashlib
import shutil
import importlib.util
import json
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

    def test_publishes_full_header_mapping(self):
        manifest = self.connectors / "billing/1.0.0/connector.yaml"
        self.write(manifest, MANIFEST.replace("type: bearer", """type: headers
  fields:
    - name: appKey
      sensitive: true
  headers:
    - name: X-App-Key
      template: '{{appKey}}'"""))
        version = self.build()["connectors"][0]["versions"][0]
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

    def test_builds_checked_in_official_catalog_with_all_four_mcp_presets(self):
        real_repo = SCRIPT.parents[3]
        out = self.root / "checked-in-content"
        out.mkdir()
        catalog = BUILDER.build(real_repo, out, SHA)
        ids = [entry["id"] for entry in catalog["connectors"]]
        self.assertEqual(
            ids,
            [
                "agentinbox-email-mcp",
                "agentinbox-feishu-mcp",
                "agentinbox-github-mcp",
                "agentinbox-telegram-mcp",
                "billing",
                "bitget-public",
                "blockscout",
                "bybit-public",
                "chainbase",
                "chrome-devtools-mcp",
                "coinapi",
                "coingecko",
                "context7-mcp",
                "defillama",
                "defillama-prices",
                "defillama-yields",
                "dexscreener",
                "goldrush-mcp",
                "helius",
                "kraken-public",
                "kucoin-public",
                "matrix",
                "mempool-space",
                "moralis",
                "nodit",
                "notion",
                "playwright-mcp",
                "slack",
                "upbit-public",
            ],
        )
        by_id = {e["id"]: e for e in catalog["connectors"]}
        self.assertEqual(by_id["agentinbox-github-mcp"]["versions"][0]["version"], "0.2.0")
        self.assertEqual(by_id["agentinbox-email-mcp"]["versions"][0]["version"], "0.2.0")
        self.assertEqual(by_id["agentinbox-telegram-mcp"]["versions"][0]["version"], "0.2.0")
        self.assertEqual(by_id["agentinbox-feishu-mcp"]["versions"][0]["version"], "0.2.0")
        self.assertEqual(by_id["agentinbox-github-mcp"]["versions"][0]["args"], ["-y", "@holon-run/agentinbox-plugin-github@0.2.0"])
        self.assertEqual(by_id["agentinbox-email-mcp"]["versions"][0]["args"], ["-y", "@holon-run/agentinbox-plugin-email@0.2.0"])
        self.assertEqual(by_id["agentinbox-telegram-mcp"]["versions"][0]["args"], ["-y", "@holon-run/agentinbox-plugin-telegram@0.2.0"])
        self.assertEqual(by_id["agentinbox-feishu-mcp"]["versions"][0]["args"], ["-y", "@holon-run/agentinbox-plugin-feishu@0.2.0"])
        self.assertEqual(
            [f["name"] for f in by_id["agentinbox-email-mcp"]["versions"][0]["config"]],
            ["emailProvider", "imapHost", "imapPort", "mailbox"],
        )
        self.assertEqual(
            [s["name"] for s in by_id["agentinbox-email-mcp"]["versions"][0]["credentials"]],
            ["emailUsername", "emailPassword"],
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
            for cid in ids:
                detail = (out / locale / "connectors" / cid / "README.md").read_text(encoding="utf-8")
                self.assertIn('class="connector-detail"', detail)
                self.assertIn(cid, detail)
        for entry in catalog["connectors"]:
            for version in entry["versions"]:
                for file in version["files"]:
                    data = (out / "connectors" / file["path"]).read_bytes()
                    self.assertEqual(len(data), file["bytes"])
                    self.assertEqual(hashlib.sha256(data).hexdigest(), file["sha256"])


if __name__ == "__main__":
    unittest.main()
