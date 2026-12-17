# Pinned `agentinbox-telegram-mcp` Fixture (`#5477`)

This directory holds the zero-dependency compiled Node.js build of
`@holon-run/agentinbox-plugin-telegram` pinned by `plugin-pin.json` so
`tests/mcp_event_plugin/telegram_exclusive.rs` executes the real plugin offline
in CI.

## Re-pinning from `holon-run/agentinbox`

1. Check out the target `holon-run/agentinbox` commit and build:
   ```sh
   npm ci --ignore-scripts
   npm run build --workspace @holon-run/agentinbox-plugin-telegram
   ```
2. Copy `plugins/telegram-mcp/dist/src/*.js` into this directory.
3. Update `sourceCommit`, `sourceBranch`, `packageVersion`, and each file's
   `sha256` digest in `plugin-pin.json`.
4. Verify digests and integration tests:
   ```sh
   cargo test --test mcp_event_plugin telegram_ -- --nocapture
   ```

To run the same tests directly against a local `agentinbox` build without
updating the pinned files, set:

```sh
HOLON_TEST_TELEGRAM_MCP_JS=/path/to/agentinbox/plugins/telegram-mcp/dist/src/server.js \
  cargo test --test mcp_event_plugin telegram_real_plugin_ -- --nocapture
```
