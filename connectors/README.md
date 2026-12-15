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
  <id>/
    <version>/              # stable three-part version, immutable once released
      connector.yaml        # manifest: id, version, protocol, baseUrl, auth, requires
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
- Only declarative data: no executable code, no commands, and no credentials
  (field names such as `apiKey`, `token`, or `password` are rejected).
- The API schema must be a single OpenAPI 3 document with at least one
  operation and an `operationId` per operation.

## Contributing a new connector

1. Create `connectors/<id>/<version>/` starting at `0.1.0` (or the version you
   intend to publish).
2. Fill in `connector.yaml`, a description, and the OpenAPI document. HTTPS
   base URLs only. First catalog release supports `protocol: openapi3` with
   `auth` of type `none` or `bearer`.
3. Run the validator commands above and open a PR. CI also builds the website
   from a clean environment and verifies every published file's byte size and
   SHA-256 digest against the generated index.

Client installation, custom schema import, and GUI integration are tracked
separately in [#5351](https://github.com/holon-run/holon/issues/5351).
