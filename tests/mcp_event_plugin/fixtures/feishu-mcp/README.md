# Pinned `agentinbox-feishu-mcp` Fixture (`#5478`)

This directory holds the compiled Node.js build of
`@holon-run/agentinbox-plugin-feishu` pinned by `plugin-pin.json` so
`tests/mcp_event_plugin/feishu_exclusive.rs` executes the real plugin offline
in CI.

Because `@holon-run/agentinbox-plugin-feishu` depends on
`@larksuiteoapi/node-sdk`, `sdk_shim/` provides a loopback-only test shim
implementing the same Feishu HTTP REST, `/callback/ws/endpoint` discovery,
RFC 6455 WebSocket, and pbbp2 frame protocol so offline CI runs without
`npm install` while `HOLON_TEST_FEISHU_MCP_JS` exercises the real SDK directly.

## Re-pinning from `holon-run/agentinbox`

1. Check out the target `holon-run/agentinbox` commit and build:
   ```sh
   npm ci --ignore-scripts
   npm run build --workspace @holon-run/agentinbox-plugin-feishu
   ```
2. Copy `plugins/feishu-mcp/dist/src/*.js` into this directory.
3. Update `sourceCommit`, `sourceBranch`, `packageVersion`, and each file's
   `sha256` digest in `plugin-pin.json`.
4. Verify digests and integration tests:
   ```sh
   cargo test --test mcp_event_plugin feishu_ -- --nocapture
   ```

To run the same tests directly against a local `agentinbox` build with the
real `@larksuiteoapi/node-sdk` without updating the pinned files, set:

```sh
HOLON_TEST_FEISHU_MCP_JS=/path/to/agentinbox/plugins/feishu-mcp/dist/src/server.js \
  cargo test --test mcp_event_plugin feishu_real_plugin_ -- --nocapture
```
