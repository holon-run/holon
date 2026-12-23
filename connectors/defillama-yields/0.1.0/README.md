# DefiLlama Yields (0.1.0)

Public DeFi yield pool statistics from DefiLlama Yields, no authentication.

## What it provides

- `GET /pools` — List yield pools
- `GET /chart/{pool}` — Get a yield chart for one pool

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://yields.llama.fi`

## Notes

- Read-only pool statistics over `yields.llama.fi`.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `defillama-yields-openapi-skill` (MIT), commit `d817575`.
