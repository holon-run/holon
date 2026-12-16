#!/usr/bin/env python3
"""Offline validator for Exclusive Event Source Contract v1 test vectors.

Validates the machine-readable, credential-free fixtures under
``tests/fixtures/exclusive-event-sources/`` using Python 3.11+ stdlib only
(no Rust build, no network access, no credentials):

- Credential-free guard across every fixture JSON file
- ``events/list`` versioned consumption declarations and unknown ``_meta`` safety
- ``events/resolve`` identity checks, deterministic ``exclusive_host_key`` /
  ``stream_key`` derivation, alias sharing, distinct-source isolation,
  cross-descriptor stream sharing, and intake-scope conflict rejection
- Bounded generic ``RoutePredicate`` validation and evaluation (multi-value,
  AND/OR, missing-field fail-closed, explicit ``match_all``, authorization
  intersection, forbidden target-agent fields)
- Stateful simulation of Telegram ``offset`` (commit-before-confirm, crash
  recovery, cursor edge cases, zero-match dedup, quota isolation, stale
  stream/binding generation fencing, 409 conflict, retention gap, backpressure)
  and Feishu ``live_only`` (cross-descriptor fan-out, non-replayable gaps,
  staging overflow, pause/remove/host-stop lifecycle)
- Ordinary replayable GitHub control vectors
- Coverage check ensuring every required category in ``manifest.json`` is exercised
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import quote


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_FIXTURE_DIR = ROOT / "tests" / "fixtures" / "exclusive-event-sources"

CONTRACT_VERSION = 1
CONSUMPTION_META_KEY = "io.holon.consumption"
CONSUMPTION_KEYS = {"schemaVersion", "mode", "recovery"}
EXCLUSIVE_RECOVERY_MODES = {"offset", "live_only"}
REPLAYABLE_RECOVERY_MODES = {"cursor_replay"}
ROUTE_MODES = {"filtered", "match_all"}
ROUTE_OPS = {"eq", "in", "not_in"}
ALLOWED_GAP_KINDS = {
    "upstream_retention_exceeded",
    "live_disconnect",
    "buffer_overflow",
    "process_restart",
    "cursor_expired",
    "host_backpressure_overflow",
}
ALLOWED_ERROR_CODES = {
    "GET_UPDATES_CONFLICT",
    "AUTHENTICATION_FAILED",
    "PERMISSION_DENIED",
    "INVALID_ARGUMENTS",
    "INVALID_CURSOR",
    "CURSOR_EXPIRED",
    "UNSUPPORTED_CONTRACT_VERSION",
    "IDENTITY_UNAVAILABLE",
    "UPSTREAM_UNAVAILABLE",
    "RATE_LIMITED",
}
ALLOWED_ERROR_SCOPES = {"host", "stream", "subscription", "protocol"}
FORBIDDEN_TARGET_FIELDS = {
    "ownerAgentId",
    "targetAgentId",
    "targetAgents",
    "bindingId",
    "bindingIds",
    "authorityClass",
}
FORBIDDEN_CREDENTIAL_KEY_RE = re.compile(
    r"(?i)(token|secret|password|passwd|api_?key|authorization|bearer|cookie|private_?key|app_?secret)"
)
FORBIDDEN_CREDENTIAL_VALUE_RE = re.compile(
    r"(?:ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9]{20,}|Bearer\s+[A-Za-z0-9._-]{16,}|[0-9]{8,11}:[A-Za-z0-9_-]{30,})"
)
KEY_SEGMENT_RE = re.compile(r"^[a-z][a-z0-9_.-]{0,63}$")
SAFE_IDENTITY_RE = re.compile(r"^[^\s@?#]{1,128}$")

MAX_BRANCHES = 16
MAX_TERMS_PER_BRANCH = 16
MAX_TOTAL_TERMS = 64
MAX_VALUES_PER_TERM = 128
MAX_VALUE_BYTES = 256
MAX_ROUTING_KEYS = 32
MAX_SOURCE_EVENT_ID_BYTES = 256


class ContractError(ValueError):
    """Structured contract validation failure with stable error code."""

    def __init__(self, code: str, detail: str) -> None:
        super().__init__(f"{code}: {detail}")
        self.code = code
        self.detail = detail


def encode_key_segment(raw: str) -> str:
    """RFC 3986 percent-encoding with uppercase hex, matching Holon key rules."""
    return quote(raw.encode("utf-8"), safe="ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")


def scan_no_credentials(obj: Any, path: str = "$") -> list[str]:
    """Return errors if any credential-like key name or secret pattern appears."""
    errors: list[str] = []
    if isinstance(obj, dict):
        for k, v in obj.items():
            child = f"{path}.{k}"
            if FORBIDDEN_CREDENTIAL_KEY_RE.search(k):
                errors.append(f"forbidden_credential_field at {child}")
            errors.extend(scan_no_credentials(v, child))
    elif isinstance(obj, list):
        for idx, item in enumerate(obj):
            errors.extend(scan_no_credentials(item, f"{path}[{idx}]"))
    elif isinstance(obj, str):
        if FORBIDDEN_CREDENTIAL_VALUE_RE.search(obj):
            errors.append(f"forbidden_credential_value at {path}")
    return errors


def validate_consumption_declaration(
    descriptor: dict[str, Any],
    *,
    known_exclusive_source: bool,
) -> tuple[str, str | None]:
    """Validate an EventDescriptor's consumption declaration.

    Returns ``(path, recovery)`` where ``path`` is
    ``"exclusive_single_consumer"`` or ``"replayable_existing_path"``.
    Raises ``ContractError`` on invalid or missing exclusive declarations.
    """
    if not isinstance(descriptor, dict) or not isinstance(descriptor.get("name"), str) or not descriptor["name"]:
        raise ContractError("invalid_consumption_declaration", "descriptor.name must be a non-empty string")

    meta = descriptor.get("_meta")
    if meta is not None and not isinstance(meta, dict):
        raise ContractError("invalid_consumption_declaration", "descriptor._meta must be an object when present")

    decl = meta.get(CONSUMPTION_META_KEY) if isinstance(meta, dict) else None
    if decl is None:
        if known_exclusive_source:
            raise ContractError(
                "missing_consumption_declaration",
                f"known exclusive source descriptor '{descriptor['name']}' must declare _meta['{CONSUMPTION_META_KEY}']",
            )
        return ("replayable_existing_path", None)

    if not isinstance(decl, dict):
        raise ContractError("invalid_consumption_declaration", "consumption declaration must be a JSON object")

    unknown_keys = set(decl.keys()) - CONSUMPTION_KEYS
    if unknown_keys:
        raise ContractError(
            "invalid_consumption_declaration",
            f"unknown keys in consumption declaration: {sorted(unknown_keys)}",
        )

    version = decl.get("schemaVersion")
    if not isinstance(version, int) or isinstance(version, bool):
        raise ContractError("invalid_consumption_declaration", "schemaVersion must be an integer")
    if version != CONTRACT_VERSION:
        raise ContractError(
            "unsupported_contract_version",
            f"unsupported schemaVersion={version}; expected {CONTRACT_VERSION}",
        )

    mode = decl.get("mode")
    recovery = decl.get("recovery")
    if mode == "exclusive_single_consumer":
        if recovery not in EXCLUSIVE_RECOVERY_MODES:
            raise ContractError(
                "invalid_consumption_declaration",
                f"exclusive_single_consumer requires recovery in {sorted(EXCLUSIVE_RECOVERY_MODES)}, got {recovery!r}",
            )
        return ("exclusive_single_consumer", recovery)
    if mode == "replayable":
        if known_exclusive_source:
            raise ContractError(
                "invalid_consumption_declaration",
                "known exclusive source cannot declare replayable mode",
            )
        if recovery is not None and recovery not in REPLAYABLE_RECOVERY_MODES:
            raise ContractError(
                "invalid_consumption_declaration",
                f"invalid replayable recovery={recovery!r}",
            )
        return ("replayable_existing_path", recovery)

    raise ContractError("invalid_consumption_declaration", f"unknown consumption mode={mode!r}")


def validate_route_predicate(pred: Any) -> None:
    """Validate bounded DNF RoutePredicate contract."""
    if not isinstance(pred, dict):
        raise ContractError("invalid_route_predicate", "predicate must be a JSON object")

    allowed_top = {"schemaVersion", "mode", "anyOf"}
    if not set(pred.keys()).issubset(allowed_top):
        extra = sorted(set(pred.keys()) - allowed_top)
        raise ContractError("invalid_route_predicate", f"unexpected predicate keys: {extra}")

    if pred.get("schemaVersion") != CONTRACT_VERSION or isinstance(pred.get("schemaVersion"), bool):
        raise ContractError("invalid_route_predicate", "predicate.schemaVersion must be 1")

    mode = pred.get("mode")
    if mode not in ROUTE_MODES:
        raise ContractError("invalid_route_predicate", f"invalid predicate.mode={mode!r}")

    if mode == "match_all":
        if "anyOf" in pred and pred["anyOf"] is not None:
            raise ContractError("invalid_route_predicate", "match_all must not specify anyOf")
        return

    any_of = pred.get("anyOf")
    if not isinstance(any_of, list) or not (1 <= len(any_of) <= MAX_BRANCHES):
        raise ContractError(
            "invalid_route_predicate",
            f"filtered predicate requires 1..={MAX_BRANCHES} anyOf branches",
        )

    total_terms = 0
    for b_idx, branch in enumerate(any_of):
        if not isinstance(branch, dict) or set(branch.keys()) != {"allOf"}:
            raise ContractError("invalid_route_predicate", f"anyOf[{b_idx}] must have exact key 'allOf'")
        all_of = branch["allOf"]
        if not isinstance(all_of, list) or not (1 <= len(all_of) <= MAX_TERMS_PER_BRANCH):
            raise ContractError(
                "invalid_route_predicate",
                f"anyOf[{b_idx}].allOf must have 1..={MAX_TERMS_PER_BRANCH} terms",
            )
        for t_idx, term in enumerate(all_of):
            total_terms += 1
            if total_terms > MAX_TOTAL_TERMS:
                raise ContractError(
                    "invalid_route_predicate",
                    f"predicate exceeds max total terms ({MAX_TOTAL_TERMS})",
                )
            if not isinstance(term, dict) or set(term.keys()) != {"key", "op", "values"}:
                raise ContractError(
                    "invalid_route_predicate",
                    f"anyOf[{b_idx}].allOf[{t_idx}] must have exact keys key/op/values",
                )
            key = term["key"]
            op = term["op"]
            values = term["values"]
            if not isinstance(key, str) or not KEY_SEGMENT_RE.match(key):
                raise ContractError("invalid_route_predicate", f"invalid routing key {key!r}")
            if op not in ROUTE_OPS:
                raise ContractError("invalid_route_predicate", f"invalid operator {op!r}")
            if not isinstance(values, list) or not (1 <= len(values) <= MAX_VALUES_PER_TERM):
                raise ContractError("invalid_route_predicate", f"term values must have 1..={MAX_VALUES_PER_TERM} items")
            if op == "eq" and len(values) != 1:
                raise ContractError("invalid_route_predicate", "operator 'eq' requires exactly 1 value")
            for v in values:
                if not isinstance(v, str) or not (1 <= len(v.encode("utf-8")) <= MAX_VALUE_BYTES):
                    raise ContractError("invalid_route_predicate", "term values must be non-empty UTF-8 strings <= 256 bytes")


def eval_route_predicate(pred: dict[str, Any], routing_keys: dict[str, list[str]]) -> bool:
    """Evaluate a validated RoutePredicate against event routingKeys (fail-closed on missing keys)."""
    validate_route_predicate(pred)
    if pred["mode"] == "match_all":
        return True

    for branch in pred["anyOf"]:
        branch_ok = True
        for term in branch["allOf"]:
            ev_vals = routing_keys.get(term["key"])
            if not ev_vals:
                # Missing or empty key ALWAYS evaluates false (including not_in).
                branch_ok = False
                break
            ev_set = set(ev_vals)
            target_set = set(term["values"])
            op = term["op"]
            if op == "eq":
                ok = term["values"][0] in ev_set
            elif op == "in":
                ok = bool(ev_set & target_set)
            elif op == "not_in":
                ok = not bool(ev_set & target_set)
            else:
                raise ContractError("invalid_route_predicate", f"unknown op {op!r}")
            if not ok:
                branch_ok = False
                break
        if branch_ok:
            return True
    return False


def validate_collected_event(event: Any) -> None:
    """Validate a CollectedEvent wire envelope."""
    if not isinstance(event, dict):
        raise ContractError("invalid_event_envelope", "event must be a JSON object")

    for forbidden in FORBIDDEN_TARGET_FIELDS:
        if forbidden in event:
            raise ContractError(
                "forbidden_target_field",
                f"collected event must not contain '{forbidden}'",
            )

    source_event_id = event.get("sourceEventId")
    if (
        not isinstance(source_event_id, str)
        or not source_event_id
        or len(source_event_id.encode("utf-8")) > MAX_SOURCE_EVENT_ID_BYTES
    ):
        raise ContractError("missing_source_event_id", "sourceEventId must be a non-empty string <= 256 bytes")

    event_type = event.get("eventType")
    if not isinstance(event_type, str) or not event_type or len(event_type.encode("utf-8")) > 128:
        raise ContractError("invalid_event_envelope", "eventType must be a non-empty string <= 128 bytes")

    eligible = event.get("eligibleDescriptors")
    if not isinstance(eligible, list) or not eligible or not all(isinstance(d, str) and d for d in eligible):
        raise ContractError("invalid_event_envelope", "eligibleDescriptors must be a non-empty list of strings")

    routing_keys = event.get("routingKeys")
    if not isinstance(routing_keys, dict) or len(routing_keys) > MAX_ROUTING_KEYS:
        raise ContractError("invalid_event_envelope", f"routingKeys must be an object with <= {MAX_ROUTING_KEYS} keys")
    for k, vals in routing_keys.items():
        if not isinstance(k, str) or not KEY_SEGMENT_RE.match(k):
            raise ContractError("invalid_event_envelope", f"invalid routingKeys key {k!r}")
        if not isinstance(vals, list) or len(vals) > MAX_VALUES_PER_TERM:
            raise ContractError("invalid_event_envelope", f"routingKeys['{k}'] must be a list of <= {MAX_VALUES_PER_TERM} strings")
        for v in vals:
            if not isinstance(v, str) or not (1 <= len(v.encode("utf-8")) <= MAX_VALUE_BYTES):
                raise ContractError("invalid_event_envelope", f"routingKeys['{k}'] values must be 1..={MAX_VALUE_BYTES} UTF-8 bytes")

    if "payload" not in event:
        raise ContractError("invalid_event_envelope", "event must include payload")


def derive_keys_from_resolve(trusted_provider_id: str, resolve_resp: dict[str, Any]) -> tuple[str, str, str, str]:
    """Validate events/resolve response and return (exclusive_host_key, stream_key, recovery, intake_scope_digest)."""
    if not isinstance(trusted_provider_id, str) or not SAFE_IDENTITY_RE.match(trusted_provider_id):
        raise ContractError("invalid_verified_identity", "trustedProviderId must be non-empty and safe")
    if not isinstance(resolve_resp, dict) or resolve_resp.get("schemaVersion") != CONTRACT_VERSION:
        raise ContractError("unsupported_contract_version", "resolve response schemaVersion must be 1")

    consumption = resolve_resp.get("consumption")
    if not isinstance(consumption, dict):
        raise ContractError("invalid_consumption_declaration", "resolve.consumption must be an object")
    if consumption.get("mode") != "exclusive_single_consumer":
        raise ContractError("invalid_consumption_declaration", "resolve.consumption.mode must be exclusive_single_consumer")
    recovery = consumption.get("recovery")
    if recovery not in EXCLUSIVE_RECOVERY_MODES:
        raise ContractError("invalid_consumption_declaration", f"invalid resolve recovery={recovery!r}")

    upstream = resolve_resp.get("verifiedUpstream")
    if not isinstance(upstream, dict):
        raise ContractError("invalid_verified_identity", "verifiedUpstream must be an object")
    env = upstream.get("environment")
    kind = upstream.get("principalKind")
    pid = upstream.get("principalId")
    for field_name, val in (("environment", env), ("principalKind", kind), ("principalId", pid)):
        if not isinstance(val, str) or not SAFE_IDENTITY_RE.match(val):
            raise ContractError("invalid_verified_identity", f"invalid verifiedUpstream.{field_name}={val!r}")

    stream = resolve_resp.get("stream")
    if not isinstance(stream, dict):
        raise ContractError("invalid_verified_identity", "resolve.stream must be an object")
    stream_id = stream.get("streamId")
    digest = stream.get("intakeScopeDigest")
    if not isinstance(stream_id, str) or not SAFE_IDENTITY_RE.match(stream_id):
        raise ContractError("invalid_verified_identity", f"invalid stream.streamId={stream_id!r}")
    if not isinstance(digest, str) or not digest:
        raise ContractError("invalid_verified_identity", "stream.intakeScopeDigest must be non-empty")

    validate_route_predicate(resolve_resp.get("route"))

    segs = [
        encode_key_segment(trusted_provider_id),
        encode_key_segment(env),
        encode_key_segment(kind),
        encode_key_segment(pid),
    ]
    host_key = "host:v1:" + ":".join(segs)
    stream_key = "stream:v1:" + ":".join(segs + [encode_key_segment(stream_id)])
    return (host_key, stream_key, recovery, digest)


def subscription_matches_event(sub: dict[str, Any], event: dict[str, Any]) -> bool:
    """Enforce the 5-condition authorization intersection for one subscription."""
    if sub.get("status") != "active":
        return False
    if not sub.get("agentAlive", True):
        return False
    if not sub.get("hasGrant", False):
        return False
    if sub.get("eventName") not in event["eligibleDescriptors"]:
        return False
    return eval_route_predicate(sub["route"], event["routingKeys"])


def validate_gap(gap: Any) -> None:
    if gap is None:
        return
    if not isinstance(gap, dict):
        raise ContractError("invalid_gap", "gap must be null or object")
    if gap.get("kind") not in ALLOWED_GAP_KINDS:
        raise ContractError("invalid_gap", f"unknown gap.kind={gap.get('kind')!r}")
    if not isinstance(gap.get("replayable"), bool):
        raise ContractError("invalid_gap", "gap.replayable must be boolean")
    if not isinstance(gap.get("reason"), str) or not gap["reason"]:
        raise ContractError("invalid_gap", "gap.reason must be non-empty string")
    if not isinstance(gap.get("observedAt"), str) or not gap["observedAt"]:
        raise ContractError("invalid_gap", "gap.observedAt must be non-empty string")


def validate_rpc_error(err: dict[str, Any]) -> str:
    data = err.get("data")
    if not isinstance(data, dict) or data.get("schemaVersion") != CONTRACT_VERSION:
        raise ContractError("invalid_error", "rpc error data must declare schemaVersion=1")
    code = data.get("code")
    scope = data.get("scope")
    if code not in ALLOWED_ERROR_CODES:
        raise ContractError("invalid_error", f"unrecognized error.data.code={code!r}")
    if scope not in ALLOWED_ERROR_SCOPES:
        raise ContractError("invalid_error", f"unrecognized error.data.scope={scope!r}")
    if not isinstance(data.get("retryable"), bool):
        raise ContractError("invalid_error", "error.data.retryable must be boolean")
    return code


def payload_sha256(payload: Any) -> str:
    canonical = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


@dataclass
class PendingDelivery:
    source_seq: int
    source_event_id: str
    binding_id: str
    binding_generation: int


@dataclass
class StreamSimState:
    """Reference in-memory state machine for Exclusive Stream Tx #1 / Tx #2."""

    stream_key: str
    recovery: str
    max_pending_deliveries: int
    stream_generation: int
    subscriptions: dict[str, dict[str, Any]]
    committed_cursor: str | None = None
    last_committed_seq: int = 0
    dedup: dict[str, str] = field(default_factory=dict)  # source_event_id -> sha256
    stored_payloads: dict[int, Any] = field(default_factory=dict)  # source_seq -> payload
    pending: list[PendingDelivery] = field(default_factory=list)
    delivered: dict[str, list[str]] = field(default_factory=dict)  # binding_id -> [source_event_id]
    gap_detected: bool = False
    last_gap_kind: str | None = None
    last_gap_replayable: bool | None = None

    @property
    def host_active(self) -> bool:
        return any(s.get("status") in {"active", "paused"} for s in self.subscriptions.values())

    def pending_count_for(self, binding_id: str) -> int:
        return sum(1 for p in self.pending if p.binding_id == binding_id)

    def _gc_payloads(self) -> None:
        referenced = {p.source_seq for p in self.pending}
        for seq in list(self.stored_payloads.keys()):
            if seq not in referenced:
                del self.stored_payloads[seq]

    def apply_collect_batch(
        self,
        stream_generation: int,
        result: dict[str, Any],
        *,
        simulate_crash_before_commit: bool = False,
    ) -> tuple[str, str | None, dict[str, list[str]]]:
        """Execute Tx #1 atomically. Returns (outcome, error_code, matched_by_event)."""
        if stream_generation != self.stream_generation:
            return ("reject", "stale_stream_generation", {})

        if "cursor" in result:
            raw_cursor = result["cursor"]
            if raw_cursor is not None and not isinstance(raw_cursor, str):
                return ("reject", "invalid_cursor_type", {})

        validate_gap(result.get("gap"))
        events = result.get("events", [])
        for ev in events:
            validate_collected_event(ev)

        # Evaluate against frozen batch cut-point snapshot
        snapshot = {
            bid: dict(sub)
            for bid, sub in self.subscriptions.items()
            if sub.get("status") == "active"
        }

        staged_dedup: dict[str, str] = {}
        staged_payloads: dict[int, Any] = {}
        staged_pending: list[PendingDelivery] = []
        matched_by_event: dict[str, list[str]] = {}
        next_seq = self.last_committed_seq

        for ev in events:
            eid = ev["sourceEventId"]
            digest = payload_sha256(ev["payload"])
            if eid in self.dedup or eid in staged_dedup:
                matched_by_event[eid] = []
                continue
            next_seq += 1
            staged_dedup[eid] = digest
            matched = [
                bid
                for bid, sub in snapshot.items()
                if subscription_matches_event(sub, ev)
            ]
            matched_by_event[eid] = matched
            if matched:
                staged_payloads[next_seq] = ev["payload"]
                for bid in matched:
                    staged_pending.append(
                        PendingDelivery(
                            source_seq=next_seq,
                            source_event_id=eid,
                            binding_id=bid,
                            binding_generation=snapshot[bid]["bindingGeneration"],
                        )
                    )

        # Check staging capacity bounds BEFORE committing
        if len(self.pending) + len(staged_pending) > self.max_pending_deliveries:
            if self.recovery == "offset":
                # Abort Tx #1; committed_cursor MUST NOT advance!
                return ("backpressure_aborted", "source_backpressure", {})
            # live_only: preserve already committed pending rows, record explicit gap
            self.gap_detected = True
            self.last_gap_kind = "host_backpressure_overflow"
            self.last_gap_replayable = False
            return ("live_only_backpressure_gap", None, matched_by_event)

        if simulate_crash_before_commit:
            return ("aborted_crash_before_commit", None, {})

        # Commit Tx #1 atomically
        self.dedup.update(staged_dedup)
        self.stored_payloads.update(staged_payloads)
        self.pending.extend(staged_pending)
        self.last_committed_seq = next_seq

        # Cursor transition rules
        if "cursor" not in result or result["cursor"] is None:
            self.committed_cursor = None
        elif result["cursor"] == "":
            pass  # explicitly unchanged
        else:
            self.committed_cursor = result["cursor"]

        gap = result.get("gap")
        if gap is not None:
            self.gap_detected = True
            self.last_gap_kind = gap["kind"]
            self.last_gap_replayable = gap["replayable"]
            return ("committed_with_gap", None, matched_by_event)

        return ("committed", None, matched_by_event)

    def drain_targets(self) -> dict[str, list[str]]:
        """Execute Tx #2 per-target ordered drain."""
        newly_delivered: dict[str, list[str]] = {bid: [] for bid in self.subscriptions}
        remaining: list[PendingDelivery] = []
        blocked_bindings: set[str] = set()

        for item in sorted(self.pending, key=lambda p: p.source_seq):
            sub = self.subscriptions.get(item.binding_id)
            if (
                sub is None
                or sub.get("status") in {"revoked", "removed"}
                or not sub.get("agentAlive", True)
                or not sub.get("hasGrant", False)
                or sub.get("bindingGeneration") != item.binding_generation
            ):
                # Invalidate old-gen / deleted / revoked pending delivery (never transfer!)
                continue
            if sub.get("status") == "paused":
                remaining.append(item)
                continue
            if item.binding_id in blocked_bindings or sub.get("quotaFull", False):
                blocked_bindings.add(item.binding_id)
                remaining.append(item)
                continue
            # Deliver in order
            self.delivered.setdefault(item.binding_id, []).append(item.source_event_id)
            newly_delivered.setdefault(item.binding_id, []).append(item.source_event_id)

        self.pending = remaining
        self._gc_payloads()
        return newly_delivered

    def invalidate_binding(self, binding_id: str, old_generation: int | None = None) -> None:
        self.pending = [
            p
            for p in self.pending
            if not (p.binding_id == binding_id and (old_generation is None or p.binding_generation == old_generation))
        ]
        self._gc_payloads()


def load_json(path: Path) -> Any:
    with path.open("r", encoding="utf-8") as fh:
        return json.load(fh)


def validate_declarations(data: dict[str, Any], covered: set[str]) -> list[str]:
    errors: list[str] = []
    for case in data["cases"]:
        covered.update(case.get("coverage", []))
        cid = case["id"]
        try:
            path, recovery = validate_consumption_declaration(
                case["descriptor"],
                known_exclusive_source=case["knownExclusiveSource"],
            )
            if case["expectedOutcome"] != "accept":
                errors.append(f"{cid}: expected reject ({case.get('expectedError')}), got accept ({path})")
                continue
            if path != case["expectedPath"]:
                errors.append(f"{cid}: expectedPath={case['expectedPath']!r}, got {path!r}")
            if recovery != case["expectedRecovery"]:
                errors.append(f"{cid}: expectedRecovery={case['expectedRecovery']!r}, got {recovery!r}")
        except ContractError as exc:
            if case["expectedOutcome"] != "reject":
                errors.append(f"{cid}: expected accept, got {exc}")
            elif exc.code != case["expectedError"]:
                errors.append(f"{cid}: expectedError={case['expectedError']!r}, got {exc.code!r}")
    return errors


def validate_identity_and_leases(data: dict[str, Any], covered: set[str]) -> list[str]:
    errors: list[str] = []
    for case in data["cases"]:
        covered.update(case.get("coverage", []))
        cid = case["id"]
        try:
            left = case["left"]
            l_host, l_stream, l_rec, l_digest = derive_keys_from_resolve(
                left["trustedProviderId"], left["resolveResponse"]
            )
            if "right" not in case:
                if case["expectedOutcome"] != "accept":
                    errors.append(f"{cid}: expected reject ({case.get('expectedError')}), got accept")
                continue

            right = case["right"]
            r_host, r_stream, r_rec, r_digest = derive_keys_from_resolve(
                right["trustedProviderId"], right["resolveResponse"]
            )
            if l_host != r_host:
                relation = "distinct_host"
            elif l_stream == r_stream:
                if l_rec != r_rec or l_digest != r_digest:
                    raise ContractError("source_conflict", "same stream with incompatible recovery or intakeScopeDigest")
                relation = "same_host_same_stream"
            else:
                relation = "same_host_distinct_stream"

            if case["expectedOutcome"] != "accept":
                errors.append(f"{cid}: expected reject ({case.get('expectedError')}), got accept ({relation})")
                continue
            if relation != case["expectedExclusiveKeyRelation"]:
                errors.append(
                    f"{cid}: expectedExclusiveKeyRelation={case['expectedExclusiveKeyRelation']!r}, got {relation!r}"
                )
            if "expectedExclusiveHostKey" in case and l_host != case["expectedExclusiveHostKey"]:
                errors.append(f"{cid}: expected host key {case['expectedExclusiveHostKey']!r}, got {l_host!r}")
            if "expectedStreamKey" in case and l_stream != case["expectedStreamKey"]:
                errors.append(f"{cid}: expected stream key {case['expectedStreamKey']!r}, got {l_stream!r}")
        except ContractError as exc:
            if case["expectedOutcome"] != "reject":
                errors.append(f"{cid}: expected accept, got {exc}")
            elif exc.code != case["expectedError"]:
                errors.append(f"{cid}: expectedError={case['expectedError']!r}, got {exc.code!r}")
    return errors


def project_visible_entry(sub: dict[str, Any], event: dict[str, Any]) -> dict[str, Any]:
    """Project an internal CollectedEvent into an isolated Agent-Visible Entry."""
    validate_collected_event(event)
    hints = dict(event.get("inboxHints") or {})
    desc_hints = (event.get("descriptorHints") or {}).get(sub["eventName"])
    if isinstance(desc_hints, dict):
        hints.update(desc_hints)
    return {
        "ownerAgentId": sub["ownerAgentId"],
        "bindingId": sub["bindingId"],
        "bindingGeneration": sub["bindingGeneration"],
        "externalEventId": event["sourceEventId"],
        "eventName": sub["eventName"],
        "authorityClass": "integration_signal",
        "subject": hints.get("subject"),
        "groupKey": hints.get("groupKey"),
        "summary": hints.get("summary"),
        "wakeClass": hints.get("wakeClass", "immediate"),
        "payload": event["payload"],
    }


def validate_routing_and_auth(data: dict[str, Any], covered: set[str]) -> list[str]:
    errors: list[str] = []
    for case in data["matchingCases"]:
        covered.update(case.get("coverage", []))
        cid = case["id"]
        subs = case["subscriptions"]
        for sub in subs:
            validate_route_predicate(sub["route"])
        for ev in case["events"]:
            validate_collected_event(ev)
            matched = [s["bindingId"] for s in subs if subscription_matches_event(s, ev)]
            if matched != ev["expectedMatchedBindings"]:
                errors.append(
                    f"{cid}/{ev['sourceEventId']}: expected matched {ev['expectedMatchedBindings']}, got {matched}"
                )

    for case in data["invalidPredicateCases"]:
        covered.update(case.get("coverage", []))
        cid = case["id"]
        try:
            validate_route_predicate(case["predicate"])
            errors.append(f"{cid}: invalid predicate unexpectedly accepted")
        except ContractError as exc:
            if exc.code != case["expectedError"]:
                errors.append(f"{cid}: expected {case['expectedError']!r}, got {exc.code!r}")

    for case in data["invalidEnvelopeCases"]:
        covered.update(case.get("coverage", []))
        cid = case["id"]
        try:
            validate_collected_event(case["event"])
            errors.append(f"{cid}: invalid event envelope unexpectedly accepted")
        except ContractError as exc:
            if exc.code != case["expectedError"]:
                errors.append(f"{cid}: expected {case['expectedError']!r}, got {exc.code!r}")

    for case in data.get("projectionIsolationCases", []):
        covered.update(case.get("coverage", []))
        cid = case["id"]
        forbidden_keys = set(case.get("forbiddenVisibleKeys", []))
        event = case["event"]
        for sub in case["matchedSubscriptions"]:
            projected = project_visible_entry(sub, event)
            leaked = sorted(forbidden_keys & set(projected.keys()))
            if leaked:
                errors.append(f"{cid}/{sub['bindingId']}: leaked internal keys {leaked}")
            expected = case["expectedVisibleByBinding"][sub["bindingId"]]
            for k, exp_v in expected.items():
                if projected.get(k) != exp_v:
                    errors.append(f"{cid}/{sub['bindingId']}.{k}: expected {exp_v!r}, got {projected.get(k)!r}")
            # Ensure no peer binding id or stream cursor appears in the serialized visible entry
            serialized = json.dumps(projected, sort_keys=True)
            if case.get("streamCursor") and case["streamCursor"] in serialized:
                errors.append(f"{cid}/{sub['bindingId']}: leaked streamCursor into visible entry")
            for peer in case["matchedSubscriptions"]:
                if peer["bindingId"] != sub["bindingId"] and peer["bindingId"] in serialized:
                    errors.append(f"{cid}/{sub['bindingId']}: leaked peer binding {peer['bindingId']!r}")
    return errors


def validate_stream_scenario(data: dict[str, Any], covered: set[str]) -> list[str]:
    errors: list[str] = []
    sim = StreamSimState(
        stream_key=data["streamKey"],
        recovery=data["recovery"],
        max_pending_deliveries=data["maxPendingDeliveries"],
        stream_generation=data["initialStreamGeneration"],
        subscriptions={s["bindingId"]: dict(s) for s in data["initialSubscriptions"]},
    )

    for step in data["steps"]:
        covered.update(step.get("coverage", []))
        sid = step["id"]
        action = step["action"]

        if action == "collect_batch":
            if "expectedRequestCursor" in step and sim.committed_cursor != step["expectedRequestCursor"]:
                errors.append(
                    f"{sid}: request cursor mismatch: expected {step['expectedRequestCursor']!r}, got {sim.committed_cursor!r}"
                )
            outcome, err_code, matched_by_event = sim.apply_collect_batch(
                step["streamGeneration"],
                step["collectResult"],
                simulate_crash_before_commit=step.get("simulateCrashBeforeCommit", False),
            )
            if outcome != step["expectedOutcome"]:
                errors.append(f"{sid}: expected outcome {step['expectedOutcome']!r}, got {outcome!r} ({err_code})")
            if "expectedError" in step and err_code != step["expectedError"]:
                errors.append(f"{sid}: expected error {step['expectedError']!r}, got {err_code!r}")
            if "expectedMatchedByEvent" in step and matched_by_event != step["expectedMatchedByEvent"]:
                errors.append(
                    f"{sid}: expected matchedByEvent={step['expectedMatchedByEvent']}, got {matched_by_event}"
                )

        elif action == "drain_targets":
            for bid, full in step.get("quotaOverrides", {}).items():
                sim.subscriptions[bid]["quotaFull"] = full
            delivered = sim.drain_targets()
            for bid, exp_ids in step.get("expectedDelivered", {}).items():
                if delivered.get(bid, []) != exp_ids:
                    errors.append(f"{sid}: expected delivered[{bid}]={exp_ids}, got {delivered.get(bid, [])}")

        elif action == "add_subscription_and_collect":
            new_sub = dict(step["newSubscription"])
            validate_route_predicate(new_sub["route"])
            sim.subscriptions[new_sub["bindingId"]] = new_sub
            outcome, err_code, matched_by_event = sim.apply_collect_batch(
                step["streamGeneration"], step["collectResult"]
            )
            if outcome != step["expectedOutcome"]:
                errors.append(f"{sid}: expected outcome {step['expectedOutcome']!r}, got {outcome!r} ({err_code})")
            if "expectedMatchedByEvent" in step and matched_by_event != step["expectedMatchedByEvent"]:
                errors.append(
                    f"{sid}: expected matchedByEvent={step['expectedMatchedByEvent']}, got {matched_by_event}"
                )

        elif action == "bump_stream_generation_and_submit_stale":
            sim.stream_generation = step["newStreamGeneration"]
            outcome, err_code, _ = sim.apply_collect_batch(
                step["staleStreamGeneration"], step["collectResult"]
            )
            if outcome != step["expectedOutcome"] or err_code != step["expectedError"]:
                errors.append(
                    f"{sid}: expected ({step['expectedOutcome']}, {step['expectedError']}), got ({outcome}, {err_code})"
                )

        elif action == "collect_then_bump_binding_generation":
            outcome, err_code, _ = sim.apply_collect_batch(
                step["streamGeneration"], step["collectResult"]
            )
            if outcome != "committed":
                errors.append(f"{sid}: expected collect commit, got {outcome} ({err_code})")
            bid = step["targetBindingId"]
            old_gen = sim.subscriptions[bid]["bindingGeneration"]
            sim.subscriptions[bid]["bindingGeneration"] = old_gen + 1
            sim.invalidate_binding(bid, old_generation=old_gen)
            delivered = sim.drain_targets()
            for k, exp_ids in step["expectedDeliveredAfterBump"].items():
                if delivered.get(k, []) != exp_ids:
                    errors.append(f"{sid}: expected delivered[{k}]={exp_ids}, got {delivered.get(k, [])}")

        elif action == "collect_error":
            code = validate_rpc_error(step["rpcError"])
            if code != step["expectedErrorCode"]:
                errors.append(f"{sid}: expectedErrorCode={step['expectedErrorCode']!r}, got {code!r}")
            if step["rpcError"]["data"]["retryable"] and step["rpcError"]["data"]["scope"] == "host":
                outcome = "retryable_host_error"
            else:
                outcome = "other_error"
            if outcome != step["expectedOutcome"]:
                errors.append(f"{sid}: expectedOutcome={step['expectedOutcome']!r}, got {outcome!r}")

        elif action == "pause_and_drain":
            sim.subscriptions[step["pauseBindingId"]]["status"] = "paused"
            delivered = sim.drain_targets()
            for bid, exp_ids in step.get("expectedDelivered", {}).items():
                if delivered.get(bid, []) != exp_ids:
                    errors.append(f"{sid}: expected delivered[{bid}]={exp_ids}, got {delivered.get(bid, [])}")

        elif action == "remove_binding":
            bid = step["removeBindingId"]
            sim.subscriptions[bid]["status"] = "removed"
            sim.invalidate_binding(bid)

        else:
            errors.append(f"{sid}: unknown scenario action {action!r}")

        # Common post-step assertions
        if "expectedCommittedCursor" in step and sim.committed_cursor != step["expectedCommittedCursor"]:
            errors.append(
                f"{sid}: expectedCommittedCursor={step['expectedCommittedCursor']!r}, got {sim.committed_cursor!r}"
            )
        if "expectedNextRequestCursor" in step and sim.committed_cursor != step["expectedNextRequestCursor"]:
            errors.append(
                f"{sid}: expectedNextRequestCursor={step['expectedNextRequestCursor']!r}, got {sim.committed_cursor!r}"
            )
        for bid, exp_cnt in step.get("expectedPendingCounts", {}).items():
            actual = sim.pending_count_for(bid)
            if actual != exp_cnt:
                errors.append(f"{sid}: expected pending[{bid}]={exp_cnt}, got {actual}")
        if "expectedStoredPayloadCount" in step and len(sim.stored_payloads) != step["expectedStoredPayloadCount"]:
            errors.append(
                f"{sid}: expectedStoredPayloadCount={step['expectedStoredPayloadCount']}, got {len(sim.stored_payloads)}"
            )
        if "expectedDedupIds" in step and sorted(sim.dedup.keys()) != sorted(step["expectedDedupIds"]):
            errors.append(f"{sid}: expectedDedupIds={step['expectedDedupIds']}, got {sorted(sim.dedup.keys())}")
        for required_id in step.get("expectedDedupContains", []):
            if required_id not in sim.dedup:
                errors.append(f"{sid}: missing dedup id {required_id!r}")
        if "expectedGapDetected" in step and sim.gap_detected != step["expectedGapDetected"]:
            errors.append(f"{sid}: expectedGapDetected={step['expectedGapDetected']}, got {sim.gap_detected}")
        if "expectedGapKind" in step and sim.last_gap_kind != step["expectedGapKind"]:
            errors.append(f"{sid}: expectedGapKind={step['expectedGapKind']!r}, got {sim.last_gap_kind!r}")
        if "expectedGapReplayable" in step and sim.last_gap_replayable != step["expectedGapReplayable"]:
            errors.append(
                f"{sid}: expectedGapReplayable={step['expectedGapReplayable']!r}, got {sim.last_gap_replayable!r}"
            )
        if "expectedHostActive" in step and sim.host_active != step["expectedHostActive"]:
            errors.append(f"{sid}: expectedHostActive={step['expectedHostActive']}, got {sim.host_active}")

    return errors


def validate_github_controls(data: dict[str, Any], covered: set[str]) -> list[str]:
    errors: list[str] = []
    for case in data["cases"]:
        covered.update(case.get("coverage", []))
        cid = case["id"]
        path, _ = validate_consumption_declaration(
            case["descriptor"],
            known_exclusive_source=case["knownExclusiveSource"],
        )
        if path != case["expectedPath"]:
            errors.append(f"{cid}: expectedPath={case['expectedPath']!r}, got {path!r}")
        if case["expectedExclusiveLeaseCount"] != 0 or case["expectedResolveCalls"] != 0 or case["expectedCollectCalls"] != 0:
            errors.append(f"{cid}: replayable control vector must assert zero exclusive leases/resolve/collect calls")
        cursors = [b["initialCursor"] for b in case["bindings"]]
        if len(case["bindings"]) > 1 and case.get("expectedIndependentBindingCursors") and len(set(cursors)) < 2:
            errors.append(f"{cid}: multi-binding replayable control vector should demonstrate independent cursors")
    return errors


def validate_fixture_dir(fixture_dir: Path) -> tuple[list[str], dict[str, int]]:
    errors: list[str] = []
    stats: dict[str, int] = {}
    manifest_path = fixture_dir / "manifest.json"
    if not manifest_path.is_file():
        return ([f"missing manifest: {manifest_path}"], stats)

    manifest = load_json(manifest_path)
    errors.extend(scan_no_credentials(manifest, "manifest.json"))
    if manifest.get("schemaVersion") != CONTRACT_VERSION:
        errors.append(f"manifest.schemaVersion must be {CONTRACT_VERSION}")

    files = manifest.get("files", {})
    loaded: dict[str, Any] = {}
    for key, rel in files.items():
        path = fixture_dir / rel
        if not path.is_file():
            errors.append(f"missing vector file: {rel}")
            continue
        doc = load_json(path)
        errors.extend(scan_no_credentials(doc, rel))
        if doc.get("schemaVersion") != CONTRACT_VERSION:
            errors.append(f"{rel}: schemaVersion must be {CONTRACT_VERSION}")
        loaded[key] = doc

    if errors:
        return (errors, stats)

    covered: set[str] = set()
    errors.extend(validate_declarations(loaded["declarations"], covered))
    stats["declarations"] = len(loaded["declarations"]["cases"])

    errors.extend(validate_identity_and_leases(loaded["identityAndLeases"], covered))
    stats["identityAndLeases"] = len(loaded["identityAndLeases"]["cases"])

    errors.extend(validate_routing_and_auth(loaded["routingAndAuth"], covered))
    stats["routingMatchingEvents"] = sum(len(c["events"]) for c in loaded["routingAndAuth"]["matchingCases"])
    stats["invalidPredicates"] = len(loaded["routingAndAuth"]["invalidPredicateCases"])
    stats["invalidEnvelopes"] = len(loaded["routingAndAuth"]["invalidEnvelopeCases"])

    errors.extend(validate_stream_scenario(loaded["telegramOffsetScenarios"], covered))
    stats["telegramSteps"] = len(loaded["telegramOffsetScenarios"]["steps"])

    errors.extend(validate_stream_scenario(loaded["feishuLiveScenarios"], covered))
    stats["feishuSteps"] = len(loaded["feishuLiveScenarios"]["steps"])

    errors.extend(validate_github_controls(loaded["githubControlVectors"], covered))
    stats["githubControls"] = len(loaded["githubControlVectors"]["cases"])

    required = set(manifest.get("requiredCoverageCategories", []))
    missing_coverage = sorted(required - covered)
    if missing_coverage:
        errors.append(f"missing required coverage categories: {missing_coverage}")
    stats["coverageCategories"] = len(required & covered)

    return (errors, stats)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate exclusive event source contract v1 test vectors offline.")
    parser.add_argument(
        "--fixtures",
        type=Path,
        default=DEFAULT_FIXTURE_DIR,
        help="Path to exclusive-event-sources fixture directory",
    )
    args = parser.parse_args(argv)

    errors, stats = validate_fixture_dir(args.fixtures)
    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        print(f"FAILED: {len(errors)} validation error(s)", file=sys.stderr)
        return 1

    summary = ", ".join(f"{k}={v}" for k, v in stats.items())
    print(f"OK: exclusive event source contract v1 vectors valid ({summary})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
