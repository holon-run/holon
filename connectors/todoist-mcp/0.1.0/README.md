# Todoist MCP (0.1.0)

Tasks, projects, labels, filters, and reminders through the official Todoist
hosted MCP server (`https://ai.todoist.net/mcp`).

## What it provides

MCP tools served by Todoist's hosted Streamable HTTP endpoint. The host
performs the MCP handshake, lists the tools, and invokes them over the locked
endpoint; this package never launches a local subprocess.

## Authentication

Todoist's hosted MCP server supports OAuth only (authorization code with
refresh tokens). The manifest declares `auth: { type: oauth }`; the host stores
the OAuth credential in `$HOLON_HOME/credentials.json` as a host-managed
credential profile and refreshes the access token against
`https://todoist.com/oauth/access_token` before it expires. No token appears in
this package.

## Notes

- Remote MCP package: `protocol: mcp`, `transport: streamable_http`,
  `permissions: [tools]`, capabilities `mcp` and `mcp-streamable-http`.
- The package locks the endpoint, auth type, and permission definition, not the
  remote dynamic toolset.
