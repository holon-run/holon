# LI.FI MCP (0.1.0)

Cross-chain swap quotes, chain/token catalogs, gas prices and earn portfolios through the official LI.FI MCP server.

## What it provides

MCP tools served by the official remote MCP endpoint `https://mcp.li.quest/mcp` over the Streamable HTTP transport. The host performs the MCP handshake and lists tools at runtime, so the tool set is dynamic and verified per session.

## Authentication

The endpoint answers unauthenticated MCP handshakes; no credential is declared.

## Notes

- Read tools cover catalogs, quotes, allowances and earn data; `composer-quote` only builds a quote, it does not submit transactions.
- Public endpoint with per-service rate limits.

## Source

Endpoint and usage notes adapted from the `holon-run/uxc` wrapper skill `lifi-mcp-skill` (MIT), commit `d817575`, verified against the live endpoint on 2026-12-24.
