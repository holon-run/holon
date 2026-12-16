# Exclusive Event Source Contract v1 Test Vectors

Credential-free, machine-readable positive and negative test vectors for the
three-layer `Source Host / Stream / Subscription` contract defined in:

- [MCP Event Plugin Contract and UXC Embedded Host](../../../docs/rfcs/mcp-event-plugin-contract.md#exclusive-single-consumer-event-sources-contract-v1-5471--5472)
- [Holon Event Inbox and Coalesced External Ingress](../../../docs/rfcs/holon-event-inbox.md#exclusive-single-consumer-streams-staging-and-fan-out-5471--5472)

## Files

- `manifest.json` — contract version (`1`), vector file index, and required coverage categories.
- `declarations.json` — `events/list` consumption declarations (valid Telegram/Feishu exclusive declarations, GitHub replayable + unknown `_meta` control vectors, and fail-closed invalid declarations).
- `identity-and-leases.json` — `events/resolve` identity verification, deterministic `exclusive_host_key` / `stream_key` relations (same-source aliases, distinct sources, cross-descriptor sharing, intake-scope conflict rejection, and GitHub replayable bypass).
- `routing-and-auth.json` — bounded generic `RoutePredicate` evaluation and rejection (same group, split groups, cross-descriptor overlap, multi-value AND/OR, missing-field fail-closed, explicit `match_all` + authorization intersection, zero-match, illegal predicates, and forbidden target-agent fields).
- `telegram-offset-scenarios.json` — Telegram `offset` commit-before-confirm timing, crash before/after Tx #1, cursor update edge cases (`""` vs `null` vs invalid type), zero-match dedup, partial target quota exhaustion + restart recovery, stale `stream_generation` and `binding_generation` fencing, 409 conflict, and `upstream_retention_exceeded` non-replayable gap.
- `feishu-live-scenarios.json` — Feishu `live_only` cross-descriptor single-stream intake, `live_disconnect` / `buffer_overflow` / `process_restart` / `host_backpressure_overflow` non-replayable gaps, pause/resume/revoke/creator-removal lifecycle, and missing `sourceEventId` rejection.
- `github-control-vectors.json` — Ordinary replayable GitHub source control vectors proving existing `events/poll` / `shared_poll` behavior and unknown `_meta` safety remain unchanged.

## Offline Verification

Run without Rust, network access, or credentials (Python 3.11+ stdlib only):

```sh
make validate-exclusive-event-contract
# or directly:
python3 scripts/validate-exclusive-event-contract-test.py
python3 scripts/validate-exclusive-event-contract.py
```
