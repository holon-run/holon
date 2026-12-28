# Connector catalog

This directory holds Holon's declarative connector definitions. The official
website publishes them at `https://holon.run/connectors/` with a versioned
index, and clients (GUI and CLI) discover, download, and install them locally.
Contributing a new service does not require a new client release as long as
the existing client supports the declared protocol and authentication.

## Layout

```text
connectors/
  connector.schema.json     # manifest format schema (format v1)
  index.schema.json         # published /connectors/index.json schema (v1)
  categories.json           # controlled category vocabulary (EN/zh-CN), official default mappings, and displayOrder ranking
  icons/
    <id>.png                # optional catalog-level service logo (128x128 PNG, <= 64 KiB)
  <id>/
    <version>/              # stable three-part version, immutable once released
      connector.yaml        # manifest: id, version, protocol, [categories], baseUrl, auth, requires
      README.md             # human-readable description
      openapi.yaml          # single-document OpenAPI 3 API schema
      icon.png              # optional icon
```

## Rules (enforced by CI)

Run the validator locally before opening a PR:

```sh
python3 scripts/validate-connectors.py
python3 scripts/validate-connectors.py --base origin/main
```

- The manifest id and version must match their directory names.
- A released version is immutable: CI rejects edits to or deletion of any
  `connectors/<id>/<version>/` file that exists on the target branch, and a
  same version can never be re-published with different content. Fixes go into
  a new version.
- No symlinks, no path traversal (`..`/absolute paths), no subdirectories
  inside a version directory, and no undeclared files.
- A catalog-level logo lives at `connectors/icons/<id>.png`, is a 128x128 PNG
  no larger than 64 KiB, and uses the connector id as its filename. The
  website and runtime resolve that canonical path directly; the index schema
  also reserves an optional `"icon": "icons/<id>.png"` connector-entry field
  for catalogs that declare it explicitly. The official index omits the new
  key for compatibility with existing clients. Icons are presentation
  metadata outside immutable version directories; connectors without one fall
  back to their protocol icon.
- Only auditable configuration templates: no executable bundles, no shell
  wrappers, no arbitrary environment maps, and no credentials (field names
  such as `apiKey`, `token`, or `password` are rejected).
- The API schema must be a single OpenAPI 3 document with at least one
  operation and an `operationId` per operation.

## Contributing a new connector

1. Create `connectors/<id>/<version>/` starting at `0.1.0` (or the version you
   intend to publish).
2. Fill in `connector.yaml`, a description, and the OpenAPI document. HTTPS
   base URLs only. Use `protocol: openapi3` with `auth` of type `none`,
   `bearer`, `basic` or `headers`. Older clients must reject unknown auth.
3. Run the validator commands above and open a PR. CI also builds the website
   from a clean environment and verifies every published file's byte size and
   SHA-256 digest against the generated index.

Client installation, custom schema import, and GUI integration are tracked
separately in [#5351](https://github.com/holon-run/holon/issues/5351).

## MCP stdio definitions (stage 5)

`protocol: mcp` definitions describe an MCP server that the host starts
locally over standard stdio using literal `command` and `args`. The same CI
rules apply, and the definition stays an auditable configuration template:

```yaml
formatVersion: 1
id: demo-mcp
version: 1.0.0
name: Demo MCP
summary: Example stdio MCP server definition.
description: README.md
protocol: mcp
transport: stdio
command: npx
args:
  - -y
  - '@holon-run/demo-mcp@1.2.3'
config:
  - name: logLevel
    type: enum
    env: DEMO_LOG_LEVEL
    required: false
    values:
      - debug
      - info
    default: info
credentials:
  - name: apiToken
    sensitive: true
    env: DEMO_API_TOKEN
    required: true
permissions:
  - tools
requires:
  capabilities:
    - mcp
    - mcp-stdio
```

- No OpenAPI document: an `mcp` version directory holds `connector.yaml`,
  the description file, and an optional icon.
- `command` is a non-empty literal executable name or path (never a shell
  interpreter), and `args` is a string array passed verbatim without shell
  parsing or secret/user interpolation. Package-runner invocations (such as
  `npx` or `uvx`) must pin exact three-part versions rather than floating tags.
  Legacy `plugin`-based MCP manifests are rejected explicitly.
- `config` declares typed fields (`string`, `integer`, `boolean`, `enum`) with
  their child-process `env` target and optional `required` flag (default
  `false`).
- `credentials` declares slot names, child-process `env` targets, and optional
  `required` flag (default `true`). Values live in host credential profiles and
  never enter the catalog.
- `permissions` declares the required MCP feature areas (`tools`,
  `resources`, `prompts`); changes across versions are re-confirmed by the
  operator.
- The published index is a single list: `/connectors/index.json` keeps
  `schema: 1` with one non-empty `connectors` array in which every entry
  declares its `protocol` explicitly. There is no top-level `mcp` array and
  no compatibility fallback (schema v1 was never released). A connector id
  keeps one protocol across all of its versions, so switching protocol
  requires a new id, and required capabilities are closed per protocol:
  `openapi3` entries may require only `http`/`openapi3`, while `mcp`
  entries require exactly `mcp` and `mcp-stdio`. The official site must
  also publish at least one OpenAPI entry (a content rule, not a schema
  limit): a pure MCP directory is expressible but cannot be the whole
  official catalog.

Official MCP stdio presets live alongside OpenAPI connectors in this catalog
(`agentinbox-github-mcp`, `agentinbox-email-mcp`, `agentinbox-telegram-mcp`,
`agentinbox-feishu-mcp`, `agentinbox-wecom-mcp`, and `agentinbox-gitea-mcp`),
and all manifests are validated by the same CI rules.

Third-party entries follow the same rules. MCP stdio packages are pinned to an
exact version and launched through `npx -y <package>@<version>`
(`context7-mcp`, `playwright-mcp`, `chrome-devtools-mcp`, and `goldrush-mcp`);
the two browser servers start with `--headless --isolated` so they never reuse
an existing browser session or profile. Third-party OpenAPI connectors are
adapted from the `holon-run/uxc` wrapper skills, and each `README.md` names its
source schema.

### Host installation and launch lifecycle (MCP stdio)

1. Discover and install a pinned version (`holon config connector catalog`,
   `holon config connector install <id> --version <ver>`). Installing verifies
   per-file digests and manifest rules without launching any subprocess,
   fetching runtime dependencies, or granting access.
2. Configure a non-HTTP-bound host credential profile if the package declares
   required `credentials`, and register the instance (optionally step by step)
   with `holon config connector add <connector_id> --package <id>@<ver> [--config KEY=VALUE] [--credential <profile>]`.
   Configuration never starts the command.
3. Inspect the secret-free launch preview (`holon config connector show <connector_id>`)
   to review the source, exact `command`, itemized `args`, config/credential
   `env` mappings, permissions, and local-execution warning, then explicitly
   approve launch with `holon config connector approve-launch <connector_id>`.
4. Run `holon config connector sync <connector_id>` for handshake and tool
   discovery through the shared stdio execution path, and grant only the
   required tools with `holon config connector bind`.
5. Upgrades and rollbacks (`upgrade` / `rollback`) diff command/args,
   permission, credential-mapping, and config changes, require explicit
   re-confirmation before switching, and reset launch approval whenever
   command, args, config, credential mapping/profile, or permissions change;
   uninstalling a version preserves shared credential profiles and other
   instances.

## Remote MCP, GraphQL, and JSON-RPC definitions (#5790)

Format v1 and the single `schema: 1` index also support three remote protocol
branches alongside OpenAPI 3 and MCP stdio:

| Branch | Required fields (plus `auth: none \| bearer \| oauth`) | Exact capabilities | Tool source |
| --- | --- | --- | --- |
| Remote MCP | `protocol: mcp`, `transport: streamable_http`, `baseUrl`, `permissions: [tools]` | `mcp`, `mcp-streamable-http` | Runtime MCP handshake, `tools/list`, and `tools/call` over the locked endpoint; forbids `command`/`args`/`env`/`config`/`credentials`, local launch, and `allow_launch` |
| GraphQL | `protocol: graphql`, `baseUrl` | `http`, `graphql` | Runtime introspection against the locked endpoint with structured variable restrictions; forbids `apiSchema` or a second discovery URL |
| JSON-RPC | `protocol: jsonrpc`, `baseUrl`, `apiSchema: openrpc.json` | `http`, `jsonrpc` | Verified version-local self-contained OpenRPC JSON document with at least one valid method; rejects external `$ref`, path traversal, and `servers` entries whose resolved endpoint (origin and path) differs from `baseUrl`; never fetched online or fallen back |

- `baseUrl` is the complete HTTPS service endpoint preserving its path.
- First-version auth for all three branches is `none`, `bearer`, or `oauth`.
  `none` forbids referencing a credential profile; `bearer` binds a token-only
  `bearer_token` profile on the instance (and Remote MCP preserves MCP's
  rejection of HTTP-bound `http_binding` profiles); `oauth` binds a
  host-managed OAuth credential profile whose access token the host refreshes
  against the profile's `token_endpoint` before expiry.
- A connector `id` keeps one `protocol` across all versions, and an `mcp` `id`
  also keeps one `transport` (`stdio` or `streamable_http`) across all versions.
- Index consumers are forward-compatible: unknown future `protocol` entries or
  consistent-but-unknown MCP `transport` entries are skipped during index
  consumption without affecting known entries, while direct requests for
  unsupported ids fail explicitly and validator/generator checks remain strict.

## Business categories and filtering (#5806)

Every `formatVersion: 1` manifest (OpenAPI 3, MCP stdio, Remote MCP, GraphQL,
and JSON-RPC) and each `connectors[]` entry in the `schema: 1` index supports an
optional `categories` field for discovery and filtering only. Categories are
never permissions, trust classifications, or protocol-capability declarations,
and they are never written into `package-lock.json` or execution decisions.

- **Syntax**: optional; when declared, an array of **1–3 distinct strings**,
  each **1–32 ASCII characters** matching `^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$`.
  `null`, empty arrays, duplicates, invalid items, or implicit type conversions
  are rejected. `categories` is an open string array in both JSON Schemas (no
  closed `enum`) and is never repeated on `versions[]` entries.
- **Controlled vocabulary (`connectors/categories.json`)**: maintains the
  official category slugs, bilingual (`en` and `zh-CN`) display labels, and
  default mappings for existing official connector ids. Initial vocabulary:
  `finance`, `blockchain`, `developer-tools`, `communication`, `productivity`,
  and `business`. Adding a new category requires only updating
  `connectors/categories.json` during package review—no schema change is needed.
  Official CI validation rejects unregistered slugs, duplicate vocabulary slugs,
  and dangling connector ids in `defaults`. Consumers (runtime, CLI, GUI) accept
  any syntactically valid future slug as plain text and allow filtering by it.
- **Precedence and version rules**:
  1. Index generation copies `categories` only from the highest semantic version
     manifest (matching `name` and `summary`); when omitted on the latest
     version, the field is omitted from `/connectors/index.json` rather than
     merged from older versions. Installing a pinned older version never
     requires its manifest categories to match the latest catalog listing.
  2. In display models (website pages, runtime catalog rows, CLI, and Web GUI),
     explicit `categories` always take precedence. Only when an official-origin
     (`https://holon.run`) entry has no explicit `categories` do consumers fall
     back by `id` to the bundled `connectors/categories.json` `defaults` map.
     Third-party catalog origins and custom packages with colliding ids are
     never backfilled. Unmatched entries remain uncategorized (visible under
     "All"). Fallback mappings never overwrite `/connectors/index.json`, package
     files, locks, or cached raw payloads.
- **Publication compatibility boundary**: older clients shipped before #5806
  enforce a strict key set on `/connectors/index.json` connector entries and
  reject unknown fields. Existing released versions are never modified in place,
  and `/connectors/index.json` stays a single index at the same URL with its
  existing key set until maintainers confirm the older-client support window
  before publishing official manifests that declare explicit `categories`. No
  temporary CI ban is added; isolated fixtures verify generator and consumer
  support end to end.


## HTTP credential declarations

`none`, `bearer` and `basic` take only `type`. Basic uses the host's username
and password. For named credentials, copy this block into a new manifest:

```yaml
auth:
  type: headers
  fields:
    - name: clientId
      sensitive: true
    - name: clientSecret
      sensitive: true
  headers:
    - name: X-Client-Id
      template: '{{clientId}}'
    - name: X-Client-Secret
      template: '{{clientSecret}}'
```

Declare one to sixteen distinct sensitive fields and map each exactly once.
For a single API key use just one pair (`appKey` → `X-API-Key`). For combined
authentication use `Authorization` with `template: 'Bearer {{appToken}}'`
and a separate `X-App-Key` with `template: '{{appKey}}'`. No other dynamic
prefix, OAuth field, file or environment lookup is supported.

OpenAPI v1 packages can also declare public literals alongside those mappings
(16 headers total). For example:

```yaml
auth:
  type: headers
  fields:
    - name: notionKey
      sensitive: true
  headers:
    - name: Authorization
      template: 'Bearer {{notionKey}}'
    - name: Notion-Version
      template: '2026-03-11'
```

Only `notionKey` goes in the profile. Quote public values; do not use empty
strings, surrounding whitespace, control characters, braces, interpolation,
lookups or credential-like values. Authorization, key, token and signature
headers must use fields. Reviewers must verify the public purpose of each
literal; pattern checks cannot prove a value is public. Names are unique
ignoring case and must not overlap path or operation header parameters. Do
not model these headers as tool arguments, even with a schema default.

### Configuring a local profile

For an installed package, use **Configure instance** to review the actual URL
and field-to-header mapping. Explicitly select a compatible profile ID, or
enter the requested values in the masked credential form and save a new ID.
Alternatively pipe `fields` (or Basic `username` and `password`) into
`holon config credentials --offline set billing-local --kind api_key --package ID@VERSION --fields-json-stdin`.
This validates against the installed package and stores only the values.
Multiple instances may reference that ID across targets. Check the preview
before switching versions: the verified package mapping takes effect even
when the credential ID and auth type stay the same.

For a manual OpenAPI instance, use a dedicated local profile. Stop the daemon
and pipe a JSON object from a trusted secret manager into
`holon config credentials --offline set billing-local --kind api_key --fields-json-stdin`.
The legacy object has `http_binding` (an informational `target` URL and
`auth` equal to the declaration above in JSON) and `fields` (the named values
from the secret manager). Do not use shell arguments, files in the package or
an interactive stdin for those values. The separate terminal prompt displays
the target and mapping, not values. Confirm only if both are correct.

Select `billing-local` as the instance's `credential_profile` and grant tools
separately. The stored URL does not constrain reuse. Installation
alone never provisions the profile. A package client without full mapping
support must not be used to bind it.
