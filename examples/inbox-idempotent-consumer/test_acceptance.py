"""Offline acceptance tests for the example CLI and its on-disk database."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from threading import Barrier
import unittest


HERE = Path(__file__).resolve().parent


OPERATION_KEY = "v1:orders:demo:store-1:order:42:created:1"


def delivery(entry_id, key=OPERATION_KEY):
    return {
        "metadata": {
            "owner_agent_id": "orders",
            "binding_id": "verified-orders",
            "binding_generation": 1,
            "entry": {"entry_id": entry_id},
            "operation_key": key,
        },
        "payload": {"payload_json": {"order_id": 42}},
    }


class ConsumerAcceptance(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir=HERE)
        self.addCleanup(directory.cleanup)
        self.db = Path(directory.name) / "consumer.sqlite"

    def invoke(
        self, detail, *, consumer="orders", action="record", verified=True, fail=False, start=None
    ):
        command = [
            sys.executable, str(HERE / "consume.py"), "--db", str(self.db),
            "--consumer", consumer, "--action", action, "--owner-agent", "orders",
            "--trusted-binding", "verified-orders", "1",
        ]
        if verified:
            command.append("--verified-inbox-input")
        if fail:
            command.append("--fail-before-commit")
        with subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True,
        ) as process:
            try:
                # Both child processes must be running before either gets its input.
                if start is not None:
                    start.wait()
                stdout, stderr = process.communicate(json.dumps(detail), timeout=15)
                return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)
            finally:
                if process.poll() is None:
                    process.kill()

    def receipt(self, response):
        self.assertEqual(response.returncode, 0, response.stderr)
        return json.loads(response.stdout)

    def counts(self):
        with closing(sqlite3.connect(self.db)) as db:
            claims = db.execute("SELECT COUNT(*) FROM processed_operations").fetchone()[0]
            effects = db.execute("SELECT COUNT(*) FROM effects").fetchone()[0]
        return claims, effects

    def test_two_processes_then_restart_apply_one_effect(self):
        start = Barrier(2, timeout=5)

        with ThreadPoolExecutor(max_workers=2) as pool:
            first = pool.submit(self.invoke, delivery("first"), start=start)
            second = pool.submit(self.invoke, delivery("second"), start=start)
            receipts = [self.receipt(first.result()), self.receipt(second.result())]

        self.assertEqual([receipt["entry_id"] for receipt in receipts], ["first", "second"])
        self.assertCountEqual([receipt["result"] for receipt in receipts], ["applied", "duplicate"])
        winner = next(receipt["entry_id"] for receipt in receipts if receipt["result"] == "applied")
        self.assertEqual(
            self.receipt(self.invoke(delivery("after-restart"))),
            {"result": "duplicate", "entry_id": "after-restart"},
        )
        self.assertEqual(self.counts(), (1, 1))
        with closing(sqlite3.connect(self.db)) as db:
            self.assertEqual(db.execute("SELECT entry_id FROM effects").fetchall(), [(winner,)])

    def test_failure_after_writes_rolls_back_both_and_can_retry(self):
        detail = delivery("retryable")
        failed = self.invoke(detail, fail=True)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("simulated failure before commit", failed.stderr)
        self.assertEqual(failed.stdout, "")
        self.assertEqual(self.counts(), (0, 0))
        self.assertEqual(self.receipt(self.invoke(detail))["result"], "applied")
        self.assertEqual(self.receipt(self.invoke(detail))["result"], "duplicate")
        self.assertEqual(self.counts(), (1, 1))

    def test_consumer_action_and_key_are_independent(self):
        for consumer, action, key in [
            ("orders", "record", OPERATION_KEY),
            ("accounting", "record", OPERATION_KEY),
            ("orders", "notify", OPERATION_KEY),
            ("orders", "record", "order-43"),
        ]:
            with self.subTest(consumer=consumer, action=action, key=key):
                initial = self.invoke(delivery("initial", key), consumer=consumer, action=action)
                retry = self.invoke(delivery("retry", key), consumer=consumer, action=action)
                self.assertEqual(self.receipt(initial)["result"], "applied")
                self.assertEqual(self.receipt(retry)["result"], "duplicate")
        self.assertEqual(self.counts(), (4, 4))

    def test_missing_or_null_key_does_not_dedup_even_with_payload_key(self):
        detail = delivery("same-entry", key=None)
        detail["payload"]["payload_json"]["operationKey"] = "untrusted-key"
        detail["payload"]["payload_json"]["operation_key"] = "untrusted-key"
        self.assertEqual(self.receipt(self.invoke(detail))["result"], "applied")
        del detail["metadata"]["operation_key"]
        self.assertEqual(self.receipt(self.invoke(detail))["result"], "applied")
        self.assertEqual(self.counts(), (0, 2))
        with closing(sqlite3.connect(self.db)) as db:
            self.assertEqual(
                db.execute("SELECT operation_key FROM effects").fetchall(), [(None,), (None,)]
            )

    def test_unverified_or_unmapped_keys_cannot_claim_or_apply(self):
        detail = delivery("untrusted")
        detail["metadata"]["verified"] = True  # Not an attestation from the local caller.
        unverified = self.invoke(detail, verified=False)
        self.assertNotEqual(unverified.returncode, 0)
        self.assertIn("--verified-inbox-input is required", unverified.stderr)
        self.assertEqual(unverified.stdout, "")
        for field, value, message in [
            ("owner_agent_id", "foreign", "configured owner"),
            ("binding_id", "foreign", "trusted binding generation"),
            ("binding_generation", 2, "trusted binding generation"),
            ("binding_generation", True, "trusted binding generation"),
            ("operation_key", "", "must be a nonblank string"),
        ]:
            with self.subTest(field=field, value=value):
                detail = delivery("untrusted")
                detail["metadata"][field] = value
                rejected = self.invoke(detail)
                self.assertNotEqual(rejected.returncode, 0)
                self.assertIn(message, rejected.stderr)
                self.assertEqual(rejected.stdout, "")
        self.assertFalse(self.db.exists())
        self.assertEqual(self.receipt(self.invoke(delivery("trusted")))["result"], "applied")
        self.assertEqual(self.counts(), (1, 1))


if __name__ == "__main__":
    unittest.main()
