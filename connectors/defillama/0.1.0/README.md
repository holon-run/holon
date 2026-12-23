# DefiLlama (0.1.0)

Public DeFi protocol TVL and chain statistics from DefiLlama, no authentication.

## What it provides

- `GET /protocols` — List protocol TVL entries
- `GET /protocol/{protocol}` — Get one protocol by slug
- `GET /v2/chains` — List chain overview entries

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://api.llama.fi`

## Notes

- Read-only analytics over `api.llama.fi`.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `defillama-openapi-skill` (MIT), commit `d817575`.
