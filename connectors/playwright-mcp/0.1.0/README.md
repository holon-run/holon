# Playwright MCP (0.1.0)

Isolated headless browser automation through the official Playwright MCP server.

## What it provides

MCP tools served locally by `@playwright/mcp@0.0.88` over stdio. The host lists the tools after the server starts.

## Authentication

No credential. The server runs locally through `npx`.

## Notes

- Started with `--headless --isolated`: Chromium runs headless with a throwaway profile and never touches an existing browser session or saved login.
- Needs the Playwright Chromium build on the host (`npx playwright install chromium`).
- Snapshots and screenshots are written to a `.playwright-mcp/` directory inside the server's working directory.
- `browser_run_code_unsafe` runs caller-supplied Playwright code inside that browser context.

## Source

Launch command adapted from the `holon-run/uxc` wrapper skill `playwright-mcp-skill` (MIT), commit `d817575`, with the package version pinned.
