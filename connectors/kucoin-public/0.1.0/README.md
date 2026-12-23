# KuCoin Public (0.1.0)

Public spot market data from KuCoin, no authentication.

## What it provides

- `GET /api/v1/symbols` —
- `GET /api/v1/market/allTickers` —
- `GET /api/v1/market/orderbook/level2_20` —
- `GET /api/v1/market/candles` —

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://api.kucoin.com`

## Notes

- Public market data only; account and trade endpoints are not part of this connector.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `kucoin-openapi-skill` (MIT), commit `d817575`.
