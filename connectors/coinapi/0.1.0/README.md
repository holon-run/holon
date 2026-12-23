# CoinAPI (0.1.0)

Exchange rates, quotes, OHLCV, trades and order books from CoinAPI with the X-CoinAPI-Key header.

## What it provides

- `GET /v1/exchangerate/{asset_id_base}/{asset_id_quote}` — Get current exchange rate
- `GET /v1/quotes/current` — Get current quote snapshots
- `GET /v1/ohlcv/{symbol_id}/latest` — Get latest OHLCV candles
- `GET /v1/trades/{symbol_id}/latest` — Get latest trades
- `GET /v1/orderbooks/{symbol_id}/latest` — Get latest order book snapshot

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

Requests carry an HTTP `X-CoinAPI-Key: <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://rest.coinapi.io`

## Notes

- Requests carry the CoinAPI key in the `X-CoinAPI-Key` header. Market data only.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `coinapi-openapi-skill` (MIT), commit `d817575`.
