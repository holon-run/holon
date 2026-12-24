# NEAR JSON-RPC (0.1.0)

Read-only NEAR mainnet JSON-RPC access via the FastNEAR free endpoint (mainnet).

## What it provides

Read-only JSON-RPC methods called directly against `https://free.rpc.fastnear.com`. The bundled `openrpc.json` document declares the verified method surface; the runtime uses only this local file.

## Methods

{ml}

## Authentication

None. The endpoint accepts unauthenticated JSON-RPC calls.

## Notes

- Public shared endpoint: keep polling low and expect occasional throttling.
- Submit/broadcast methods are intentionally not declared; this package is read-only.

## Source

Endpoint selected from the `holon-run/uxc` wrapper skill (MIT), commit `d817575`; methods verified against the live endpoint on 2026-12-24.
