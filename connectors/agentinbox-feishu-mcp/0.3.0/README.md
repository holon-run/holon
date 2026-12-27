# Feishu / Lark MCP (0.3.0)

Official MCP stdio server definition backed by
`@holon-run/agentinbox-plugin-feishu@0.3.0` (`agentinbox-feishu-mcp`),
providing standard MCP Events Push live Feishu / Lark bot events over a shared
per-bot WebSocket connection and chat message/attachment reply tools. The
optional OAPI office tools extension added in `0.3.0` is default-off and is
not enabled by this definition (see **Provided events & tools**).

## Launch command & prerequisites

- **Command**: `npx`
- **Arguments**: `-y`, `@holon-run/agentinbox-plugin-feishu@0.3.0`
- **Prerequisites**: Node.js (`^22.23.4 || ^24.22.1 || >=26.12.1`) and `npx`
  available on the host `PATH`.
- **Execution & network notice**: Installing or configuring this definition
  never spawns a subprocess, downloads npm packages, or grants agent tools.
  Approving launch executes `npx -y @holon-run/agentinbox-plugin-feishu@0.3.0`
  directly without a shell from a clean subprocess environment; on first launch
  (or when the npm cache is cold), `npx` may contact the npm registry to
  download the pinned package and execute local code. Holon never silently
  upgrades or falls back to another version.

## Configuration & credentials

All secrets stay in Holon's host credential store (`$HOLON_HOME/credentials.json`)
and are referenced by `credential_profile` ID only. Do not `export` app
credentials or region overrides in your shell or daemon environment; Holon
resolves declared fields from `credentials.json` and injects them only as
child-process launch parameters without passing the full credential file.

Feishu / Lark instances require a non-HTTP-bound `api_key` profile providing
explicit `fields.app_id` and `fields.app_secret`.

| Field | Kind | Target env | Required | Default | Notes |
| --- | --- | --- | --- | --- | --- |
| `feishuApiBase` | config (`enum`) | `FEISHU_API_BASE` | required | `https://open.feishu.cn/open-apis` | Allowed values: `https://open.feishu.cn/open-apis` (Feishu) or `https://open.larksuite.com/open-apis` (Lark). Other URLs are rejected. |
| `app_id` | credential slot | `FEISHU_APP_ID` | required | — | Stored in `credentials.json` under `fields.app_id`. |
| `app_secret` | credential slot | `FEISHU_APP_SECRET` | required | — | Stored in `credentials.json` under `fields.app_secret`. |

## Provided events & tools

- **Events** (`io.modelcontextprotocol/events`, standard MCP Events Push over
  `events/stream`, `delivery: ["push"]`, `live_only`, one dedicated WebSocket
  per bot instance): `feishu.mentions`, `feishu.chat.messages`. Enable the
  app's bot, configure **Receive events through a persistent connection**, and
  subscribe to `im.message.receive_v1`. Version `0.3.0` exposes standard
  `events/stream` only and removes legacy `events/resolve` / `events/collect`
  methods.
- **Tools**: `list_chats`, `search_chats`, `get_chat`, `list_recent_messages`,
  `send_text`, `send_post`, `send_file`, `get_message_context`,
  `list_message_attachments`, `save_attachment`.
- **Not enabled by this definition**: the plugin ships an optional OAPI
  office tools extension (`docx` and `bitable` modules, configured through
  `FEISHU_OAPI_*` variables) that is default-off. This definition does not
  declare or enable it, so a synced instance discovers only the tools listed
  above.

## Setup & minimal verification

1. **Install the pinned definition** (verifies per-file SHA-256 digests locally;
   does not launch `npx` or grant access):

   ```sh
   holon config connector install agentinbox-feishu-mcp --version 0.3.0
   ```

2. **Store a host credential profile with `fields.app_id` and
   `fields.app_secret`** (pipe JSON from a secret manager rather than passing
   secrets as shell arguments):

   ```sh
   secret-source | holon config credentials set feishu-local \
     --kind api_key --fields-json-stdin
   ```

   Expected stdin JSON shape (values come from your secret manager):

   ```json
   {"fields":{"app_id":"cli_example","app_secret":"<secret>"}}
   ```

3. **Register an instance** (staged configuration; `allow_launch` stays `false`):

   ```sh
   holon config connector add feishu-bot \
     --package agentinbox-feishu-mcp@0.3.0 \
     --config feishuApiBase=https://open.feishu.cn/open-apis \
     --credential feishu-local
   ```

   For international Lark tenants, use
   `--config feishuApiBase=https://open.larksuite.com/open-apis`.

4. **Review launch preview & explicitly approve launch**:

   ```sh
   holon config connector show feishu-bot
   holon config connector approve-launch feishu-bot
   ```

5. **Handshake, discover tools, and grant only required capabilities**:

   ```sh
   holon config connector sync feishu-bot
   holon config connector bind --agent <agent_id> --connector feishu-bot \
     --tool list_chats \
     --tool send_text \
     --event feishu.mentions
   ```

6. **Minimal verification**: confirm `holon config connector show feishu-bot`
   reports `allow_launch: true` and the 10 discovered tools without printing any
   credential material, then verify region enum validation and tool/event
   operations against an isolated test environment.
