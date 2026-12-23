# Moralis (0.1.0)

EVM address balances, tokens and wallet history from Moralis with the X-API-Key header.

## What it provides

- `GET /{address}/balance` — Get native balance for a wallet
- `GET /wallets/{address}/tokens` — Get token balances for a wallet
- `GET /wallets/{address}/history` — Get wallet history
- `GET /wallets/{address}/swaps` — Get wallet swaps
- `GET /wallets/{address}/net-worth` — Get wallet net worth
- `GET /erc20/metadata` — Get ERC-20 metadata
- `GET /erc20/{address}/price` — Get ERC-20 token price

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

Requests carry an HTTP `X-API-Key: <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://deep-index.moralis.io/api/v2.2`

## Notes

- Requests carry the Moralis API key in the `X-API-Key` header. Endpoints belong to API version 2.2.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `moralis-openapi-skill` (MIT), commit `d817575`.
