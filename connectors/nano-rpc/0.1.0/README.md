# Nano (XNO) Node RPC (0.1.0)

Read-only Nano (XNO) account balances, account info and history, receivable blocks and block lookups through the public SomeNano node RPC, no authentication.

## What it provides

- `POST /proxy` — Run one read-only Nano node RPC action. The JSON body's `action` field selects the call:
  - `block_count` — ledger block count, cemented count and unchecked count
  - `version` — node vendor, protocol version and network
  - `account_balance` — confirmed balance and receivable amount of an account
  - `account_info` — frontier, balance, block count and (optionally) representative of an opened account
  - `account_history` — recent send and receive blocks of an account, newest first
  - `receivable` — hashes of blocks sent to an account and not yet received
  - `block_info` — account, amount, contents, height and confirmation status of one block
  - `account_key` — public key of an account address
  - `account_representative` — representative of an account

Every operation is a read; nothing on the remote service is created, changed or deleted. Write actions (`send`, `receive`, `process`, `wallet_*`) are not declared.

## Authentication

No authentication; the node is public and subject to the provider's rate limits (it reports `requestsLimit` and `requestsRemaining` in each response).

## Target

`https://node.somenano.com/proxy`

## Notes

- The node RPC is a single POST endpoint; errors come back as HTTP 200 with an `error` field.
- Amounts are strings in raw (1 XNO = 10^30 raw); counts are decimal strings.
- Addresses use the `nano_` prefix (legacy `xrb_` is still accepted). Protocol reference: https://docs.nano.org/commands/rpc-protocol/

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `nano-rpc-openapi-skill` (MIT), commit `7c9e04c`; all nine actions verified against the live endpoint on 2026-12-25.
