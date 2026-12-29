---
title: RFC: Connector Catalog (Definitions, Validation, Website Publication)
date: 2026-12-15
status: accepted (stage 1 of #5351; extended in #5460 for MCP stdio, #5790 for Remote MCP, GraphQL, and JSON-RPC, and #5806 for business categories and filtering)
---

# RFC: Connector Catalog

## Summary

Holon maintains a declarative connector catalog in the main repository under
`connectors/` and publishes it with the docs site. Clients discover, download,
and install definitions from the website; the runtime only ever reads local,
locked definitions. This RFC covers stage 1: the on-disk contract, CI
validation, and website publication. Installation, import, and GUI/CLI
integration are later stages of [#5351](https://github.com/holon-run/holon/issues/5351).

Source spec: issue #5351 and the "规格定稿 · A" and "拆分口径" comments
(2026-12-14/15, jolestar).

## Repository contract

- `connectors/connector.schema.json` is the normative JSON Schema for the
  manifest format (format version 1).
- Each `connectors/<id>/<version>/` package is self-contained:
  `connector.yaml` (manifest), a description file, an OpenAPI 3 document, and
  an optional icon. The manifest declares id, version, name, summary,
  protocol, base URL, API schema path, auth type, and required client
  capabilities. It never contains credentials, executable code, or commands.
- `scripts/validate-connectors.py` enforces the contract without third-party
  dependencies: identity (manifest id/version equal the directory names),
  path safety (no symlinks, traversal, or undeclared files), reference
  completeness, OpenAPI 3 shape (one or more operations with operationIds),
  and a credential-name denylist. YAML files are parsed by the restricted
  subset parser in `scripts/yaml_subset.py`.
- Immutability: with `--base <ref>`, every `connectors/<id>/<version>/` file
  present at the base ref must exist byte-identically at HEAD. CI runs this
  against the PR base branch tip, so historical versions cannot be edited or
  deleted and a same version can never be re-published with different
  content. Fixes ship as new versions. Root-level files
  (`connector.schema.json`, `README.md`) may evolve. One deliberate, narrow
  migration exception ([#5706](https://github.com/holon-run/holon/issues/5706))
  allowlists deleting the superseded `0.1.0` directories of the four official
  AgentInbox MCP connectors once replaced by newer versions, without relaxing
  general historical-version immutability.
- The comparison base is the base branch tip rather than the merge-base.
  This is equivalent for versioned files because they are immutable once
  merged, and it keeps CI independent of merge-base availability.

## Website publication

`docs/website/.tools/build-connector-catalog.py` re-validates the catalog,
then renders into the isolated content root:

- `/connectors/` — bilingual, searchable directory page
- `/connectors/<id>/` — bilingual service detail page (versions, target,
  auth, capabilities, operations, fixed-resource digests)
- `/connectors/index.json` — index schema version 1; each version lists
  protocol, base URL, auth, required capabilities, and per-file paths
  with byte sizes and SHA-256 digests. `connectors/index.schema.json`
  declares the v1 field set. Every `files[].path` is relative to the
  index's `basePath` (`/connectors/`), not to the site root; resolve a
  file as `origin + basePath + path`. Versions are listed in ascending
  semantic order (numeric major.minor.patch compare), so the last entry
  is the latest version. `description` is the version-local path of the
  human-readable description file, and `sourcePath` is the
  repository-relative path of the version's sources at the pinned SHA.
- `/connectors/<id>/<version>/<file>` — byte-identical fixed resources
- `/connectors/icons/<id>.png` — byte-identical catalog-level service logos
  from `connectors/icons/<id>.png`. Logos are presentation metadata outside
  immutable version directories; directory and detail pages reference them
  with empty alt text, and connectors without one fall back to protocol icons
  in clients. `index.schema.json` reserves an optional connector-entry
  `icon` field (`icons/<id>.png`); the runtime also resolves that canonical
  path by convention so catalogs can omit the field.

The site builds from a clean checkout: no state from a previous deployment or
an external registry is required, and old versions remain downloadable
because they are still in the repository. `check-connector-bundle.mjs`
verifies the generated Worker actually serves every indexed file with the
recorded size and digest, that both locale pages render, and that the
directory page is present in the search index.

## Protocol partition and MCP stdio definitions (stage 5)

Stage 5 ([#5460](https://github.com/holon-run/holon/issues/5460)) extends
the on-disk contract and the website publication to a second protocol.
Schema v1 was never released and has no real users, so the published index
keeps a single protocol-branched list with no compatibility fallback
(operator ruling of 2026-12-16).

- `protocol: mcp` + `transport: stdio` manifests declare a non-empty literal
  `command`, a string array `args` (passed verbatim without shell parsing or
  secret/user interpolation), typed `config` fields and `credentials` slots
  with requiredness and declared child-process `env` targets, and required MCP
  `permissions` (`tools`, `resources`, `prompts`). They carry no OpenAPI
  document, no `baseUrl`, and no `auth`. When an official preset invokes a
  package runner (such as `npx` or `uvx`), the referenced package must pin an
  exact three-part version rather than a floating tag. Immutability (`--base`),
  per-file digests, and the local lock are reused unchanged.
- Template hygiene and legacy rejection: the catalog distributes auditable,
  versioned configuration templates only—not executable bundles, download URLs,
  shell scripts, or arbitrary environment maps. Manifest, config, and
  credential-slot key sets are closed; shell interpreters (`sh`, `bash`, `cmd`,
  `pwsh`, etc.), template placeholders (`{{...}}`) inside `command`/`args`,
  reserved OS/loader/proxy `env` targets, floating package versions, and legacy
  `plugin`-based MCP manifests fail with an explicit error. Catalog validation
  and the isolated build spawn zero subprocesses; git is used only by the CLI
  history mode and the release SHA lookup.
- Index contract: `/connectors/index.json` keeps schema v1 with a single
  non-empty `connectors` array; every entry declares its `protocol`
  explicitly (`openapi3` or `mcp`), version entries follow the entry
  protocol, and there is no top-level `mcp` array, no dual index, and no
  compatibility fallback. A connector id keeps one protocol across all
  versions, so switching protocol requires a new id; the validator rejects
  a same-id protocol switch and the generator fails the build on one.
  Required capabilities are closed per protocol: `openapi3` may require
  only `http`/`openapi3`, `mcp` requires exactly `mcp` and `mcp-stdio`.
  The official whole-site build additionally rejects an MCP-only catalog
  (at least one OpenAPI entry is a content rule, not a schema limit),
  while a single protocol may still express a pure MCP directory.
- The directory and detail pages render both protocols, partitioned by
  protocol headings when the catalog is mixed, and the bundle check
  verifies MCP pages and per-file sizes and SHA-256 digests exactly like
  the OpenAPI view.
- Real plugin presets migrate in stage 6. Until then MCP definitions exist
  only as isolated fixtures inside the CI tests: fake plugin ids, fake
  credential slot names, no network target, no executable, no subprocess.

## Multi-protocol expansion and forward compatibility (#5790)

Issue [#5790](https://github.com/holon-run/holon/issues/5790) (Solution A)
extends `formatVersion: 1` manifests and the single `schema: 1` index
(`/connectors/index.json`) to three additional remote protocol branches while
keeping the existing index URL and structure (no dual index):

| Branch | Required manifest fields (plus `auth`) | Exact capabilities | Tool discovery |
| --- | --- | --- | --- |
| Remote MCP | `protocol: mcp`, `transport: streamable_http`, `baseUrl`, `permissions: [tools]` | `mcp`, `mcp-streamable-http` | Runtime handshake, `tools/list`, and `tools/call` over the locked endpoint; forbids `command`/`args`/`env`/`config`/`credentials`, local launch, and `allow_launch` |
| GraphQL | `protocol: graphql`, `baseUrl` | `http`, `graphql` | Runtime introspection against the locked endpoint with structured variable restrictions; forbids `apiSchema` or a second discovery URL |
| JSON-RPC | `protocol: jsonrpc`, `baseUrl`, `apiSchema` (self-contained OpenRPC JSON, e.g. `openrpc.json`) | `http`, `jsonrpc` | Verified version-local OpenRPC JSON document (at least one valid method), pinned by file digest and local lock; forbids external `$ref`, path traversal, and `servers` entries whose resolved endpoint (origin and path) differs from `baseUrl`; never fetched online or fallen back |

- **Closed fields, auth, and identity**: all three new branches support only
  `auth.type: none | bearer | oauth` in v1 (`none` forbids a credential profile;
  `bearer` binds a token-only `bearer_token` profile on the instance; `oauth`
  binds a host-managed OAuth credential profile refreshed by the host). Official
  Remote MCP (`mcp` + `streamable_http`) `auth.type: oauth` manifests may also
  declare optional `auth.deviceCode: { issuer, deviceAuthorizationEndpoint }`
  (both strict public HTTPS URLs without userinfo, query, fragment, or
  local/private IP targets) in `connector.yaml` (#6058); `/connectors/index.json`
  projects `auth` back to `{ "type": "oauth" }` so older index consumers do not
  break while new clients verify the full declaration from the digest-pinned
  manifest. `baseUrl`
  is the full service endpoint preserving its path. Required capabilities must
  match the branch set exactly without duplicates. A connector `id` keeps one
  `protocol` across all versions, and an `mcp` `id` also keeps one `transport`
  across all versions. Unknown fields, cross-branch fields, and index/manifest/
  lock mismatches are rejected; clients never fall back to OpenAPI or stdio.
- **No endpoint probing and no forged static operations**: static validation,
  site builds, browsing, installation, reloads, and version-switch previews
  never contact service endpoints. The index publishes accurate endpoint, auth,
  capabilities, transport or schema file (`apiSchema`), and per-file digests;
  dynamic branches (Remote MCP, GraphQL, MCP stdio) never emit a forged static
  `operations` list. The lock pins the package definition, not a remote dynamic
  toolset.
- **Rollout (Solution A)**: to protect older clients that reject unknown
  protocols in `/connectors/index.json`, the three new protocol examples stay in
  isolated test fixtures in #5790 and are not added to the official `connectors/`
  directory in the same change. Maintainers control when new protocol packages
  are published after compatible clients ship; no temporary publication gate is
  added to code, build scripts, or CI.
- **Forward-compatible index consumption**: starting with #5790, future
  protocols or MCP transports under `schema: 1` use a distinct connector `id`,
  keep top-level and connector-level common fields unchanged, and place new
  branch fields inside version entries. Index consumers validate top-level
  structure, connector common fields, global `id` uniqueness (including skipped
  entries), and non-empty valid discriminator syntax (`protocol`, and for `mcp`
  a consistent `transport` across all versions) before dispatching. An entry
  with an unknown `protocol`, or an `mcp` entry with a consistent but unknown
  `transport`, is skipped without decoding branch-specific fields and does not
  affect listing, querying, installing, upgrading, or running known entries.
  When every entry in an index is unknown, listing returns an empty list with an
  upgrade notice; requesting or installing an unsupported `id` fails explicitly
  with zero downloads, launches, credential sends, or protocol fallbacks.
  malformed known branches still fail. The validator, website generator,
  manifests, locks, and install checks do not relax validation.

## Business categories and filtering (#5806)

Issue [#5806](https://github.com/holon-run/holon/issues/5806) (Option A) adds
use-case classification and filtering across the catalog contract, bilingual
website, runtime/HTTP/CLI, and Web GUI without introducing a second index,
hierarchy, database, or user-managed tag store:

- **Open string array with controlled official vocabulary**: `formatVersion: 1`
  manifests across all five protocol branches and `schema: 1` index
  `connectors[]` entries gain an optional `categories` array (1–3 distinct
  strings, 1–32 ASCII chars matching `^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$`;
  `null`, empty arrays, duplicates, invalid items, and implicit coercions are
  rejected). `categories` is never repeated on `versions[]` entries, never
  written into `package-lock.json`, and never used for permissions, trust, or
  execution decisions. Manifest integrity remains pinned by raw-byte SHA-256.
- **Vocabulary maintenance and extension**: `connectors/categories.json` is the
  single checked-in source of truth for stable category slugs, bilingual
  (`en` / `zh-CN`) labels, and default official-id mappings, shared at build time
  by the validator, website generator, Rust runtime, and Web GUI. Expanding the
  vocabulary requires only adding an entry to `connectors/categories.json`
  during package review without modifying JSON Schemas. Official validation
  enforces registered references, unique slugs, and no dangling `defaults` ids;
  consumers accept any syntactically valid unknown slug as plain text and allow
  filtering on it without rejecting the package or catalog.
- **Precedence and official-only fallback**: index generation takes explicit
  `categories` only from the highest semantic version manifest (matching
  `name`/`summary`), omitting the field when undeclared and never merging older
  versions. Installing a pinned older version never requires its manifest
  categories to match the latest catalog listing. Display consumers prefer
  explicit `categories`; only when an official-origin (`https://holon.run`)
  entry omits `categories` do they fall back by `id` to `defaults` in the
  display model. Third-party catalog origins and custom packages with colliding
  ids are never backfilled; unmatched entries remain uncategorized and visible
  under "All". Fallbacks never mutate `/connectors/index.json`, package files,
  locks, or cached raw payloads.
- **Display ordering (`displayOrder`)**: the registry's optional
  `connectors/categories.json` `displayOrder` array ranks connector ids by
  expected usage frequency for generated directory pages and the published
  `/connectors/index.json` array. Ranked ids keep their relative position; ids
  absent from the list stay sorted by `id` after the ranked block. The array is
  validated (known ids only, no duplicates); omitting it keeps pure `id` order,
  and third-party catalogs are never re-ranked by the official registry.
- **Publication compatibility boundary**: pre-#5806 clients strictly reject
  unknown keys on `/connectors/index.json` connector entries (unknown-protocol
  skipping does not ignore new common keys). Therefore existing published
  versions remain immutable, the current official `/connectors/index.json`
  retains its original key set, and the single index URL is preserved. New
  manifests carrying explicit `categories` are verified in isolated fixtures;
  maintainers independently choose when to begin publishing explicit
  `categories` in official manifests once the older-client support window has
  passed, without temporary CI publication bans.
- **Catalog-level icons follow the same boundary**: the optional `icon`
  connector-entry field is accepted by the new runtime and schema, but the
  official published index omits it so existing clients keep parsing.
  Website pages, the runtime catalog API, and the Web GUI resolve the
  canonical `icons/<id>.png` convention directly and fall back to protocol
  icons when an asset is absent.


## Trust boundary

- The catalog distributes auditable configuration templates only: no executable
  bundles, no download URLs, no arbitrary environment overrides, and no
  credentials. Trust for executing an MCP stdio command is decided by the user
  or authorized operator through explicit launch approval after inspecting the
  exact `command`, itemized `args`, env mappings, and permissions.
- No separate signing infrastructure. First fetch trusts the built-in
  website HTTPS origin; digests protect integrity after first fetch and pin
  the repository content, not the website itself.
- Compatibility is declared via `protocol`, `transport` (for `mcp`),
  `auth.type`, and `requires.capabilities`. Index consumers skip unknown
  `protocol` or consistent-but-unknown `mcp` `transport` entries without
  decoding branch-specific fields while rejecting direct requests for them;
  unknown `auth.type`, invalid capabilities, and malformed known branches are
  always rejected.

### Host-confirmed HTTP credential groups

The [catalog declaration](../../connectors/README.md#http-credential-declarations)
is a request, not authorization. `headers` is a closed mapping of sensitive
field names to request headers. OpenAPI format v1 manifests may interleave
public literal headers with those mappings (1–16 fields, each used once;
16 headers total). This does not extend manual bindings or other protocols.
The declaration cannot supply credential values or select an existing
profile. The instance explicitly references a host profile ID. The operator or
agent decides whether to reuse that ID across targets. There is no per-target
consent record. Clients display the actual target and full declaration,
including same-type mapping changes on upgrade and rollback. Installed packages
render only the verified package declaration, never stored templates.

The v1 index retains the dynamic subset in declaration order. On install,
verify the manifest digest, validate the full declaration, compare its dynamic
subset to the index and lock the complete declaration. Older clients therefore
read the same index but reject the extended manifest before publication.
Offline reload requires full equality. Literal changes are auth changes on
upgrade and rollback; review the full diff before confirming the switch.
Literal headers are not credential inputs. They cannot be supplied by callers
or declared as OpenAPI request header parameters, and must not follow a
redirect to a different origin.

Legacy
`http_binding` metadata still supplies the mapping for manual HTTP connectors
but its target does not restrict HTTP reuse. It remains incompatible with
non-HTTP consumers such as model providers, OAuth refresh and MCP.

Before discovery and invocation the runtime checks the whole group, including
static header conflicts. OpenAPI header parameters cannot shadow the mapping.
An exact match for a declared query or path parameter may share a package
header's name because its value is sent only in the URL.
OpenAPI and OpenRPC discovery fetch anonymously; operation requests use one
credential snapshot and the adapter's no-redirect origin guard. GraphQL
introspection currently uses the authenticated client, so HTTP header groups
are rejected there rather than sent for discovery. MCP cannot consume a bound
HTTP profile. Legacy unbound MCP templates and HTTP Basic/Bearer stay separate.

## Non-goals (stage 1)

- Client install/upgrade/uninstall logic and package storage (stage 2)
- custom schema import (stage 3)
- GUI integration (stage 4)
