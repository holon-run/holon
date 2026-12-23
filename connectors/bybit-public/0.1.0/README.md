# Bybit Public (0.1.0)

Public market data from Bybit v5, no authentication.

## What it provides

- `GET /v5/market/time` —
- `GET /v5/market/instruments-info` —
- `GET /v5/market/tickers` —
- `GET /v5/market/orderbook` —
- `GET /v5/market/kline` —

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://api.bybit.com`

## Notes

- Public market data only; account, trade and transfer endpoints are not part of this connector.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `bybit-openapi-skill` (MIT), commit `d817575`.
