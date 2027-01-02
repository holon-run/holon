---
title: "Configuration: Security and HTTP"
summary: Authentication, session lifetimes, CORS and origin protection, and HTTP addressing for the control API.
order: 15.3
---

# Configuration: Security and HTTP

Use this page to configure control API addressing, local or OIDC authentication, session lifetimes, and browser security rules such as CORS and cookie origin checks.

Back to [Configuration Reference](./configuration.md).

## Authentication & Session Settings

Holon supports session-based authentication for browser and Web UI clients alongside bearer token authentication.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `auth.mode` | string (`"local"` \| `"oidc"`) | `"local"` | Authentication mode. `"local"` supports bearer tokens and local cookie sessions; `"oidc"` enables OpenID Connect login flows. Changes require daemon restart. |
| `auth.oidc.issuer_url` | string | unset | OIDC issuer discovery URL (e.g. `https://auth.example.com/realms/holon`) |
| `auth.oidc.client_id` | string | unset | OIDC client identifier registered with the issuer |
| `auth.oidc.client_secret_env` | string | unset | Environment variable containing the OIDC client secret |
| `auth.oidc.redirect_uri` | string | unset | Callback redirect URI (e.g. `http://localhost:7878/api/auth/oidc/callback`) |
| `auth.session.absolute_ttl_seconds` | positive_integer_or_null | unset (`null`) | Absolute session lifetime in seconds (`null` means unlimited) |
| `auth.session.idle_ttl_seconds` | positive_integer | `604800` (7d) | Inactivity timeout in seconds before a session expires; an omitted value is clamped to a shorter explicit absolute TTL |

For a step-by-step guide covering IdP setup and session audits, see [Configure OIDC authentication](/guides/configure-oidc-authentication.md).

> **Session Lifetime Rules:**
> - When configured, `auth.session.absolute_ttl_seconds` must be greater than or equal to `auth.session.idle_ttl_seconds`.
> - Setting `auth.session.absolute_ttl_seconds` to `null` (or omitting it) disables the absolute cutoff. For backwards compatibility, setting `0` normalizes to `null`.
> - Production deployments require HTTPS for both `issuer_url` and callback endpoints. HTTP is only permitted when the callback host is `localhost` or a loopback IP literal (`127.0.0.1`, `[::1]`).
> - Daemon restart is required when changing `auth.mode` or OIDC parameters.
> - Every write is validated as a whole before it is persisted. A `local` → `oidc`
>   switch cannot be performed as a sequence of `config set auth.*` calls: the
>   intermediate state is neither valid `local` nor valid `oidc`, so the write is
>   rejected and nothing is persisted. Use `holon config set auth --file <path>`
>   to replace the complete auth section atomically.

```bash
# Write the complete auth section to a file, then replace it atomically.
# The whole section is validated before it replaces the persisted value.
cat > auth-section.json <<'JSON'
{
  "mode": "oidc",
  "oidc": {
    "issuer_url": "https://auth.example.com/realms/holon",
    "client_id": "holon-client",
    "client_secret_env": "HOLON_OIDC_CLIENT_SECRET",
    "redirect_uri": "https://holon.example.com/api/auth/oidc/callback"
  },
  "session": {
    "idle_ttl_seconds": 43200
  }
}
JSON

holon config set auth --file auth-section.json
```

`holon config set auth --file <path>` is the only `config set` form that
accepts `--file`. It reads one JSON object representing the entire `auth`
section (`mode`, `oidc`, and optional `session`), validates it as a whole, and
replaces `config.auth` in a single write. Single-key writes such as
`holon config set auth.session.idle_ttl_seconds 43200` remain available when
the resulting section is valid.

If a previously persisted auth section is invalid, `holon config get`,
`holon config set`, and `holon config unset` still work: they read the raw
persisted configuration and report the problem instead of failing. `holon serve`
stays fail-closed and points you at `holon config set auth --file`.

## HTTP API CORS

CORS is enabled by default for localhost/loopback browser origins on any port:
`http://localhost:<port>`, `https://localhost:<port>`,
`http://127.0.0.1:<port>`, and `http://[::1]:<port>`. This lets local Web UIs
call a local or remote Holon HTTP/control API when they provide the required
`Authorization: Bearer <token>` header.

Configure `api.cors.allowed_origins` to add non-local browser origins such as a
LAN-hosted Web UI. These origins are added to the built-in localhost/loopback
allowlist. For LAN access, the API must also bind to a reachable address such
as `0.0.0.0:7878` or a specific LAN IP; a `127.0.0.1` bind is not reachable
from other devices. Set `api.cors.enabled=false` to disable CORS entirely.

```bash
holon config set api.cors.allowed_origins '["http://192.168.1.10:5173"]'
holon config set api.cors.allowed_methods '["GET","POST","PATCH","DELETE","OPTIONS"]'
holon config set api.cors.allowed_headers '["content-type","authorization"]'
holon config set api.cors.allow_credentials false
holon config set api.cors.max_age_seconds 600
```

Do not combine `api.cors.allow_credentials=true` with
`api.cors.allowed_origins=["*"]`; Holon rejects that unsafe combination.

## Cookie-authenticated unsafe requests

Cookie Origin protection is disabled by default. This keeps browser sessions
working through Tailscale Serve, HTTPS termination, reverse proxies, custom
domains, and standalone Vite proxies without deployment-specific configuration.
To opt into strict protection, set one or more exact origins:

```bash
holon config set api.csrf.trusted_origins '["https://admin.example:8443"]'
```

When the list is non-empty, unsafe requests (`POST`, `PUT`, `PATCH`, and
`DELETE`) authenticated by the browser's `holon_session` cookie must carry an
allowed browser source. Holon accepts an `Origin` matching the request `Host`
by scheme, host, and port, or an exact configured origin. If `Origin` is absent,
`Sec-Fetch-Site: same-origin` and same-origin `Referer` are accepted as
fallbacks; otherwise the request is rejected with HTTP `403`. The guard is
independent of CORS and also covers `/apps` plus browser session
exchange/pairing redemption. Bearer requests, Unix-socket trusted-local
requests, and native credential endpoints remain compatible. Trusted origins
must be explicit `http://` or `https://` origins with an optional port;
wildcard `*`, paths, queries, and forwarded proxy headers are not accepted.

## HTTP Addressing

Holon separates the **listen address** from the **advertised address**:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `http_addr` | string | `127.0.0.1:7878` | TCP listen address for the HTTP/control API |
| `advertise_url` | string | unset | Publicly reachable URL advertised to clients (e.g., `https://holon.example.com`) |
| `callback_base_url` | string | derived | Base URL for same-host webhook callbacks and Web GUI OAuth callbacks |

`advertise_url` is the URL remote clients (CLI, Web GUI) use to reach the
daemon. Set it when the daemon is behind a reverse proxy, tunnel, or on a
different network interface than the default localhost address.

`callback_base_url` is always derived from the listen port as
`http://127.0.0.1:<port>` unless overridden via the
`HOLON_CALLBACK_BASE_URL` environment variable. This keeps same-host
webhook callbacks working even when `advertise_url` is set to a remote
address.

**Beta** (since `v0.66.0-beta.20270101`): Web GUI OAuth Authorization Code +
PKCE login also uses `<callback_base_url>/oauth/callback` as a fixed redirect
URI. Because that redirect must be reachable and identifiable from a browser,
set `HOLON_CALLBACK_BASE_URL` to a deployer-configured non-loopback HTTPS URL
and pre-register `<HOLON_CALLBACK_BASE_URL>/oauth/callback` with the OAuth
provider. When `callback_base_url` is loopback-only or not HTTPS, the Web GUI
reports the reason and directs you to configure an HTTPS callback base URL or
run `holon config credentials oauth login` on the Holon host.

## Authentication and API Security

Holon enforces session lifetimes and optional CSRF protection for HTTP endpoints:

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `auth.session.idle_ttl_seconds` | positive_integer | `604800` (7 days) | Idle session lifetime before re-authentication is required |
| `auth.session.absolute_ttl_seconds` | positive_integer or null | `null` | Absolute session lifetime; null means sessions only expire on idle timeout |
| `api.csrf.trusted_origins` | string_list | `[]` | Allowed HTTP origins for cookie-authenticated mutating requests. Empty disables the Origin guard; same-origin is always trusted; wildcards are rejected |

### Session Inactivity Policy

Authenticated Web GUI and native client sessions expire after 7 days of inactivity by default. Any valid request refreshes the idle timer up to the optional `auth.session.absolute_ttl_seconds` ceiling.

### Cookie Origin Guard

When your deployment serves cookie-authenticated sessions across origins, populate `api.csrf.trusted_origins` with exact trusted origins (e.g. `["https://app.example.com"]`). Unsafe mutating requests (`POST`, `PUT`, `DELETE`, `PATCH`) with session cookies must present an exact matching `Origin` header. Requests without an Origin or with an unlisted origin fail closed with HTTP 403.
