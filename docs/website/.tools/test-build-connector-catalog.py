#!/usr/bin/env python3
"""Regression tests for the isolated official connector catalog build.

Run with Python 3.11+ from any working directory. All fixtures are temporary;
the real generator and catalog validator are loaded without invoking their CLIs.
"""

import hashlib
import importlib.util
import json
import tempfile
import unittest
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


if __name__ == "__main__":
    unittest.main()
