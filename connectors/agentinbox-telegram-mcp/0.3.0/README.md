# Telegram Bot MCP (0.3.0)

Official MCP stdio server definition backed by
`@holon-run/agentinbox-plugin-telegram@0.3.0` (`agentinbox-telegram-mcp`),
providing standard MCP Events Push `telegram.bot.updates` ingestion backed by a
single shared `getUpdates` long-polling loop per bot instance and Telegram Bot
API message/file reply tools. The generated Bot API tools added in `0.3.0`
are closed by default and are not enabled by this definition (see
**Provided events & tools**).

## Launch command & prerequisites

- **Command**: `npx`
- **Arguments**: `-y`, `@holon-run/agentinbox-plugin-telegram@0.3.0`
- **Prerequisites**: Node.js (`^22.23.4 || ^24.22.1 || >=26.12.1`) and `npx`
  available on the host `PATH`.
- **Execution & network notice**: Installing or configuring this definition
  never spawns a subprocess, downloads npm packages, or grants agent tools.
  Approving launch executes `npx -y @holon-run/agentinbox-plugin-telegram@0.3.0`
  directly without a shell from a clean subprocess environment; on first launch
  (or when the npm cache is cold), `npx` may contact the npm registry to
  download the pinned package and execute local code. Holon never silently
  upgrades or falls back to another version.

## Configuration & credentials

All secrets stay in Holon's host credential store (`$HOLON_HOME/credentials.json`)
and are referenced by `credential_profile` ID only. Do not `export` bot tokens
or business variables in your shell or daemon environment; Holon resolves
declared fields from `credentials.json` and injects them only as child-process
launch parameters without passing the full credential file.

| Field | Kind | Target env | Required | Default | Notes |
| --- | --- | --- | --- | --- | --- |
| `telegramApiBase` | config (`string`) | `TELEGRAM_API_BASE` | optional | `https://api.telegram.org` | Override only for a trusted Bot API server or isolated test upstream. |
| `botToken` | credential slot | `TELEGRAM_BOT_TOKEN` | required | — | Telegram Bot token stored in `credentials.json`. |

Because this package declares a single credential slot (`botToken`), you may
attach either a `bearer_token` profile or a non-HTTP-bound `api_key` profile
containing `fields.botToken`.

## Provided events & tools

- **Events** (`io.modelcontextprotocol/events`, standard MCP Events Push over
  `events/stream`, `delivery: ["push"]`, best-effort shared `getUpdates`
  long-polling per bot instance): `telegram.bot.updates`. Run one dedicated
  connector instance per bot token; do not run competing pollers, another plugin
  version, or a Telegram webhook for the same bot alongside this instance.
  Version `0.3.0` exposes standard `events/stream` only and removes legacy
  `events/resolve` / `events/collect` methods.
- **Tools**: `send_message`, `edit_message`, `delete_message`, `get_chat`,
  `set_message_reaction`, `send_document`, `download_file`.
- **Not enabled by this definition**: the plugin can also generate tools from
  its pinned, reviewed Telegram Bot API method list (`TELEGRAM_BOT_API_TOOLS`
  for read-only methods, `TELEGRAM_BOT_API_TOOLS_WRITE` for write methods).
  These generated tools are closed by default, and this definition does not
  declare or enable them, so a synced instance discovers only the 7 tools
  listed above.

## Setup & minimal verification

1. **Install the pinned definition** (verifies per-file SHA-256 digests locally;
   does not launch `npx` or grant access):

   ```sh
   holon config connector install agentinbox-telegram-mcp --version 0.3.0
   ```

2. **Store a host credential profile** (pipe from your secret manager rather
   than passing tokens on the command line):

   ```sh
   secret-source | holon config credentials set telegram-local \
     --kind bearer_token --stdin
   ```

3. **Register an instance** (staged configuration; `allow_launch` stays `false`):

   ```sh
   holon config connector add telegram-bot \
     --package agentinbox-telegram-mcp@0.3.0 \
     --credential telegram-local
   ```

4. **Review launch preview & explicitly approve launch**:

   ```sh
   holon config connector show telegram-bot
   holon config connector approve-launch telegram-bot
   ```

5. **Handshake, discover tools, and grant only required capabilities**:

   ```sh
   holon config connector sync telegram-bot
   holon config connector bind --agent <agent_id> --connector telegram-bot \
     --tool get_chat \
     --tool send_message \
     --event telegram.bot.updates
   ```

6. **Minimal verification**: confirm `holon config connector show telegram-bot`
   reports `allow_launch: true` and the 7 discovered tools without printing any
   credential material, then verify `get_chat` / `send_message` or subscribe to
   `telegram.bot.updates` against an isolated mock Bot API server or test bot.
