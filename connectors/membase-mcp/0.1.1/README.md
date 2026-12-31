# Membase MCP (0.1.1)

Membase personal long-term memory through the official Membase hosted MCP
server (`https://api.app.membase.com/mcp-http`).

Version 0.1.1 only updates this README (it separates directly verified removal
behavior from service-documented behavior); the manifest, endpoint, and auth
are unchanged from 0.1.0.

## What it provides

MCP tools for a Membase account's long-term memory: search and read learned
memories (`search_memories`, `list_memories`, `get_memory`), add notes,
documents, and profile statements (`add_memory`, `add_document`,
`add_profile_fact`, `list_profile_facts`), read documents and their source
material (`list_documents`, `get_document`, `get_document_file`), inspect the
credential's capabilities (`get_capabilities`), and request removals
(`forget_memory`, `forget_profile_fact`, `delete_document`). The host connects
directly to the hosted Streamable HTTP endpoint and discovers the current tool
list from the server; no local server process is started.

## Authentication

- Membase MCP is OAuth-only. The endpoint publishes protected-resource
  metadata at
  `https://api.app.membase.com/.well-known/oauth-protected-resource/mcp-http`
  (authorization server `https://api.app.membase.com`), with dynamic client
  registration (`token_endpoint_auth_method=none`), authorization code + PKCE
  (S256), and no device-code endpoint, so sign-in uses a browser/loopback
  redirect flow.
- Server metadata advertises `scopes_supported: ["read", "write"]`. The
  consent screen selects the reachable Memories, expiry, and access level
  (Read / Read & write / Full).
- Manifest `auth: { type: oauth }` binds this connector to a host-managed OAuth
  credential profile; no client secret or access token is stored in this
  package.
- Verified 2026-12-31: after consent, the token response included a
  `refresh_token` and a forced Holon credential refresh succeeded, even though
  the Membase documentation states consent tokens have no refresh.
- `get_capabilities` reports the credential's current actions; its
  `rules.citation_required` flag requires answers to cite their memory source.

## Safety boundaries

- A Read & write consent allows adding memories, documents, and profile
  statements but does not let the app remove them. Verified 2026-12-31:
  `forget_memory` with an MCP consent token returns a tool error saying the
  credential can only request a removal and the owner must confirm it in the
  Membase app. Membase documentation describes the same app-confirmation
  behavior for the other removal tools, `forget_profile_fact` and
  `delete_document` (not separately exercised in this validation); only a
  Full-level developer key with `confirm=true` can carry out a removal
  directly.
- Retrieval results contain personal memory content; treat them as private
  user data.
- Remote MCP packages lock the endpoint, auth type, and permission
  declaration, not the remote account's dynamic toolset.

## Compatibility

- Verified 2026-12-31 on Holon 0.65.0: schema discovery succeeded and returned
  server `membase 1.30.0` with 14 tools (`add_document`, `add_memory`,
  `add_profile_fact`, `delete_document`, `forget_memory`,
  `forget_profile_fact`, `get_capabilities`, `get_document`,
  `get_document_file`, `get_memory`, `list_documents`, `list_memories`,
  `list_profile_facts`, `search_memories`) and no MCP events. Read, write, and
  token-refresh round trips succeeded through Holon's connector runtime.

## Source

- Documentation: <https://docs.membase.com/>
- Endpoint: `https://api.app.membase.com/mcp-http` (Streamable HTTP)
