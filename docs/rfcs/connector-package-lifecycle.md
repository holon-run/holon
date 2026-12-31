---
title: RFC: Connector Package Install And Instance Lifecycle (Store, Import, Multi-Protocol Packages)
date: 2026-12-15
status: accepted (stages 2, 3, and 5 of #5351; extended in #5790 for Remote MCP, GraphQL, and JSON-RPC)
---

# RFC: Connector Package Install And Instance Lifecycle

## Summary

The Holon host installs connector packages from the catalog published by
[stage 1](./connector-catalog.md), stores them under `$HOLON_HOME`, and
switches connector instances between installed versions through an explicit,
audited transaction. This RFC covers stage 2 of
[#5351](https://github.com/holon-run/holon/issues/5351): shared discovery,
download, integrity and compatibility checks, package storage, the
package → instance → credential profile → agent binding separation, version
locking, offline and corrupted-copy behavior, reference-checked uninstall, and
upgrade/rollback with diffs, re-confirmation, atomic commit, and old-version
retention.

It also covers the stage 3 custom schema import and secret-free export
([#5455](https://github.com/holon-run/holon/issues/5455)) and stage 5 MCP stdio
packages—declaring literal `command` and `args`, reusing the standard MCP stdio
launch/session/invocation chain, explicit launch approval, and lifecycle rules
([#5460](https://github.com/holon-run/holon/issues/5460),
[#5509](https://github.com/holon-run/holon/issues/5509)).

The GUI panel (stage 4) remains out of scope. Source spec: issue #5351 and
the "规格定稿 · A" and "拆分口径" comments (2026-12-14/15, jolestar).

## Discovery and trust boundary

- The built-in catalog origin is the only trusted source:
  `https://holon.run`, index at `/connectors/index.json` (index schema v1
  from stage 1). `HOLON_CONNECTOR_CATALOG_ORIGIN` is a development and test
  override: HTTPS anywhere, or HTTP on loopback only.
- The catalog client does not follow redirects and uses bounded connect and
  read timeouts. Size caps bound the fetched index (8 MiB), one package file
  (32 MiB), and one package in total (64 MiB, at most 256 files).
- The catalog distributes declarative data only. Index, manifests, and lock
  files never contain credentials.
- No separate signing infrastructure. The first fetch trusts the built-in
  HTTPS origin; per-file SHA-256 digests from the index protect integrity
  after the first fetch and pin repository content, not the website itself.
- Index consumers tolerate unknown future branches while keeping all other
  checks strict (#5790, Solution A): top-level and connector-level common fields,
  global `id` uniqueness (including skipped entries), and non-empty valid
  discriminators (`protocol`, plus a consistent `transport` across all versions
  of an `mcp` id) are validated before dispatch. An entry with an unknown
  `protocol` or a consistent-but-unknown `mcp` `transport` is skipped without
  decoding branch-specific fields; listing an all-unknown index returns an empty
  list with an upgrade notice, and directly querying or installing an
  unsupported `id` fails explicitly with zero downloads, launches, credential
  sends, or fallbacks. This client build supports five branches:
  - `openapi3` (`none`, `bearer`, `basic`, or `headers`; capabilities subset of
    `{http, openapi3}`)
  - `mcp` + `transport: stdio` (exact `{mcp, mcp-stdio}`)
  - `mcp` + `transport: streamable_http` (`none` or `bearer`; `permissions: [tools]`;
    exact `{mcp, mcp-streamable-http}`)
  - `graphql` (`none` or `bearer`; exact `{http, graphql}`)
  - `jsonrpc` (`none` or `bearer`; version-local OpenRPC JSON `apiSchema`;
    exact `{http, jsonrpc}`)
  Unknown auth types, invalid capabilities, mixed transports on one `id`, and
  corrupted manifests or locks are always rejected.
- `/connectors/index.json` keeps `schema: 1` with a single non-empty
  `connectors` array where every entry declares its `protocol` explicitly; a
  top-level `mcp` array, per-version protocol switching, or same-id MCP
  transport switching is rejected.

## Package store

- Installed packages live at
  `$HOLON_HOME/connector-packages/{official,custom}/<id>/<version>/`. The
  install path decides the source; a manifest never declares its own origin.
  Catalog installs always land in `official`; every import entrance lands in
  `custom`. Same-name ids across the two stores coexist.
- Each version directory holds the downloaded package files plus a local
  `package-lock.json` that pins the schema version, source, origin, id,
  exact version, name, summary, protocol, target base URL, auth type,
  required capabilities, and the per-file path, byte size, and SHA-256
  digest recorded in the index.
- The lock file is the version lock: an instance references one exact
  version, and the runtime resolves it only through the local store.
- Installation stages into a temporary directory beside the target,
  verifies every file against the index, writes the lock, and then renames
  the staged directory into place. A partially written package is never
  visible in the store.
- A released version is immutable: installing the same version with the same
  digests is an idempotent no-op, and installing the same version with
  different digests is rejected instead of overwritten.

## Custom import and export (stage 3)

- `holon config connector import` ingests a custom OpenAPI 3 document
  through one of three entrances: a host-local file, a pasted document
  (stdin), or an anonymous HTTPS URL. All three share the stage-1 document
  validator and the stage-2 package lifecycle; the import path decides the
  `custom` source.
- The import request supplies the package id, exact three-part version,
  base URL, and auth (`none` or `bearer` only; official packages keep
  `basic` and `headers`). The host completes the stage-1 `connector.yaml`
  manifest from the request, defaulting the display name and summary to the
  document's `info.title` and `info.description`, and saves the full local
  document copy beside it with a digest lock. Released versions are
  immutable here too: re-importing the same content is a no-op, and the same
  version with different content is rejected — changes import as a new
  version.
- The document must be a single OpenAPI 3 document with at least one
  operation carrying an `operationId`. Every `$ref` must be an in-document
  JSON pointer; an external reference is rejected with its document
  position, and no external file or network resource is ever read.
- The URL entrance follows the host outbound rules — HTTPS anywhere, plain
  HTTP on loopback only — and rejects URLs with embedded credentials. The
  fetch is anonymous, bounded by the shared catalog client's timeouts and
  the per-file size cap, and never follows redirects. Query parameters and
  fragments serve the single fetch only: the persisted lock origin, audit
  entries, and error messages carry a sanitized URL (no userinfo, query, or
  fragment).
- Importing grants nothing. Registering an instance, configuring its
  credential profile, and binding an agent remain the separate stage-2
  steps, reusing the same switch confirmations, rollback, and
  reference-checked uninstall.
- A registered instance ID cannot be re-pointed: saving a package transport
  over an existing instance with a different package reference (source, id,
  or version — or a non-package transport) is rejected. Same-name custom and
  official packages coexist, and a custom package instance takes a new
  instance ID instead of taking over the old configuration or bindings.
- Version switches of a custom instance never consult the catalog: `upgrade`
  and `rollback` both resolve the target from the imported versions in the
  local store, with the same diff, confirmation, and atomic commit rules as
  official switches.
- `holon config connector export` writes the secret-free declarative files
  of an installed package (manifest and document) into a new directory for
  contribution. The package is re-verified first; the local lock file,
  credential profiles, grants, and bindings are never exported.

Stage 3 adds the control-plane routes
`POST /control/connector-packages/import` and
`GET /control/connector-packages/{source}/{id}/{version}/export`, with the
CLI entry points `holon config connector import` (`--file`, `--stdin`, or
`--url`), `holon config connector export ID --version V [--source custom]
--out DIR`, and `holon config connector add --package ID@VERSION --source
custom` to register an instance from an imported package.

## Instance lifecycle and the four separate steps

1. **Install** the package. This grants nothing: no instance, no credential
   profile, and no agent binding.
2. **Configure credentials if required** in the host credential store.
   A `bearer` package requires a `bearer_token` profile with only a token,
   not Basic, OAuth, extra fields, or custom headers. A legacy target binding
   may remain on the profile; only the verified package determines the request
   target and mapping. Retries never write package templates to the store.
   A `none` package must not reference a profile.
   For `basic` and `headers`, use an `api_key` profile containing the requested
   values. The host checks the complete declaration against the pinned
   `connector.yaml`, not just the type. Type-only v1 locks remain
   valid for `none` and `bearer` only.
3. **Register the instance** with the `package` transport
   (`source`, `id`, exact `version`), referencing the profile by name only.
   Instance save, switch commit, and runtime credential reads (including
   same-name rotations) check the actual profile against the verified target
   lock. Save and switch hold the credential store lock through commit when
   reading a profile. While a runtime credential update awaits successful
   reload, package requests using that profile fail before dispatch rather
   than sending the previous token to a potentially new target.
   A confirmed switch to `none` clears the instance reference without
   deleting the shared profile.
4. **Bind the agent explicitly** to the instance, naming the granted tools
   and events. Only an explicit binding makes a tool callable.

The runtime reads a package-backed instance only through its locked local
definition. A missing or corrupted package is an explicit error; the runtime
never falls back to the catalog origin and never re-downloads implicitly.

## Offline and corrupted copies

- Every load re-hashes every declared file against the lock and requires an
  exact file set. A missing file, a changed digest, an unexpected extra file,
  or a symlink inside the package directory is an explicit error.
- The regenerable schema cache is disposable: clearing it and restarting
  still loads the installed package, with zero requests to the catalog
  origin.
- A corrupted copy is reported as such and never repaired from the origin;
  the operator reinstalls the package explicitly.

## Upgrade and rollback

- Both operations are explicit per instance and always run in two phases.
- The **plan** phase stages and verifies the target — from the catalog for an
  upgrade, from the local store for a rollback — and returns the diff
  without changing anything: target address change, auth type change,
  operations added, removed, or changed, operations an existing binding would
  newly cover, grants that become inert, and the affected bindings.
- The **commit** phase requires `confirm`. It re-verifies the target under the
  package gate, installs it atomically, and then recomputes the diff under
  the configuration write lock before saving. The enforced diff therefore
  describes exactly the bytes that get installed.
- A commit request that misses a required confirmation is rejected before the
  target package is installed, so a refused upgrade leaves the package store
  unchanged and no half-installed target version behind.
- HTTP previews display both targets and auth mappings. Changes alone do not
  require extra confirmation or replacing the instance's profile ID. The ID
  must be explicitly supplied if required and the current profile is missing
  or incompatible. Preview flags this as `confirmations_required.credential`;
  commit rechecks the values under lock. Anonymous targets drop the reference. As before,
  every new operation an existing binding would cover — including operations
  covered by a wildcard grant — must be confirmed item by item.
- A rejected confirmation, a failed verification, or a concurrent change
  leaves the old version active and the configuration untouched. The old
  package stays in the store, so an explicit rollback can restore it; a
  rollback never revives a revoked binding.

## Uninstall

- Removing a package version is refused while any connector instance still
  references that exact source, id, and version, whether or not the instance
  is enabled. The error names the referencing instances.
- Uninstall removes only that version directory. It never deletes credential
  profiles, other instances, or other packages.

## MCP stdio packages and shared stdio execution (stage 5)

Stage 5 ([#5460](https://github.com/holon-run/holon/issues/5460), updated by
[#5509](https://github.com/holon-run/holon/issues/5509)) extends the official
package store and lifecycle to `protocol: mcp` + `transport: stdio` packages
while keeping stage 3 custom import strictly OpenAPI-only:

- **Auditable configuration templates, not host-managed executables.** The
  Registry distributes reviewable, versioned configuration templates and does
  not manage MCP server installation, local binary directories, a bundled Node
  runtime, or executable SHA-256 trust tables. An official `mcp` + `stdio`
  manifest declares a non-empty literal `command`, a string array `args` (no
  shell string assembly, no secret or user-input interpolation, and exact
  three-part version pins for package runners such as `npx`/`uvx`), typed
  `config` fields and `credentials` slots with requiredness and declared child
  `env` targets, and required MCP `permissions` (`tools`, `resources`,
  `prompts`). Source, version, per-file SHA-256 digests, and local lock
  verification remain unchanged.
- **Incompatible legacy `plugin` definitions fail closed.** OpenAPI packages
  remain compatible with older clients. Legacy MCP definitions or local locks
  using `plugin.id`/`plugin.version` fail closed with an explicit prompt to
  uninstall and reinstall an updated version; the host never guesses commands,
  silently rewrites definitions, or carries over prior launch approvals.
- **One shared stdio execution path.** Once resolved from its verified local
  package lock, a Registry MCP stdio instance shares the exact same stdio
  endpoint builder, process launch, temp-dir isolation, session pool,
  handshake, discovery, and tool invocation chain as a manual `stdio` MCP
  instance. Dependencies are handled by system tools as declared; missing
  runtime commands and dependency-fetch/offline-cache failures produce distinct
  diagnostics without silently switching versions. Local definitions still load
  when the catalog origin is offline, though first-time external package
  fetches are not guaranteed offline.
- **User- or operator-decided trust and separated lifecycle steps.** Before
  launch approval, both CLI (`holon config connector show <id>`, `catalog`,
  `installed`) and GUI expose the source, exact `command`, itemized `args`,
  typed config and credential-slot `env` mappings (never secret values),
  permissions, and an explicit warning that launching may access the network
  and execute local code. Browsing, installing, and configuring never spawn a
  subprocess, fetch runtime dependencies, or grant agent tools.
- **Staged configuration, explicit launch approval, and revocation.**
  Operators may register and configure an MCP package instance step by step
  (`add --package ID@VERSION [--config KEY=VALUE] [--credential PROFILE]`) with
  `allow_launch: false`, while rejecting raw `--env` overrides, unknown config
  keys, invalid types, and HTTP-bound or OAuth credential profiles.
  `PUT /control/connectors/{connector_id}/launch-approval`
  (`holon config connector approve-launch <id> [--revoke]`) verifies the local
  package lock, manifest shape, all required typed config fields, and all
  required credential slots before setting `allow_launch: true`; runtime launch
  re-verifies the same invariants before every connect. Changing `command`,
  `args`, `config`, `credential_profile`, credential mapping, or permissions
  cannot carry over prior launch approval, and revoking approval evicts active
  pooled sessions. Agent tool authorization remains independent, with no new
  caller restriction.
- **Credential isolation.** MCP stdio packages reference independent host
  credential profiles by ID and inject only declared `config[].env` and
  `credentials[].env` targets into the child process alongside the necessary
  system runtime environment. Reserved OS/loader/proxy env vars cannot be
  targeted, arbitrary env overrides and unrelated secrets are never passed, and
  secrets never appear in definitions, arguments, logs, previews, or exports.
- **Upgrade, rollback, offline, and uninstall.** Switching an MCP package
  version reports `command_change` (exact `from_command`/`from_args` vs
  `to_command`/`to_args`), `permissions_change`, `credential_slots_change`
  (including `env`/requiredness mapping changes), `config_change`, and affected
  `bindings`. Changes to command/args, permissions, or credential mapping
  require explicit confirmation (`confirm_command` + `confirm_args`,
  `confirm_permissions`, `confirm_credentials`, and `confirm_bindings` for
  every affected agent). Any switch that changes command/args, config,
  credential mapping/profile, or permissions resets `allow_launch` to `false`
  and evicts active sessions. Rejected confirmations or validation failures
  leave the previous version and authorization boundary intact. When the
  catalog origin is offline, installed local definitions continue to load with
  zero origin requests; uninstalling a version removes only that version
  directory and preserves shared credential profiles and other instances.

## Remote MCP, GraphQL, and JSON-RPC packages (#5790)

Issue [#5790](https://github.com/holon-run/holon/issues/5790) extends official
catalog packages and the instance lifecycle to three remote protocol branches
while keeping custom import OpenAPI-only:

- **Explicit distinction between Remote MCP and MCP stdio.** Package-backed
  instances persist `protocol` (`openapi3`, `mcp`, `graphql`, or `jsonrpc`;
  omitted legacy instances remain `openapi3`) and, for `mcp` packages,
  `mcp_transport` (`stdio` or `streamable_http`; omitted legacy MCP instances
  remain `stdio`). Runtime dispatch, launch-approval gates, session isolation,
  and UI views distinguish `mcp` + `streamable_http` from `mcp` + `stdio` rather
  than checking `protocol == mcp` alone.
- **Remote MCP (`mcp` + `streamable_http`).** Targets the locked `baseUrl`
  through the shared Streamable HTTP MCP client, preserving the endpoint path.
  Declares `permissions: [tools]`, `auth.type: none | bearer | oauth`, and exact
  `{mcp, mcp-streamable-http}` capabilities. Forbids `command`, `args`, `env`,
  `config`, `credentials` slots, local subprocess launch, and the `allow_launch`
  / `approve-launch` workflow. Event subscriptions remain excluded for Remote
  MCP packages (`permissions: [tools]` only). `bearer` requires a token-only
  `bearer_token` profile and preserves MCP's rejection of HTTP-bound
  (`http_binding`) credential profiles.
- **Official Remote MCP OAuth Device Code fallback (#6058).** Installed
  `official` Remote MCP (`mcp` + `streamable_http`) packages with `auth.type:
  oauth` may optionally declare `auth.deviceCode: { issuer,
  deviceAuthorizationEndpoint }` inside the digest-pinned `connector.yaml`
  manifest (projected back to `{ "type": "oauth" }` in `/connectors/index.json`
  so older index consumers remain compatible). Both URLs must be public HTTPS
  without userinfo, query, fragment, or local/internal/non-public IP targets,
  and custom packages can never claim this capability. At login time:
  - A valid discovered `device_authorization_endpoint` always takes precedence.
  - Package fallback is used only when discovery succeeds with a verified
    `issuer` matching `auth.deviceCode.issuer` exactly, server metadata omits
    `device_authorization_endpoint` and does not exclude
    `urn:ietf:params:oauth:grant-type:device_code`, and the package lock/source
    integrity verifies. `GET .../oauth/device` is discovery-only (never
    registers or contacts the fallback endpoint); `POST .../oauth/device/start`
    re-validates the exact same rules and enforces connect-time public-IP DNS
    resolution, IP pinning, and no redirects before client registration or
    contacting the fallback endpoint. Token, registration, and resource
    endpoints are never overridden or guessed by hostname.
  - Shared dynamic client registration (`Provider::identity`) sends
    `response_types: ["code"]` for Device Code only when a valid
    registration-only `registration_redirect_uri` is supplied and discovered
    `response_types_supported` explicitly includes `"code"` (keeping `[]`
    otherwise, with public client `none` auth, `device_code` + `refresh_token`
    grants, single attempt, no callback listener, and redacted errors).
  - Scoped defaults (`mcp` scope when advertised and registration-only loopback
    URI `http://127.0.0.1:8765/callback` when `"code"` is advertised) apply
    only to verified official Remote MCP OAuth packages matching their
    `auth.deviceCode` declaration, without widening scopes or changing
    registration behavior for other packages and without adding `client_id`,
    secret, or arbitrary endpoint inputs to the GUI or start API.
- **Web GUI OAuth Authorization Code + PKCE flow (#6132).** For installed
  `auth: oauth` packages whose authorization server does not support Device
  Code but supports Authorization Code + PKCE (`S256`) with public dynamic
  client registration (such as `membase-mcp`), the control plane exposes
  control-authenticated `GET .../oauth/authorization-code`, `POST
  .../oauth/authorization-code/start`, and `POST
  .../oauth/authorization-code/complete` endpoints backed by the shared CLI
  headless PKCE state machine (`$HOLON_HOME/oauth_sessions`, shared
  `CredentialStoreLock`, 15-minute TTL, single-use consumption before token
  exchange, and `$HOLON_HOME/credentials.json`). Remote GUI sessions derive
  `redirect_uri` exclusively from the host's deployer-configured non-loopback
  HTTPS `callback_base_url` plus `/oauth/callback`; browser `Host`/`Origin`,
  GUI request payloads, and package manifests can never supply or override it,
  loopback/non-HTTPS `callback_base_url` values are rejected with stable
  diagnostics and configuration guidance, and no unauthenticated callback
  endpoint persists credentials.
- **GraphQL (`graphql`).** Targets the locked `baseUrl` through the shared
  GraphQL HTTP adapter with structured variable enforcement (raw `_select`
  overrides remain rejected). Declares `auth.type: none | bearer` and exact
  `{http, graphql}` capabilities, with no `apiSchema` or second discovery URL.
  Introspection may send the bound bearer credential to the locked `baseUrl`
  just like manual GraphQL; clients surface this clearly in configuration and
  switch views.
- **JSON-RPC (`jsonrpc`).** Targets the locked `baseUrl` through the shared
  JSON-RPC/OpenRPC adapter using only the verified version-local OpenRPC JSON
  document (`apiSchema`, pinned by digest in `package-lock.json`). Rejects
  external `$ref`, path traversal, and `servers` entries whose resolved endpoint
  (origin and path) differs from `baseUrl`. Discovery and
  invocation always reuse the verified local document and never fetch a remote
  schema or fall back to online discovery.
- **Upgrade, rollback, dynamic-toolset confirmation, and cache/session
  invalidation.** Version-switch previews report target, auth, schema/description
  changes, and affected bindings. JSON-RPC diffs static OpenRPC methods and
  requires item-by-item `allow_operations` confirmation for newly covered
  methods. Dynamic-toolset branches (GraphQL and Remote MCP) explicitly mark
  `tools_unknown: true` instead of treating unknown toolsets as unchanged, and
  require explicit `confirm_bindings` confirmation for every affected bound
  agent whenever active bindings exist (reusing existing wildcard access
  semantics without adding default grants). Switching versions, changing
  instance credentials, or rotating a referenced credential profile invalidates
  pooled sessions and local discovery caches so neither sessions nor cached
  discoveries are reused across versions or identities.

## Control-plane and CLI surface

For a package with named headers, install the exact version, stop the local
daemon, then pipe **values only** from a trusted secret source:

```sh
secret-source | holon config credentials --offline set billing-v2 \
  --kind api_key --package example@2.0.0 --fields-json-stdin
```

`secret-source` stands for an external command that emits a JSON
object with `fields` keyed by the declared field names, or `username` and
`password` for Basic. The host reads the installed official package, not a
mapping from the pipe. It displays the target and mapping but stores only the
values. Start the daemon and explicitly select the profile when adding the
instance. Different instances may reuse that ID. A rotation affects every
reference; incompatible values fail before sending. Saving a profile does not
create an instance or authorize an agent.

- Control-plane routes:
  `GET /control/connector-packages/catalog`,
  `POST /control/connector-packages/install`,
  `GET /control/connector-packages`,
  `DELETE /control/connector-packages/{source}/{id}/{version}`,
  `PUT /control/connectors/{connector_id}/launch-approval`,
  `POST /control/connectors/{connector_id}/upgrade`, and
  `POST /control/connectors/{connector_id}/rollback`.
- CLI entry points: `holon config connector catalog`, `install`, `installed`,
  `uninstall`, `approve-launch`, `upgrade`, and `rollback`, plus
  `holon config connector add --package ID@VERSION [--config KEY=VALUE]` to
  register an instance.
- The GUI reuses these host operations in stage 4; the CLI is the first
  consumer and defines no separate state.

## Concurrency

- One gate per package serializes install, uninstall, and version switches
  that touch the same package, so a package cannot be removed while an
  instance registers or switches to it.
- The configuration write lock re-reads the instance and the bindings during
  the commit. A version or binding change since the plan invalidates the
  reviewed diff and the commit is refused.

## Non-goals

- GUI panels and dual-endpoint consistency (stage 4, #5456).
- Real official MCP plugin presets (stage 6, #5461).
- Third-party plugin marketplaces, remote command execution, or automatic
  executable downloads.
