# CoinGecko (0.1.0)

Coin prices, markets, trending search and onchain pool data from CoinGecko with the demo API key header.

## What it provides

- `GET /ping` — Ping the CoinGecko API
- `GET /simple/price` — Get current prices for one or more assets
- `GET /coins/list` — List supported asset IDs
- `GET /coins/markets` — Get market rows for one or more assets
- `GET /search/trending` — Get trending search data
- `GET /onchain/networks` — List GeckoTerminal networks
- `GET /onchain/simple/networks/{network}/token_price/{addresses}` — Get onchain token prices by network and address list
- `GET /onchain/networks/trending_pools` — Get trending GeckoTerminal pools

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

Requests carry an HTTP `x-cg-demo-api-key: <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://api.coingecko.com/api/v3`

## Notes

- Requests carry the CoinGecko Demo API key in the `x-cg-demo-api-key` header. A demo key comes with a free CoinGecko account; the public endpoints also answer without a key at lower limits.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `coingecko-openapi-skill` (MIT), commit `d817575`.
