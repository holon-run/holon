# Bitget Public (0.1.0)

Public spot market data from Bitget v2, no authentication.

## What it provides

- `GET /api/v2/spot/public/symbols` —
- `GET /api/v2/spot/market/tickers` —
- `GET /api/v2/spot/market/candles` —
- `GET /api/v2/spot/market/orderbook` —

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://api.bitget.com`

## Notes

- Public spot market data only; account and order endpoints are not part of this connector.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `bitget-openapi-skill` (MIT), commit `d817575`.
