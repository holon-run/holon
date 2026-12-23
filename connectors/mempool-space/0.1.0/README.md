# mempool.space (0.1.0)

Public Bitcoin mempool, fee estimate, address, transaction and lightning data from mempool.space, no authentication.

## What it provides

- `GET /v1/fees/recommended` — Get recommended Bitcoin fee rates
- `GET /mempool` — Get aggregate mempool state
- `GET /blocks/tip/height` — Get the current block tip height
- `GET /address/{address}` — Get Bitcoin address summary
- `GET /tx/{txid}/status` — Get Bitcoin transaction confirmation status
- `GET /v1/lightning/statistics/latest` — Get latest Lightning network statistics
- `GET /v1/lightning/search` — Search Lightning nodes and channels
- `GET /v1/lightning/nodes/rankings` — Get top Lightning node rankings
- `GET /v1/lightning/nodes/{public_key}` — Get one Lightning node by public key
- `GET /v1/lightning/channels` — Get Lightning channels for a node
- `GET /v1/lightning/channels/{short_id}` — Get one Lightning channel by id

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://mempool.space/api`

## Notes

- Read-only data from the public mempool.space instance: fees, mempool, blocks, addresses, transactions and Lightning network statistics.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `mempool-space-openapi-skill` (MIT), commit `d817575`.
