# DexScreener (0.1.0)

Public DEX pair, token profile and boost data from DexScreener, no authentication.

## What it provides

- `GET /token-profiles/latest/v1` — Get latest token profiles
- `GET /token-boosts/latest/v1` — Get latest token boosts
- `GET /token-boosts/top/v1` — Get top token boosts
- `GET /latest/dex/search` — Search pairs by query
- `GET /latest/dex/pairs/{chainId}/{pairId}` — Get pair market data by chain and pair address
- `GET /tokens/v1/{chainId}/{tokenAddresses}` — Get token market rows by chain and token addresses

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://api.dexscreener.com`

## Notes

- Read-only market data: pairs, token profiles, boosts and the latest trades.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `dexscreener-openapi-skill` (MIT), commit `d817575`.
