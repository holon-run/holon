"""Unit tests for the Golden-DB desensitization checklist (#4716)."""

import json
import shutil
import sqlite3
import tempfile
import unittest
from pathlib import Path

from scripts.golden_db import verify


class GoldenDbVerifyTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_checked_in_snapshots_pass_the_checklist(self):
        problems = verify.run(verify.FIXTURES_DIR)
        self.assertEqual(problems, [])

    def test_sidecar_and_version_mismatch_are_rejected(self):
        manifest = json.loads((verify.FIXTURES_DIR / "manifest.json").read_text())
        entry = manifest["snapshots"][0]
        path = self.dir / entry["file"]
        shutil.copy(verify.FIXTURES_DIR / entry["file"], path)
        connection = sqlite3.connect(path)
        connection.execute("PRAGMA user_version = 999")
        connection.commit()
        connection.close()
        (self.dir / (entry["file"] + "-wal")).write_bytes(b"stale wal")
        (self.dir / "manifest.json").write_text(json.dumps(manifest))
        problems = verify.run(self.dir)
        self.assertTrue(any("sidecar" in problem for problem in problems))
        self.assertTrue(any("user_version" in problem for problem in problems))

    def test_absolute_path_leak_is_rejected(self):
        manifest = json.loads((verify.FIXTURES_DIR / "manifest.json").read_text())
        entry = manifest["snapshots"][0]
        path = self.dir / entry["file"]
        shutil.copy(verify.FIXTURES_DIR / entry["file"], path)
        connection = sqlite3.connect(path)
        connection.execute(
            "UPDATE work_items SET objective = '/home/operator/leaked objective'"
        )
        connection.commit()
        connection.close()
        (self.dir / "manifest.json").write_text(json.dumps(manifest))
        problems = verify.run(self.dir)
        self.assertTrue(any("absolute home path" in problem for problem in problems))

    def test_update_refreshes_computed_fields(self):
        manifest = json.loads((verify.FIXTURES_DIR / "manifest.json").read_text())
        for item in manifest["snapshots"]:
            shutil.copy(verify.FIXTURES_DIR / item["file"], self.dir / item["file"])
            item.pop("sha256", None)
        (self.dir / "manifest.json").write_text(json.dumps(manifest))
        problems = verify.run(self.dir)
        self.assertEqual(len(problems), len(manifest["snapshots"]))
        for item in manifest["snapshots"]:
            self.assertTrue(
                any(
                    problem.startswith("%s: manifest sha256 mismatch" % item["file"])
                    for problem in problems
                ),
                "expected a sha256 mismatch report for %s" % item["file"],
            )
        problems = verify.run(self.dir, update=True)
        self.assertEqual(problems, [])
        refreshed = json.loads((self.dir / "manifest.json").read_text())
        for item in refreshed["snapshots"]:
            self.assertIn("sha256", item)
            self.assertGreater(item["size_bytes"], 0)
            self.assertIsInstance(item["row_counts"], dict)


if __name__ == "__main__":
    unittest.main()
