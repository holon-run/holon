# Kraken Public (0.1.0)

Public spot market data from Kraken, no authentication.

## What it provides

- `GET /0/public/Time` —
- `GET /0/public/AssetPairs` —
- `GET /0/public/Ticker` —
- `GET /0/public/OHLC` —
- `GET /0/public/Depth` —

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://api.kraken.com`

## Notes

- Public market data only. Kraken's private endpoints need request signing that this connector format cannot express.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `kraken-openapi-skill` (MIT), commit `d817575`.
