# GoldRush MCP (0.1.0)

Multichain wallet balances, transfers and token data through the official GoldRush MCP server.

## What it provides

MCP tools served locally by `@covalenthq/goldrush-mcp-server@3.0.9` over stdio. The host lists the tools after the server starts.

## Authentication

The server reads its credential from the `GOLDRUSH_API_KEY` environment variable. The value itself is never part of this definition.

## Notes

- It checks the key when it starts and exits with an error if the key is missing or invalid.

## Source

Launch command adapted from the `holon-run/uxc` wrapper skill `goldrush-mcp-skill` (MIT), commit `d817575`, with the package version pinned.
