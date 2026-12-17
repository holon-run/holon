# Pinned `@holon-run/agentinbox-plugin-feishu` Integration Spec (`#5478`)

`tests/mcp_event_plugin/feishu_exclusive.rs` runs against the real installed
`@holon-run/agentinbox-plugin-feishu` npm package (`agentinbox-feishu-mcp` bin
and real `@larksuiteoapi/node-sdk`) talking only to a local loopback mock Feishu
HTTP/WebSocket server. This directory intentionally contains **no copied plugin
JavaScript or SDK shim**.

## CI & Standard Registry Installation

CI (`misc` shard in `.github/workflows/ci.yml`) installs the exact locked npm
version and integrity into a standalone directory outside the checkout:

```sh
node scripts/install_feishu_mcp_plugin.mjs \
  --install-dir target/feishu-mcp-plugin
HOLON_TEST_FEISHU_MCP_BIN="$PWD/target/feishu-mcp-plugin/node_modules/.bin/agentinbox-feishu-mcp" \
  cargo test --target-dir target --test mcp_event_plugin feishu_ -- --nocapture
```

Both `scripts/install_feishu_mcp_plugin.mjs` and the Rust integration tests
**fail closed** if `node` (<22), `package-lock.json`, locked `integrity`, the
npm package, or the installed `agentinbox-feishu-mcp` binary is missing.

## Updating the Lockfile After npm Publish

Once `@holon-run/agentinbox-plugin-feishu@0.1.0` is published on npm:

```sh
node scripts/install_feishu_mcp_plugin.mjs --refresh-lockfile
node scripts/install_feishu_mcp_plugin.mjs --install-dir target/feishu-mcp-plugin
HOLON_TEST_FEISHU_MCP_BIN="$PWD/target/feishu-mcp-plugin/node_modules/.bin/agentinbox-feishu-mcp" \
  cargo test --target-dir target --test mcp_event_plugin feishu_ -- --nocapture
```

## Local Pre-Verification Before Initial npm Publish

Before the first npm release exists on `registry.npmjs.org`, local
pre-verification can install a tarball packed from `holon-run/agentinbox`
commit `fdc95ce5d2723848e29c34edf08100806c1d509e` (disallowed when `CI=true`;
does **not** substitute for final npm registry CI verification):

```sh
node scripts/install_feishu_mcp_plugin.mjs \
  --preverify-tarball /path/to/holon-run-agentinbox-plugin-feishu-0.1.0.tgz \
  --expected-integrity sha512-... \
  --install-dir target/feishu-mcp-plugin
HOLON_TEST_FEISHU_MCP_BIN="$PWD/target/feishu-mcp-plugin/node_modules/.bin/agentinbox-feishu-mcp" \
  cargo test --target-dir target --test mcp_event_plugin feishu_real_plugin_ -- --nocapture
```
