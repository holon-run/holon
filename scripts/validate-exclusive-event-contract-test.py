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

    def test_match_all_does_not_bypass_grant_descriptor_or_receive_filter(self) -> None:
        sub = {
            "bindingId": "b1",
            "bindingGeneration": 1,
            "snapshotBindingGeneration": 1,
            "ownerAgentId": "agent_a",
            "eventName": "feishu.chat.messages",
            "deliveryMode": "poll",
            "status": "active",
            "agentAlive": True,
            "hasGrant": False,
            "route": {"schemaVersion": 1, "mode": "match_all"},
        }
        ev = {
            "sourceEventId": "feishu:event:ev_1",
            "eventType": "im.message.receive_v1",
            "eligibleDescriptors": ["feishu.chat.messages"],
            "timestamp": "2026-12-16T09:00:00Z",
            "routingKeys": {"chat_id": ["oc_alpha"]},
            "inboxHints": {"groupKey": "chat:oc_alpha"},
            "payload": {},
        }
        self.assertFalse(VALIDATOR["subscription_matches_event"](sub, ev))

        sub["hasGrant"] = True
        ev["eligibleDescriptors"] = ["feishu.mentions"]
        self.assertFalse(VALIDATOR["subscription_matches_event"](sub, ev))

        ev["eligibleDescriptors"] = ["feishu.chat.messages"]
        sub["filters"] = {"receive": {"exclude": {"group_key": ["chat:oc_alpha"]}}}
        self.assertFalse(VALIDATOR["subscription_matches_event"](sub, ev))

    def test_rejects_replayable_true_gap_and_invalid_schema_bool(self) -> None:
        err_cls = VALIDATOR["ContractError"]
        with self.assertRaises(err_cls) as ctx:
            VALIDATOR["validate_gap"](
                {
                    "kind": "live_disconnect",
                    "replayable": True,
                    "reason": "disconnect",
                    "sinceCursor": None,
                    "observedAt": "2026-12-16T09:00:00Z",
                }
            )
        self.assertEqual(ctx.exception.code, "invalid_gap")

        with self.assertRaises(err_cls) as ctx2:
            VALIDATOR["validate_rpc_error"](
                {
                    "code": -32000,
                    "message": "conflict",
                    "data": {
                        "schemaVersion": True,
                        "code": "GET_UPDATES_CONFLICT",
                        "scope": "host",
                        "retryable": True,
                    },
                }
            )
        self.assertEqual(ctx2.exception.code, "invalid_error")

    def test_rejects_match_all_with_null_any_of_and_trailing_newline_key(self) -> None:
        err_cls = VALIDATOR["ContractError"]
        with self.assertRaises(err_cls):
            VALIDATOR["validate_route_predicate"]({"schemaVersion": 1, "mode": "match_all", "anyOf": None})
        with self.assertRaises(err_cls):
            VALIDATOR["validate_route_predicate"](
                {
                    "schemaVersion": 1,
                    "mode": "filtered",
                    "anyOf": [{"allOf": [{"key": "chat_id\n", "op": "eq", "values": ["1"]}]}],
                }
            )

    def test_rejects_missing_timestamp_and_invalid_business_keys(self) -> None:
        err_cls = VALIDATOR["ContractError"]
        with self.assertRaises(err_cls) as ctx:
            VALIDATOR["validate_collected_event"](
                {
                    "sourceEventId": "feishu:event:ev_1",
                    "eventType": "im.message.receive_v1",
                    "eligibleDescriptors": ["feishu.chat.messages"],
                    "routingKeys": {"chat_id": ["oc_1"]},
                    "payload": {},
                }
            )
        self.assertEqual(ctx.exception.code, "invalid_event_envelope")

        with self.assertRaises(err_cls) as ctx2:
            VALIDATOR["validate_collected_event"](
                {
                    "sourceEventId": "feishu:event:ev_2",
                    "eventType": "im.message.receive_v1",
                    "eligibleDescriptors": ["feishu.chat.messages"],
                    "timestamp": "2026-12-16T09:00:00Z",
                    "routingKeys": {"chat_id": ["oc_1"]},
                    "entityKey": "v1:feishu:open.feishu.cn:oc_1:message:om_2",
                    "operationKey": "v1:feishu:open.feishu.cn:oc_1:message:om_other:created:1",
                    "payload": {},
                }
            )
        self.assertEqual(ctx2.exception.code, "invalid_business_key")

    def test_stream_sim_catches_invalid_event_structurally_and_quarantines_conflict(self) -> None:
        sim = VALIDATOR["StreamSimState"](
            stream_key="stream:v1:telegram-mcp:api.telegram.org:telegram_bot:1:updates",
            recovery="offset",
            max_pending_deliveries=4,
            stream_generation=1,
            subscriptions={
                "s1": {
                    "bindingId": "s1",
                    "bindingGeneration": 1,
                    "ownerAgentId": "a1",
                    "eventName": "telegram.bot.updates",
                    "status": "active",
                    "agentAlive": True,
                    "hasGrant": True,
                    "route": {"schemaVersion": 1, "mode": "match_all"},
                }
            },
        )
        # Invalid gap inside collect_batch returns structured rejection rather than raising
        outcome, err, _ = sim.apply_collect_batch(
            1,
            {
                "schemaVersion": 1,
                "streamId": "updates",
                "events": [],
                "cursor": "c1",
                "gap": {
                    "kind": "live_disconnect",
                    "replayable": True,
                    "reason": "bad",
                    "sinceCursor": None,
                    "observedAt": "2026-12-16T09:00:00Z",
                },
            },
        )
        self.assertEqual((outcome, err), ("reject", "invalid_gap"))

        # Conflicting payload across batches sets conflict_quarantined without overwriting original dedup
        ev_orig = {
            "sourceEventId": "telegram:1:100",
            "eventType": "message",
            "eligibleDescriptors": ["telegram.bot.updates"],
            "timestamp": "2026-12-16T09:00:00Z",
            "routingKeys": {"chat_id": ["-1"]},
            "payload": {"text": "v1"},
        }
        ev_conflict = dict(ev_orig, payload={"text": "v2"})
        out1, _, matched1 = sim.apply_collect_batch(1, {"schemaVersion": 1, "events": [ev_orig], "cursor": "c1"})
        self.assertEqual(out1, "committed")
        self.assertEqual(matched1["telegram:1:100"], ["s1"])
        orig_digest = sim.dedup["telegram:1:100"]

        out2, _, matched2 = sim.apply_collect_batch(1, {"schemaVersion": 1, "events": [ev_conflict], "cursor": "c2"})
        self.assertEqual(out2, "committed")
        self.assertEqual(matched2["telegram:1:100"], [])
        self.assertIn("telegram:1:100", sim.quarantined)
        self.assertEqual(sim.dedup["telegram:1:100"], orig_digest)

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
            "timestamp": "2026-12-16T09:00:00Z",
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

    def test_accepts_rfc3339_fractional_seconds_on_python_39(self) -> None:
        for ts in (
            "2026-12-16T09:00:00Z",
            "2026-12-16T09:00:00.1Z",
            "2026-12-16T09:00:00.12Z",
            "2026-12-16T09:00:00.12345Z",
            "2026-12-16T09:00:00.123456789Z",
        ):
            VALIDATOR["validate_rfc3339_utc"](ts, "timestamp", "invalid_event_envelope")

    def test_rejects_host_private_fields_in_resolve_scope_and_arguments(self) -> None:
        err_cls = VALIDATOR["ContractError"]
        for bad_req in (
            {
                "schemaVersion": 1,
                "name": "feishu.chat.messages",
                "arguments": {},
                "installationScope": {"ownerAgentId": "a"},
            },
            {
                "schemaVersion": 1,
                "name": "feishu.chat.messages",
                "arguments": {},
                "installationScope": {"binding_id": "b"},
            },
            {
                "schemaVersion": 1,
                "name": "feishu.chat.messages",
                "arguments": {"nested": {"connector_id": "x"}},
                "installationScope": {},
            },
        ):
            with self.assertRaises(err_cls) as ctx:
                VALIDATOR["validate_resolve_request"](bad_req)
            self.assertEqual(ctx.exception.code, "invalid_resolve_request")

    def test_structured_grant_enforces_connector_id_match(self) -> None:
        sub = {
            "bindingId": "b_conn",
            "bindingGeneration": 1,
            "ownerAgentId": "agent_a",
            "connectorId": "feishu-main",
            "eventName": "feishu.chat.messages",
            "deliveryMode": "poll",
            "status": "active",
            "agentAlive": True,
            "grant": {
                "installationEnabled": True,
                "connectorId": "feishu-other",
                "allowedEvents": ["feishu.chat.messages"],
                "allowedDeliveryModes": ["poll"],
            },
            "route": {"schemaVersion": 1, "mode": "match_all"},
        }
        ev = {
            "sourceEventId": "feishu:event:ev_conn",
            "eventType": "im.message.receive_v1",
            "eligibleDescriptors": ["feishu.chat.messages"],
            "timestamp": "2026-12-16T09:00:00.1Z",
            "routingKeys": {"chat_id": ["oc_alpha"]},
            "payload": {},
        }
        self.assertFalse(VALIDATOR["subscription_matches_event"](sub, ev))
        sub["grant"]["connectorId"] = "feishu-main"
        self.assertTrue(VALIDATOR["subscription_matches_event"](sub, ev))


if __name__ == "__main__":
    unittest.main()
