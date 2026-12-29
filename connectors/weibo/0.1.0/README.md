# Weibo MCP (0.1.0)

Public Weibo posts, long-form content, and user information through the
official Weibo hosted MCP server (`https://cli.weibo.com/mcp`).

## What it provides

MCP tools served by Weibo's hosted Streamable HTTP endpoint. Verified read-only
against the live server on 2026-12-29: `holon connector tools weibo` lists 75
tools, and `statuses_show_batch_biz` with `isGetLongText=1` returns the full
text of a public long-form Weibo post. The host connects directly to the hosted
endpoint and discovers the current tool list from the server; no local server
process is started.

## Authentication

Weibo MCP uses OAuth with the Device Code grant (scope `mcp`). The manifest
declares `auth: { type: oauth }`; the host stores the OAuth credential in
`$HOLON_HOME/credentials.json` as a host-managed credential profile. No client
ID, token, or authorization is stored in this package.

Live OAuth metadata (2026-12-29):

- Protected resource: `https://cli.weibo.com/.well-known/oauth-protected-resource/mcp`
  - `resource: https://cli.weibo.com/mcp`, `scopes_supported: ["mcp"]`
- Authorization server: `https://cli.weibo.com/.well-known/oauth-authorization-server`
  - `authorization_endpoint: https://open.weibo.com/cli/api/oauth/authorize`
  - `token_endpoint: https://open.weibo.com/cli/api/oauth/token`
  - `registration_endpoint: https://cli.weibo.com/register`
  - `grant_types_supported` includes `urn:ietf:params:oauth:grant-type:device_code`
  - does not advertise `device_authorization_endpoint`; use
    `https://open.weibo.com/cli/api/oauth/device/code` explicitly

The authorization server metadata advertises `scopes_supported: ["mcp", "read",
"write"]`; request `mcp` for this connector.

### New-user setup (current Holon compatibility path)

The catalog manifest can only declare `auth: { type: oauth }`. It cannot declare
the Device Code flow, the explicit device authorization endpoint, or the
client metadata Weibo requires during dynamic client registration. On current
Holon (`0.65.0-beta.20261229`), automatic registration and the Web GUI Device
Code wizard do not complete Weibo onboarding:

1. Holon's Device Code dynamic client registration sends `response_types: []`.
   Weibo rejects it with HTTP 400 `invalid_client_metadata`
   (`response_types must be a non-empty string array.`). Supplying Holon's
   `--registration-redirect-uri` only fixes the `redirect_uris` requirement.
2. The Web GUI Device Code capability check needs a server-advertised
   `device_authorization_endpoint`. Weibo metadata omits it, so the capability
   check returns `supported: false`. The package flow also cannot override the
   endpoint or supply a pre-registered public `client_id`.

Until both gaps are addressed (tracked in
<https://github.com/holon-run/holon/issues/6058>), register a public client
manually once, then run the CLI Device Code login:

```sh
# 1. Register a public client (no secret; do not commit the returned client_id).
curl -sS -X POST https://cli.weibo.com/register \
  -H 'content-type: application/json' \
  -d '{"client_name":"Holon","token_endpoint_auth_method":"none","response_types":["code"],"redirect_uris":["http://127.0.0.1:8765/callback"]}'
cid="<client_id from the response>"

# 2. Log in with the Device Code flow (prints a verification URL and user code).
holon config credentials oauth login weibo \
  --flow device_code \
  --endpoint https://cli.weibo.com/mcp \
  --scope mcp \
  --device-authorization-endpoint https://open.weibo.com/cli/api/oauth/device/code \
  --client-id "$cid"

# 3. Install the catalog package and bind the credential profile.
holon config connector install weibo --version 0.1.0
holon config connector add weibo --package weibo@0.1.0 --credential weibo
```

Use any credential profile name in place of `weibo` as long as `--credential`
matches. Never commit the `client_id` or tokens.

## Notes

- Remote MCP package: `protocol: mcp`, `transport: streamable_http`,
  `permissions: [tools]`, capabilities `mcp` and `mcp-streamable-http`.
- The package locks the endpoint, auth type, and permission declaration, not
  the remote dynamic toolset or account scopes.
- Read-only MCP tools were verified; MCP Events subscriptions are not declared
  or verified for this server.
- The catalog category default puts this connector in `communication`.
- The catalog icon is the Sina Weibo eye-and-signal mark, resized to the
  128x128 catalog format.

## Source

- Endpoint: `https://cli.weibo.com/mcp` (Streamable HTTP)
- OAuth protected-resource and authorization-server metadata at
  `https://cli.weibo.com/.well-known/`
