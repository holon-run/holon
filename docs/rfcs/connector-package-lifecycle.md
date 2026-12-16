---
title: RFC: Connector Package Install And Instance Lifecycle (Stage 2 — Package Store, Version Switching)
date: 2026-12-15
status: accepted (stage 2 of #5351)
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

The GUI panel and custom schema import are stages 3 and 4 and are explicitly
out of scope here. Source spec: issue #5351 and the "规格定稿 · A" and
"拆分口径" comments (2026-12-14/15, jolestar).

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
  being silently skipped. This client build supports `openapi3` with `none`,
  `bearer`, `basic` or `headers` auth and the `http` and `openapi3` capabilities.

## Package store

- Installed packages live at
  `$HOLON_HOME/connector-packages/{official,custom}/<id>/<version>/`. The
  install path decides the source; a manifest never declares its own origin.
  Stage 2 installs from the official catalog only; custom imports are stage 3.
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
  `POST /control/connectors/{connector_id}/upgrade`, and
  `POST /control/connectors/{connector_id}/rollback`.
- CLI entry points: `holon config connector catalog`, `install`, `installed`,
  `uninstall`, `upgrade`, and `rollback`, plus
  `holon config connector add --package ID@VERSION` to register an instance.
- The GUI reuses these host operations in stage 4; the CLI is the first
  consumer and defines no separate state.

## Concurrency

- One gate per package serializes install, uninstall, and version switches
  that touch the same package, so a package cannot be removed while an
  instance registers or switches to it.
- The configuration write lock re-reads the instance and the bindings during
  the commit. A version or binding change since the plan invalidates the
  reviewed diff and the commit is refused.

## Non-goals (stage 2)

- Custom schema import from a file, paste, or URL, and the local custom
  package source (stage 3).
- GUI panels and dual-endpoint consistency (stage 4).
- Executable plugins or downloaded commands.
