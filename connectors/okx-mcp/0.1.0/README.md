# OKX Onchainos MCP (0.1.0)

Multichain wallet balances, DEX aggregator quotes, token prices and swap transactions through the official OKX Onchainos MCP server.

## What it provides

MCP tools served by the official remote MCP endpoint `https://web3.okx.com/api/v1/onchainos-mcp` over the Streamable HTTP transport. The host performs the MCP handshake and lists tools at runtime, so the tool set is dynamic and verified per session.

## Authentication

The endpoint answers unauthenticated MCP handshakes; no credential is declared.

## Notes

- The tool list is large (50+); the served prefixes above highlight balance, DEX aggregator and price tools. `dex-okx-dex-swap` and `dex-okx-dex-approve-transaction` build transactions for a caller-provided wallet and never move funds on their own.
- Public endpoint; higher limits apply with an OKX API credential, which this package does not carry.

## Source

Endpoint and usage notes adapted from the `holon-run/uxc` wrapper skill `okx-mcp-skill` (MIT), commit `d817575`, verified against the live endpoint on 2026-12-24.
