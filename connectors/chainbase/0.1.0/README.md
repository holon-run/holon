# Chainbase (0.1.0)

Account balances, tokens, transactions and token data from Chainbase with the X-API-KEY header.

## What it provides

- `GET /v1/account/balance` — Get native balance for an account
- `GET /v1/account/tokens` — Get token balances for an account
- `GET /v1/account/txs` — Get transactions for an account
- `GET /v1/token/metadata` — Get token metadata
- `GET /v1/token/holders` — Get token holders
- `GET /v1/token/price` — Get token price
- `GET /v1/tx/detail` — Get transaction detail

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

Requests carry an HTTP `X-API-KEY: <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://api.chainbase.online`

## Notes

- Requests carry the Chainbase API key in the `X-API-KEY` header.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `chainbase-openapi-skill` (MIT), commit `d817575`.
