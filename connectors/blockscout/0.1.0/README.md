# Blockscout (0.1.0)

Public Ethereum mainnet address, token, transaction and block data from Blockscout, no authentication.

## What it provides

- `GET /addresses/{address_hash}` — Get an address summary
- `GET /addresses/{address_hash}/token-balances` — Get token balances for an address
- `GET /addresses/{address_hash}/transactions` — Get transactions for an address
- `GET /tokens/{address_hash}` — Get token metadata
- `GET /tokens/{address_hash}/holders` — Get token holders
- `GET /transactions/{hash}` — Get a transaction by hash
- `GET /blocks/{block_number_or_hash}` — Get a block by number or hash

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

No authentication; the API is public and subject to the provider's rate limits.

## Target

`https://eth.blockscout.com/api/v2`

## Notes

- Read-only Ethereum mainnet data from `eth.blockscout.com`.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `blockscout-openapi-skill` (MIT), commit `d817575`.
