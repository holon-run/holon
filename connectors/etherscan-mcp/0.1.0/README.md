# Etherscan MCP (0.1.0)

Address balances, token holders, transaction inspection and contract lookup through the official Etherscan MCP server.

## What it provides

MCP tools served by the official remote MCP endpoint `https://mcp.etherscan.io/mcp` over the Streamable HTTP transport. The host performs the MCP handshake and lists tools at runtime, so the tool set is dynamic and verified per session.

## Authentication

The endpoint requires an Etherscan API key sent as `Authorization: Bearer <key>`. Bind a `bearer_token` credential profile to the connector instance; unauthenticated initialize requests return 401.

## Notes

- Requires an Etherscan API key as a bearer token; the endpoint answers unauthenticated initialize requests with 401.
- Free-tier keys have a small read quota; prefer read-first workflows.

## Source

Endpoint and usage notes adapted from the `holon-run/uxc` wrapper skill `etherscan-mcp-skill` (MIT), commit `d817575`, verified against the live endpoint on 2026-12-24.
