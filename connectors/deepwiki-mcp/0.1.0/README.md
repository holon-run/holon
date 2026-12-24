# DeepWiki MCP (0.1.0)

Repository wiki structure, contents and question answering through the official DeepWiki MCP server.

## What it provides

MCP tools served by the official remote MCP endpoint `https://mcp.deepwiki.com/mcp` over the Streamable HTTP transport. The host performs the MCP handshake and lists tools at runtime, so the tool set is dynamic and verified per session.

## Authentication

The endpoint answers unauthenticated MCP handshakes; no credential is declared.

## Notes

- `ask_wiki_question` answers a natural-language question against a repository wiki.
- Public, no credential; subject to the service's usage limits.

## Source

Endpoint and usage notes adapted from the `holon-run/uxc` wrapper skill `deepwiki-mcp-skill` (MIT), commit `d817575`, verified against the live endpoint on 2026-12-24.
