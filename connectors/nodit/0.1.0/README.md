# Nodit (0.1.0)

Multichain balance, transaction and token lookups from Nodit with the X-API-KEY header.

## What it provides

- `POST /v1/multichain/lookupEntities` — Lookup entities across chains
- `POST /v1/{chain}/{network}/native/getNativeBalanceByAccount` — Get native balance by account
- `POST /v1/{chain}/{network}/blockchain/getTransactionsByAccount` — Get transactions by account
- `POST /v1/{chain}/{network}/token/getTokenContractMetadataByContracts` — Get token contract metadata by contracts
- `POST /v1/{chain}/{network}/token/getTokenPricesByContracts` — Get token prices by contracts

Every operation is a read; nothing on the remote service is created, changed or deleted.

## Authentication

Requests carry an HTTP `X-API-KEY: <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://web3.nodit.io`

## Notes

- Requests carry the Nodit API key in the `X-API-KEY` header. Every operation is a read-only `POST` JSON query.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `nodit-openapi-skill` (MIT), commit `d817575`.
