# Context7 MCP (0.1.0)

Up-to-date library documentation and code examples through the official Context7 MCP server.

## What it provides

MCP tools served locally by `@upstash/context7-mcp@4.9.19` over stdio. The host lists the tools after the server starts.

## Authentication

The server reads its credential from the `CONTEXT7_API_KEY` environment variable. The value itself is never part of this definition.
The credential is optional; the server also works without it at lower request limits.

## Notes

- Runs locally through `npx` and starts without a credential. The server reads the optional `context7ApiKey` credential (`CONTEXT7_API_KEY`) for higher request limits.
- Typical flow: resolve a library name with `resolve-library-id`, then fetch pages with `query-docs`.

## Source

Launch command adapted from the `holon-run/uxc` wrapper skill `context7-mcp-skill` (MIT), commit `d817575`, with the package version pinned.
