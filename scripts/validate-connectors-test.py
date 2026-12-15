#!/usr/bin/env python3
"""Regression tests for the connector catalog validator and YAML subset parser."""

import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


HERE = Path(__file__).resolve().parent
REPO = HERE.parent
VALIDATOR = runpy.run_path(str(HERE / "validate-connectors.py"))
YAML = runpy.run_path(str(HERE / "yaml_subset.py"))


def copy_catalog(target: Path) -> Path:
    shutil.copytree(REPO / "connectors", target / "connectors")
    return target / "connectors"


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
        self.assertEqual(sorted(connectors), ["billing"])
        self.assertEqual(sorted(connectors["billing"]), ["1.0.0", "2.0.0"])

    def test_accepts_a_minimal_catalog(self) -> None:
        catalog = self.root / "connectors"
        write(catalog / "connector.schema.json", "{}\n")
        write(catalog / "billing/1.0.0/connector.yaml", MANIFEST)
        write(catalog / "billing/1.0.0/README.md", DESCRIPTION)
        write(catalog / "billing/1.0.0/openapi.yaml", OPENAPI)
        self.assertEqual(sorted(self.validate(catalog)), ["billing"])

    def test_auth_declarations(self):
        catalog = self.prepare()
        path = catalog / "billing/1.0.0/connector.yaml"
        combo = HEADER_AUTH.replace("X-Client-Id", "Authorization").replace(
            "{{clientId}}", "Bearer {{clientId}}")
        for auth in ["type: none", "type: basic", HEADER_AUTH, combo]:
            with self.subTest(auth=auth):
                write(path, MANIFEST.replace("type: bearer", auth))
                self.validate(catalog)
        for auth in [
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

    def test_rejects_unknown_capabilities_and_duplicate_entries(self) -> None:
        catalog = self.prepare()
        manifest = MANIFEST.replace("    - http\n", "    - http\n    - teleport\n")
        write(catalog / "billing/1.0.0/connector.yaml", manifest)
        self.assert_rejected(catalog, "unknown capability")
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
        self.assert_rejected(catalog, "catalog is empty")
        catalog = self.prepare()
        write(catalog / "loose.yaml", "a: b\n")
        self.assert_rejected(catalog, "catalog root")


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


if __name__ == "__main__":
    unittest.main()
