# Hive Intelligence MCP (0.1.0)

Crypto token discovery, pricing, safety checks, wallet analysis and market research through the official Hive Intelligence MCP server.

## What it provides

MCP tools served by the official remote MCP endpoint `https://hiveintelligence.xyz/mcp` over the Streamable HTTP transport. The host performs the MCP handshake and lists tools at runtime, so the tool set is dynamic and verified per session.

## Authentication

The endpoint answers unauthenticated MCP handshakes; no credential is declared.

## Notes

- Read-heavy market intelligence; `research_token` and `analyze_wallet` aggregate multiple onchain sources.
- Public endpoint; the free tier is rate limited.

## Source

Endpoint and usage notes adapted from the `holon-run/uxc` wrapper skill `hive-mcp-skill` (MIT), commit `d817575`, verified against the live endpoint on 2026-12-24.
