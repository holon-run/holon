# Chrome DevTools MCP (0.1.0)

Isolated headless Chrome inspection, network and performance diagnostics through Chrome DevTools MCP.

## What it provides

MCP tools served locally by `chrome-devtools-mcp@1.17.0` over stdio. The host lists the tools after the server starts.

## Authentication

No credential. The server runs locally through `npx`.

## Notes

- Started with `--headless --isolated`: Chrome runs headless with a temporary profile and does not attach to a running browser.
- Usage statistics are disabled with `--no-usage-statistics`.
- Needs Google Chrome on the host (stable channel).

## Source

Launch command adapted from the `holon-run/uxc` wrapper skill `chrome-devtools-mcp-skill` (MIT), commit `d817575`, with the package version pinned.
