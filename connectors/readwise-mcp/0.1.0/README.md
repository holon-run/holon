# Readwise MCP (0.1.0)

Readwise highlights, Reader documents, tags, and Readwise Books through the
official Readwise hosted MCP server (`https://mcp2.readwise.io/mcp`).

## What it provides

MCP tools for searching, reading, and updating a Readwise account: Readwise
highlights (search, list, create, update, delete, Daily Review), Reader
documents (search, list, details, create, move, bulk metadata edits, exports),
Reader tags and highlights, and Readwise Books (books, lists, reading sessions).
The host connects directly to the hosted Streamable HTTP endpoint and discovers
the current tool list from the server; no local server process is started.

## Authentication

- Readwise MCP is OAuth-only. The endpoint publishes protected-resource
  metadata at
  `https://mcp2.readwise.io/.well-known/oauth-protected-resource/mcp`,
  pointing to the authorization server `https://readwise.io/o/`, with dynamic
  client registration and PKCE.
- Manifest `auth: { type: oauth }` binds this connector to a host-managed OAuth
  credential profile; no client secret or access token is stored in this
  package.
- The server metadata advertises `scopes_supported: ["openid", "read",
  "write"]`. Request `openid` explicitly when a client does not automatically
  request all advertised scopes: Readwise rejects tokens without `openid` at
  the MCP endpoint even when `read`/`write` were granted.
- `read` covers search and reads; `write` allows creating, updating, moving,
  tagging, and deleting data in the authorized account.

## Compatibility

- Verified 2026-12-28: the server accepts legacy MCP protocol versions from
  `2024-11-05` through `2025-11-25` and rejects the modern `2026-07-28` flow at
  `server/discover`. A host runtime must fall back to legacy `initialize` when
  that probe is rejected; this requires the embedded `uxc-mcp` fallback fix
  from <https://github.com/holon-run/uxc/issues/533> (first included in
  `uxc-mcp` 0.27.0 / Holon PR <https://github.com/holon-run/holon/pull/6065>).
  Verified 2026-12-29 on Holon 0.65.0 containing that fix: schema discovery
  succeeded and returned Readwise MCP Server 3.4.4 with 22 tools.
- Remote MCP packages lock the endpoint, auth type, and permission declaration,
  not the remote account's dynamic toolset.

## Source

- Official landing page: <https://readwise.io/mcp>
- Documentation: <https://docs.readwise.io/tools/mcp>
- Endpoint: `https://mcp2.readwise.io/mcp` (Streamable HTTP)
