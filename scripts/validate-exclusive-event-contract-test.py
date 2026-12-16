#!/usr/bin/env python3
"""Regression tests for scripts/validate-exclusive-event-contract.py."""

from __future__ import annotations

import json
import runpy
import shutil
import tempfile
import unittest
from pathlib import Path


HERE = Path(__file__).resolve().parent
REPO = HERE.parent
FIXTURES = REPO / "tests" / "fixtures" / "exclusive-event-sources"
VALIDATOR = runpy.run_path(str(HERE / "validate-exclusive-event-contract.py"))


class ExclusiveEventContractValidatorTests(unittest.TestCase):
    def copy_fixtures(self) -> Path:
        tmp = Path(tempfile.mkdtemp(prefix="exclusive-event-contract-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        dst = tmp / "exclusive-event-sources"
        shutil.copytree(FIXTURES, dst)
        return dst

    def test_checked_in_vectors_pass(self) -> None:
        errors, stats = VALIDATOR["validate_fixture_dir"](FIXTURES)
        self.assertEqual(errors, [])
        self.assertGreaterEqual(stats["coverageCategories"], 12)

    def test_rejects_credential_material_in_fixture(self) -> None:
        dst = self.copy_fixtures()
        path = dst / "declarations.json"
        doc = json.loads(path.read_text(encoding="utf-8"))
        doc["cases"][0]["descriptor"]["botToken"] = "123456789:ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefg"
        path.write_text(json.dumps(doc), encoding="utf-8")

        errors, _ = VALIDATOR["validate_fixture_dir"](dst)
        self.assertTrue(any("forbidden_credential" in e for e in errors), errors)

    def test_missing_field_is_fail_closed_even_for_not_in(self) -> None:
        pred = {
            "schemaVersion": 1,
            "mode": "filtered",
            "anyOf": [
                {"allOf": [{"key": "chat_id", "op": "not_in", "values": ["oc_muted"]}]}
            ],
        }
        self.assertFalse(VALIDATOR["eval_route_predicate"](pred, {}))
        self.assertFalse(VALIDATOR["eval_route_predicate"](pred, {"chat_id": []}))
        self.assertTrue(VALIDATOR["eval_route_predicate"](pred, {"chat_id": ["oc_allowed"]}))
        self.assertFalse(VALIDATOR["eval_route_predicate"](pred, {"chat_id": ["oc_allowed", "oc_muted"]}))

    def test_match_all_does_not_bypass_grant_or_descriptor_eligibility(self) -> None:
        sub = {
            "bindingId": "b1",
            "bindingGeneration": 1,
            "ownerAgentId": "agent_a",
            "eventName": "feishu.chat.messages",
            "status": "active",
            "agentAlive": True,
            "hasGrant": False,
            "route": {"schemaVersion": 1, "mode": "match_all"},
        }
        ev = {
            "sourceEventId": "feishu:event:ev_1",
            "eventType": "im.message.receive_v1",
            "eligibleDescriptors": ["feishu.chat.messages"],
            "routingKeys": {"chat_id": ["oc_alpha"]},
            "payload": {},
        }
        self.assertFalse(VALIDATOR["subscription_matches_event"](sub, ev))

        sub["hasGrant"] = True
        ev["eligibleDescriptors"] = ["feishu.mentions"]
        self.assertFalse(VALIDATOR["subscription_matches_event"](sub, ev))

    def test_rejects_missing_required_coverage_category(self) -> None:
        dst = self.copy_fixtures()
        path = dst / "github-control-vectors.json"
        doc = json.loads(path.read_text(encoding="utf-8"))
        for case in doc["cases"]:
            case["coverage"] = []
        path.write_text(json.dumps(doc), encoding="utf-8")

        decl_path = dst / "declarations.json"
        decl_doc = json.loads(decl_path.read_text(encoding="utf-8"))
        for case in decl_doc["cases"]:
            case["coverage"] = [c for c in case.get("coverage", []) if c != "github_replayable_control"]
        decl_path.write_text(json.dumps(decl_doc), encoding="utf-8")

        errors, _ = VALIDATOR["validate_fixture_dir"](dst)
        self.assertTrue(any("missing required coverage categories" in e for e in errors), errors)

    def test_rejects_broken_expected_cursor_in_telegram_scenario(self) -> None:
        dst = self.copy_fixtures()
        path = dst / "telegram-offset-scenarios.json"
        doc = json.loads(path.read_text(encoding="utf-8"))
        # Pretending crash before Tx #1 advanced the cursor MUST fail validation
        doc["steps"][0]["expectedCommittedCursor"] = "tg_v1_offset_9001"
        path.write_text(json.dumps(doc), encoding="utf-8")

        errors, _ = VALIDATOR["validate_fixture_dir"](dst)
        self.assertTrue(any("expectedCommittedCursor" in e for e in errors), errors)

    def test_rejects_unknown_meta_misrecognized_as_exclusive(self) -> None:
        descriptor = {
            "name": "github.repo.events",
            "_meta": {"com.example.custom": {"mode": "exclusive_single_consumer", "schemaVersion": 1}},
        }
        path, recovery = VALIDATOR["validate_consumption_declaration"](
            descriptor, known_exclusive_source=False
        )
        self.assertEqual(path, "replayable_existing_path")
        self.assertIsNone(recovery)

    def test_projection_never_leaks_routing_keys_or_peer_hints(self) -> None:
        ev = {
            "sourceEventId": "feishu:event:ev_999",
            "eventType": "im.message.receive_v1",
            "eligibleDescriptors": ["feishu.chat.messages", "feishu.mentions"],
            "routingKeys": {"chat_id": ["oc_alpha"], "mention_open_id": ["ou_bot"]},
            "payload": {"chatId": "oc_alpha", "messageId": "om_999"},
            "inboxHints": {"wakeClass": "windowed"},
            "descriptorHints": {"feishu.mentions": {"wakeClass": "immediate"}},
        }
        sub = {
            "bindingId": "sub_a",
            "bindingGeneration": 1,
            "ownerAgentId": "agent_a",
            "eventName": "feishu.mentions",
        }
        vis = VALIDATOR["project_visible_entry"](sub, ev)
        self.assertEqual(vis["wakeClass"], "immediate")
        self.assertEqual(vis["authorityClass"], "integration_signal")
        self.assertNotIn("routingKeys", vis)
        self.assertNotIn("eligibleDescriptors", vis)
        self.assertNotIn("descriptorHints", vis)


if __name__ == "__main__":
    unittest.main()
