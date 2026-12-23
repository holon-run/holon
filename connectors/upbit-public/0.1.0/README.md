# Upbit Public (0.1.0)

Public market data from Upbit, no authentication.

## What it provides

- `GET /v1/market/all` —
- `GET /v1/ticker` —
- `GET /v1/candles/minutes/{unit}` —
- `GET /v1/orderbook` —

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://sg-api.upbit.com`

## Notes

- Public market data only, served from Upbit's `sg-api.upbit.com` endpoint.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `upbit-openapi-skill` (MIT), commit `d817575`.
