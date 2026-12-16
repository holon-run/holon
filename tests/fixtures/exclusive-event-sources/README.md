# Exclusive Event Source Contract v1 Test Vectors

Credential-free, machine-readable positive and negative test vectors for the
three-layer `Source Host / Stream / Subscription` contract defined in:

- [MCP Event Plugin Contract and UXC Embedded Host](../../../docs/rfcs/mcp-event-plugin-contract.md#exclusive-single-consumer-event-sources-contract-v1-5471--5472)
- [Holon Event Inbox and Coalesced External Ingress](../../../docs/rfcs/holon-event-inbox.md#exclusive-single-consumer-streams-staging-and-fan-out-5471--5472)

## Files

- `manifest.json` — contract version (`1`), vector file index, and required coverage categories.
- `declarations.json` — `events/list` consumption declarations (valid Telegram/Feishu exclusive declarations, GitHub replayable + unknown `_meta` control vectors, and fail-closed invalid declarations).
- `identity-and-leases.json` — `events/resolve` request/response checks, UTF-8 byte-bounded credential-free identity validation, `intakeArguments` hygiene, deterministic `exclusive_host_key` / `stream_key` relations (same-source aliases, distinct sources, cross-descriptor sharing, and intake-scope conflict rejection).
- `routing-and-auth.json` — bounded generic `RoutePredicate` evaluation and rejection (same group, split groups, cross-descriptor overlap, multi-value AND/OR, missing-field fail-closed, explicit `match_all`, full 5-condition authorization intersection including structured grants, generation snapshots, and local `filters.receive`), invalid envelope/gap/RPC-error cases, and Agent-Visible Entry projection isolation.
- `telegram-offset-scenarios.json` — Telegram `offset` commit-before-confirm timing, simulated crash before Tx #1, cursor update edge cases (`""` vs `null` vs invalid type), zero-match dedup, source-level `conflict_quarantined` and same-batch duplicates, partial target quota exhaustion + recovery, stale `stream_generation` and `binding_generation` fencing, 409 conflict, `upstream_retention_exceeded` non-replayable gap, and staging row/byte backpressure.
- `feishu-live-scenarios.json` — Feishu `live_only` cross-descriptor single-stream intake, `live_disconnect` / `buffer_overflow` / `process_restart` / `host_backpressure_overflow` non-replayable gaps (preserving committed pending deliveries while advancing cursor without deduping unbuffered events), and pause / stop-host-on-zero-active / resume / creator-removal / revoke lifecycle transitions.
- `github-control-vectors.json` — Ordinary replayable GitHub descriptor, unknown `_meta` non-recognition, and independent per-binding cursor control vectors asserting zero exclusive leases, `events/resolve`, or `events/collect` calls.

## Offline Verification

Run without Rust, network access, or credentials (Python 3.9+ stdlib only):

```sh
make validate-exclusive-event-contract
# or directly:
python3 scripts/validate-exclusive-event-contract-test.py
python3 scripts/validate-exclusive-event-contract.py
```
