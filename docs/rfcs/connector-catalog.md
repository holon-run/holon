---
title: RFC: Connector Catalog (Stage 1 — Definitions, Validation, Website Publication)
date: 2026-12-15
status: accepted (stage 1 of #5351)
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
  (`connector.schema.json`, `README.md`) may evolve.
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

The site builds from a clean checkout: no state from a previous deployment or
an external registry is required, and old versions remain downloadable
because they are still in the repository. `check-connector-bundle.mjs`
verifies the generated Worker actually serves every indexed file with the
recorded size and digest, that both locale pages render, and that the
directory page is present in the search index.

## Trust boundary

- The catalog distributes declarative data only. No executable code, no
  commands, no credentials.
- No separate signing infrastructure. First fetch trusts the built-in
  website HTTPS origin; digests protect integrity after first fetch and pin
  the repository content, not the website itself.
- Compatibility is declared via `protocol`, `auth.type`, and
  `requires.capabilities`; unknown values are rejected instead of silently
  skipped.

### Host-confirmed HTTP credential groups

The [catalog declaration](../../connectors/README.md#http-credential-declarations)
is a request, not authorization. `headers` is a closed mapping of sensitive
field names to request headers. It cannot supply values or select an existing
profile. The host stores `http_binding` (exact target URL and auth declaration)
in the existing credential profile alongside its fields and canonical templates.
This binding is exclusive: other consumers, including model and web providers
and OAuth reload or refresh, must reject the profile even if its kind matches.
Neither package installation nor an agent grant creates this confirmation.
Package clients must retain and compare the entire declaration, not just
`auth.type`, across install, upgrade and rollback. Changes require new consent.

Before discovery and invocation the runtime checks the whole group, including
static header conflicts. OpenAPI input parameters cannot shadow the mapping.
OpenAPI and OpenRPC discovery fetch anonymously; operation requests use one
credential snapshot and the adapter's no-redirect origin guard. GraphQL
introspection currently uses the authenticated client, so target-bound groups
are rejected there rather than sent for discovery. MCP cannot consume a bound
HTTP profile. Legacy unbound MCP templates and HTTP Basic/Bearer stay separate.

## Non-goals (stage 1)

- Client install/upgrade/uninstall logic and package storage (stage 2)
- custom schema import (stage 3)
- GUI integration (stage 4)
