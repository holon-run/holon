# Weibo MCP (0.1.1)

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

Weibo MCP uses OAuth with the Device Code grant (scope `mcp`). Version `0.1.1`
declares `auth: { type: oauth, deviceCode: { issuer, deviceAuthorizationEndpoint } }`
so Holon builds that include PR #6068 can discover Device Code support and run
one-click Device Code login from the Web GUI or control plane while still
verifying discovery metadata against `https://cli.weibo.com`. The host stores
the OAuth credential in `$HOLON_HOME/credentials.json` as a host-managed
credential profile. No client ID, token, or authorization is stored in this
package.

Live OAuth metadata (2026-12-29):

- Protected resource: `https://cli.weibo.com/.well-known/oauth-protected-resource/mcp`
  - `resource: https://cli.weibo.com/mcp`, `scopes_supported: ["mcp"]`
- Authorization server: `https://cli.weibo.com/.well-known/oauth-authorization-server`
  - `issuer: https://cli.weibo.com`
  - `authorization_endpoint: https://open.weibo.com/cli/api/oauth/authorize`
  - `token_endpoint: https://open.weibo.com/cli/api/oauth/token`
  - `registration_endpoint: https://cli.weibo.com/register`
  - `response_types_supported: ["code"]`
  - `grant_types_supported` includes `urn:ietf:params:oauth:grant-type:device_code`
  - omits `device_authorization_endpoint`; this package declares the fallback
    endpoint `https://open.weibo.com/cli/api/oauth/device/code` for verified
    issuer `https://cli.weibo.com`

The authorization server metadata advertises `scopes_supported: ["mcp", "read",
"write"]`; request `mcp` for this connector.

### One-click Web GUI setup (Holon builds with #6068)

1. Install `weibo` `0.1.1` from the official connector catalog.
2. Open the connector configuration modal and click **Sign in with Device Code**.
3. Holon automatically registers a public client (`response_types: ["code"]`
   with loopback `redirect_uris`), requests a device code with scope `mcp`,
   saves the credential profile after browser approval, and binds it to the
   connector instance.

### Manual CLI setup (older Holon builds or pre-registered `client_id`)

Older Holon builds **without** #6068 reject `auth.deviceCode` in `0.1.1`'s
manifest; those builds must install and bind `weibo@0.1.0` (`--version 0.1.0`).
Only Holon builds including #6068 can install `weibo@0.1.1`.

If you are on an older Holon build without #6068 or prefer a pre-registered
public client, register once and run the CLI Device Code login:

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

# 3a. On older Holon builds without #6068 (pin 0.1.0; older builds reject 0.1.1's auth.deviceCode):
holon config connector install weibo --version 0.1.0
holon config connector add weibo --package weibo@0.1.0 --credential weibo

# 3b. On Holon builds including #6068 (when using a pre-registered client_id with 0.1.1):
holon config connector install weibo --version 0.1.1
holon config connector add weibo --package weibo@0.1.1 --credential weibo
```

Use any credential profile name in place of `weibo` as long as `--credential`
matches. Never commit the `client_id` or tokens.

## Notes

- Remote MCP package: `protocol: mcp`, `transport: streamable_http`,
  `permissions: [tools]`, capabilities `mcp` and `mcp-streamable-http`.
- Version `0.1.1` adds `auth.deviceCode` fallback metadata without modifying
  immutable version `0.1.0`.
- The package locks the endpoint, auth declaration, and permission declaration,
  not the remote dynamic toolset or account scopes.
- Read-only MCP tools were verified; MCP Events subscriptions are not declared
  or verified for this server.
- The catalog category default puts this connector in `communication`.
- The catalog icon is the Sina Weibo eye-and-signal mark, resized to the
  128x128 catalog format.

## Source

- Endpoint: `https://cli.weibo.com/mcp` (Streamable HTTP)
- OAuth protected-resource and authorization-server metadata at
  `https://cli.weibo.com/.well-known/`
- Device authorization endpoint: `https://open.weibo.com/cli/api/oauth/device/code`
