# Pinned Feishu MCP Plugin Package (`#5478`)

This directory pins the standalone npm package consumed by
`tests/mcp_event_plugin/feishu_exclusive.rs`:

- `package.json`: exact version pin for `@holon-run/agentinbox-plugin-feishu`
- `package-lock.json`: full npm lockfile (`lockfileVersion: 3`) with official
  registry URLs and `sha512` integrity hashes for the plugin and all transitive
  runtime dependencies (including `@larksuiteoapi/node-sdk`)
- `plugin-pin.json`: pinned package metadata and expected `sha512` integrity
  verified by `feishu_pinned_npm_manifest_and_lockfile_are_valid` (`package-lock.json`
  `sha512` integrity is the trust anchor; `sourceTag`/`sourceCommit` are
  informational provenance metadata)

No copied plugin JavaScript or offline SDK shim is stored in this repository.
Missing Node.js (must satisfy the package's `engines.node`), missing installed
binaries, or mismatched lockfile/integrity metadata fail closed and are never
skipped silently.

## Local and CI Installation

CI (`misc` shard in `.github/workflows/ci.yml`) and local developers install the
exact locked npm package into a standalone directory outside this fixture tree:

```bash
install_dir="$PWD/target/feishu-mcp-plugin"
rm -rf "$install_dir" && mkdir -p "$install_dir"
cp tests/mcp_event_plugin/fixtures/feishu-mcp/package.json \
  tests/mcp_event_plugin/fixtures/feishu-mcp/package-lock.json \
  "$install_dir/"
(
  cd "$install_dir"
  npm ci --engine-strict --omit=dev --ignore-scripts --no-audit --no-fund --registry=https://registry.npmjs.org
)
HOLON_TEST_FEISHU_MCP_BIN="$install_dir/node_modules/.bin/agentinbox-feishu-mcp" \
  cargo test --target-dir target --test mcp_event_plugin feishu_ -- --nocapture
```

## Bumping the Pinned Version

1. Update the exact version in `package.json` and `plugin-pin.json`.
2. Regenerate `package-lock.json` from `https://registry.npmjs.org` in a clean
   scratch directory using `npm install --package-lock-only --omit=dev --ignore-scripts --no-audit --no-fund --registry=https://registry.npmjs.org`.
3. Update `tarballUrl`, `integrity`, and informational `sourceTag`/`sourceCommit`
   in `plugin-pin.json` to match `package-lock.json`.
4. Re-run `npm ci` and `cargo test --target-dir target --test mcp_event_plugin feishu_`.
