# DefiLlama Prices (0.1.0)

Current coin prices from DefiLlama Coins, no authentication.

## What it provides

- `GET /prices/current/{coins}` — Get current prices for one or more assets

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://coins.llama.fi`

## Notes

- Coin IDs use the `coingecko:bitcoin` form, for example `GET /prices/current/coingecko:bitcoin`.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `defillama-prices-openapi-skill` (MIT), commit `d817575`.
