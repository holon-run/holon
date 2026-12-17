---
title: RFC: Connector Package Install And Instance Lifecycle (Stages 2, 3, 5 — Store, Import, MCP stdio)
date: 2026-12-15
status: accepted (stages 2, 3, and 5 of #5351)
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
packages, host-owned trusted plugin resolution, explicit launch approval, and
lifecycle rules ([#5460](https://github.com/holon-run/holon/issues/5460)).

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
- Unknown protocol, auth type, or required capability is rejected instead of
  being silently skipped. This client build supports `openapi3` (with `none`,
  `bearer`, `basic`, or `headers` auth and `{http, openapi3}` capabilities) and
  `mcp` (`transport: stdio` with exact `{mcp, mcp-stdio}` capabilities).
- `/connectors/index.json` keeps `schema: 1` with a single non-empty
  `connectors` array where every entry declares its `protocol` explicitly; a
  top-level `mcp` array or per-version protocol switching is rejected.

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
   not Basic, OAuth, extra fields, custom headers, or a target binding.
   A `none` package must not reference a profile.
   For `basic` and `headers`, use a target-bound `api_key` profile. The host
   checks the complete declaration against the pinned `connector.yaml` and
   the local confirmation, not just the type. Type-only v1 locks remain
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
- A target address change must be confirmed with the new base URL, an auth
  declaration change with the new auth type (including `headers` to
  `headers`). Select an explicit matching profile when changing a bound
  target or mapping, or when moving to authenticated access, and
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

## MCP stdio packages and host-owned trusted plugin resolution (stage 5)

Stage 5 ([#5460](https://github.com/holon-run/holon/issues/5460),
[#5503](https://github.com/holon-run/holon/issues/5503)) extends the
official package store and lifecycle to `protocol: mcp` + `transport: stdio`
packages while keeping stage 3 custom import strictly OpenAPI-only:

- **Trust is decided by the host.** Only the client's built-in audited mapping
  resolves `(plugin.id, plugin.version)` into a fixed single-file JS entry
  name, SHA-256 entry digest, fixed startup arguments, required/optional
  typed config keys/types/values, permitted credential slot targets, and
  permitted MCP feature areas (`tools`, `resources`, `prompts`). Catalog data
  never carries commands, scripts, entry paths, download URLs, environment
  variables, or floating plugin versions.
- **Fail closed with zero subprocesses.** Unknown or untrusted plugins/versions,
  over-privileged config/credential/permission declarations, command-injection
  fields, tampered digests, missing local plugin binaries, or local plugin
  SHA-256 mismatches are all rejected with explicit errors and zero subprocesses.
  When a trusted local plugin is missing or corrupted, the error tells the
  operator to prepare the dependency independently; the host never downloads
  executable code or falls back to `npx -y`.
- **Separated lifecycle steps.** Browsing (`catalog`), installing (`install`),
  and configuring (`add --package ID@VERSION --config KEY=VALUE --credential PROFILE`)
  never launch the plugin or grant agent access. MCP package instances default
  to `allow_launch: false` and reject raw `--env` overrides.
- **Explicit launch approval.** `PUT /control/connectors/{connector_id}/launch-approval`
  (`holon config connector approve-launch <id> [--revoke]`) verifies the local
  package lock, audited plugin mapping, local plugin SHA-256 integrity, typed
  config, and credential profile before enabling launch (`allow_launch: true`).
  Editing `config` or `credential_profile` revokes prior launch approval.
  Revoking approval evicts active pooled sessions.
- **Credential isolation.** MCP stdio packages reference host credential
  profiles by name and inject only audited slots into audited child env targets.
  Credential profiles bound to an HTTP target (`http_binding` or custom HTTP
  `headers`) or OAuth profiles are explicitly rejected.
- **Dynamic tool discovery and grants.** After launch approval, `sync`,
  `list_tools`, and `call_tool` connect to the verified local plugin for MCP
  handshake and tool discovery. Unbound agents cannot list or call tools (zero
  subprocesses), and dynamically discovered tools never expand an agent's
  explicit grant list.
- **Upgrade, rollback, offline, and uninstall.** Switching an MCP package
  version reports `plugin_change`, `permissions_change`,
  `credential_slots_change` (including audited env-target changes),
  `config_change`, and affected `bindings`. Changes to plugin, permissions, or
  credential mapping require explicit confirmation (`confirm_plugin`,
  `confirm_permissions`, `confirm_credentials`, and `confirm_bindings` for
  every affected agent). Rejected confirmations, stale state, or missing/tampered
  target plugin binaries leave the previous version and authorization boundary
  intact. After restart or when the catalog origin is offline, installed local
  definitions and trusted local plugins continue to work with zero origin
  requests; missing or corrupted copies never fall back to the origin.
  Uninstalling a version removes only that version directory and preserves
  shared credential profiles and other instances.

### Trusted plugin local layout and Node runtime (stage 5, #5503)

Single-file MCP stdio plugins are located exclusively under the effective
Holon Home resolved by the running runtime, in one fixed plugin subdirectory:

```text
$HOLON_HOME/
└── mcp-plugins/                 # fixed trusted plugin store
    ├── node                     # operator-provisioned trusted Node runtime
    └── <plugin-id>/
        └── <exact-version>/
            └── <entry-file>     # e.g. plugin.js: the single audited JS entry
```

Reproducible path example for plugin `demo-plugin` at version `1.2.3` with
audited entry `plugin.js` and Holon Home `~/.holon`:
`~/.holon/mcp-plugins/demo-plugin/1.2.3/plugin.js`.

Provisioning steps (offline, no `npm`/`npx` involved):

1. Place the Node runtime binary at `$HOLON_HOME/mcp-plugins/node` as a
   regular executable file (no symlink). The host always spawns this exact
   absolute path; it never resolves Node through the instance or working
   directory `PATH` and never downloads a runtime.
2. Place each trusted single-file JS plugin at
   `$HOLON_HOME/mcp-plugins/<plugin-id>/<exact-version>/<entry-file>` with the
   exact bytes matching the SHA-256 digest locked in the host's audited
   mapping for that `(plugin-id, version)` pair. AgentInbox is expected to
   produce these self-contained single files (see
   holon-run/agentinbox#366); the host never fetches them.
3. The host composes entry paths only from the effective Holon Home plus
   validated audited-mapping components (plugin id, exact version, entry file
   name). Catalog data, instance parameters, and the process working
   directory never contribute path components.

The audited mapping locks, per `(plugin.id, plugin.version)`: the entry file
name (a single safe path component), the entry SHA-256, fixed startup
arguments, and the required/optional config and credential fields. The
verified file is exactly the single JS entry passed to the trusted Node
runtime at launch — the host never verifies one file and launches another.
The plugin id `node` is reserved for the trusted Node runtime file.

Before launch approval and again before every child process creation, the
host re-checks on disk that the trusted Node runtime exists as a regular
executable non-symlink file and that the plugin entry exists as a regular
non-symlink file whose parent directories are real non-symlink directories,
whose canonical path stays inside `$HOLON_HOME/mcp-plugins`, and whose bytes
still match the locked SHA-256. Missing files, symlinked entries or parent
directories, link escapes, non-regular files, and digest mismatches are all
rejected with explicit operator-facing diagnostics and zero subprocesses; the
host never switches versions, downloads replacements, or falls back to
`npm`/`npx`.

Child process contract for MCP stdio package launches:

- The program is the trusted Node absolute path; arguments are the audited
  fixed startup arguments followed by the resolved entry path, passed
  directly to the process without a shell.
- The audited env targets carry the validated config values and credential
  slot secrets, plus the private per-connector temp directory (`TMPDIR`).
- The host additionally forces a fixed deny-list of capability-changing
  environment names (`NODE_OPTIONS`, `NODE_PATH`, `HTTP_PROXY`,
  `HTTPS_PROXY`, `ALL_PROXY`, and their lowercase variants) to inert empty
  values, so values injected into the host process environment — Node module
  injection or outbound proxy switches — never take effect in the plugin
  child. Audited config or credential env targets may never use one of these
  names. The underlying stdio transport composes the child environment as
  the host process environment plus these overrides; plugin-relevant data
  flows only through the audited targets, and a forged `PATH` never
  influences program resolution because the program is always the absolute
  trusted Node path.
- Manual MCP instances (`transport: stdio` with an explicit `program`) are
  unaffected: they keep their own program resolution and env rendering.

Required vs optional validation:

- Config keys and credential slots marked required in the audited mapping
  must be declared by the package manifest; a manifest that omits a required
  declaration is rejected, so required fields cannot be bypassed by omission.
- Before launch approval and before every launch, required config keys must
  hold a value (instance value or manifest default) and required credential
  slots must be populated through a bound host credential profile. Errors
  name the missing key or slot without echoing secret values. Optional keys
  and slots may be omitted entirely.
- Editing instance `config` or the `credential_profile` binding still revokes
  a prior launch approval, and agent bindings/grants are approved
  independently of launch approval.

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
mapping from the pipe. Review the actual target and header templates on the
controlling terminal and type `yes` to save, or pass `--confirm-binding` for
non-interactive runs after verifying the profile, target, field mapping, and
`ID@VERSION` (for example after conversational confirmation with the user).
`--confirm-binding` skips only the terminal prompt and does not bypass target,
mapping, or package validation; omitting it without a controlling terminal
fails fast (exit `1`) without writing and prints a redacted retry command.
Start the daemon and explicitly select the profile when adding or switching the
instance. Use a separate profile for a changed mapping to keep rollback
possible. Saving a profile does not create an instance or authorize an agent.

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
