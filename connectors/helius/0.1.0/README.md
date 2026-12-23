# Helius (0.1.0)

Solana wallet identity, balances, history and transfers from Helius with the X-Api-Key header.

## What it provides

- `GET /v1/wallet/{wallet}/identity` — Get wallet identity
- `POST /v1/wallet/batch-identity` — Batch wallet identity lookup
- `GET /v1/wallet/{wallet}/balances` — Get wallet balances
- `GET /v1/wallet/{wallet}/history` — Get wallet history
- `GET /v1/wallet/{wallet}/transfers` — Get wallet transfers
- `GET /v1/wallet/{wallet}/funded-by` — Get wallet funding source

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

Requests carry an HTTP `X-Api-Key: <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://api.helius.xyz`

## Notes

- Requests carry the Helius API key in the `X-Api-Key` header. `POST /v1/wallet/batch-identity` is a read-only batch query.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `helius-openapi-skill` (MIT), commit `d817575`.
