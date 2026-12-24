# Crypto.com Exchange MCP (0.1.0)

Real-time crypto exchange market data widgets, order books, trades and candles through the official Crypto.com MCP server.

## What it provides

MCP tools served by the official remote MCP endpoint `https://mcp.crypto.com/market-data/mcp` over the Streamable HTTP transport. The host performs the MCP handshake and lists tools at runtime, so the tool set is dynamic and verified per session.

## Authentication

The endpoint answers unauthenticated MCP handshakes; no credential is declared.

## Notes

- Serves embeddable widgets plus plain JSON market data; the server's initialize instructions list the full tool set.
- All tools are read-only market data queries; no account actions.

## Source

Endpoint and usage notes adapted from the `holon-run/uxc` wrapper skill `crypto-com-mcp-skill` (MIT), commit `d817575`, verified against the live endpoint on 2026-12-24.
