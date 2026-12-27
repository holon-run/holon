# WeCom AI Bot MCP (0.1.0)

Official MCP stdio server definition backed by
`@holon-run/agentinbox-plugin-wecom@0.1.0` (`agentinbox-wecom-mcp`),
providing standard MCP Events Push live WeCom AI bot messages over the single
official long connection for one bot, plus streaming reply and active message
tools. The optional office gateway tools extension is default-off and is not
enabled by this definition (see **Provided events & tools**).

## Launch command & prerequisites

- **Command**: `npx`
- **Arguments**: `-y`, `@holon-run/agentinbox-plugin-wecom@0.1.0`
- **Prerequisites**: Node.js (`^22.23.4 || ^24.22.1 || >=26.12.1`) and `npx`
  available on the host `PATH`.
- **Execution & network notice**: Installing or configuring this definition
  never spawns a subprocess, downloads npm packages, or grants agent tools.
  Approving launch executes `npx -y @holon-run/agentinbox-plugin-wecom@0.1.0`
  directly without a shell from a clean subprocess environment; on first launch
  (or when the npm cache is cold), `npx` may contact the npm registry to
  download the pinned package and execute local code. Holon never silently
  upgrades or falls back to another version.

## Configuration & credentials

All secrets stay in Holon's host credential store (`$HOLON_HOME/credentials.json`)
and are referenced by `credential_profile` ID only. Do not `export` bot
credentials or gateway grants in your shell or daemon environment; Holon
resolves declared fields from `credentials.json` and injects them only as
child-process launch parameters without passing the full credential file.

WeCom instances require a non-HTTP-bound `api_key` profile providing explicit
`fields.wecomBotId` and `fields.wecomBotSecret`.

| Field | Kind | Target env | Required | Default | Notes |
| --- | --- | --- | --- | --- | --- |
| `wecomGatewayTools` | config (`string`) | `WECOM_GATEWAY_TOOLS` | optional | — | Not injected when unset, so no office tools are enabled by default. To grant office tools, set it explicitly to a comma-separated list of reviewed tool names (for example `identity_whoami`); see **Provided events & tools**. The host rejects an empty value, so leave the field unset instead of passing an empty string. |
| `wecomBotId` | credential slot | `WECOM_BOT_ID` | required | — | WeCom AI bot ID stored in `credentials.json` under `fields.wecomBotId`. |
| `wecomBotSecret` | credential slot | `WECOM_BOT_SECRET` | required | — | WeCom AI bot secret stored in `credentials.json` under `fields.wecomBotSecret`. |

## Provided events & tools

- **Events** (`io.modelcontextprotocol/events`, standard MCP Events Push over
  `events/stream`, `delivery: ["push"]`, live-only, one long connection per bot
  instance): `wecom.aibot.messages`. The stream is fed by the single WeCom AI
  bot long connection: there is no polling, pagination, or historical backfill,
  and `maxAgeMs` cannot restore messages missed before the subscription. The
  cursor only detects gaps relative to the current live collection epoch; a
  different epoch (including a restart) or sequence reports `truncated: true`
  instead of claiming replay. WeCom allows only one concurrent long connection
  per bot, so run one dedicated connector instance per bot and stop any other
  client for the same bot before starting it. Optionally filter delivery with
  `arguments.chatIds` (group chat IDs or `dm:<userid>` for direct messages).
- **Tools**: `reply_stream`, `send_text`, `send_markdown`, `get_status`,
  `probe_office`. `get_status` inspects connection and stream counts, and
  `probe_office` lists enabled gateway names without invoking business
  operations.
- **Not enabled by this definition**: the plugin ships an optional office
  gateway tools extension selected through `WECOM_GATEWAY_TOOLS`. This
  definition declares the field without a default and does not inject the
  variable when it is unset, so a synced instance discovers only the five
  tools listed above. Office tools are generated from a pinned, reviewed
  catalog and may include write operations: grant only the specific reviewed
  tool names an agent needs, refresh the host tool catalog after changing
  grants, and do not enable the entire catalog. Discovery does not prove a
  call will succeed; provider permissions still apply.

Chat write operations (`reply_stream`, `send_text`, `send_markdown`) require an
active `wecom.aibot.messages` subscription. Run the subscription and tool
processes under the same trusted Unix UID, sharing `/tmp` and credentials; only
the subscription owns the upstream connection. A rejected write differs from a
lost reply: for an `unknown` outcome, verify delivery before taking further
action. The plugin never retries a chat write automatically. Discovery works
without credentials, but subscriptions fail closed. Treat event payloads as
untrusted data.

## Setup & minimal verification

1. **Install the pinned definition** (verifies per-file SHA-256 digests locally;
   does not launch `npx` or grant access):

   ```sh
   holon config connector install agentinbox-wecom-mcp --version 0.1.0
   ```

2. **Store a host credential profile with `fields.wecomBotId` and
   `fields.wecomBotSecret`** (pipe JSON from a secret manager rather than passing
   secrets as shell arguments):

   ```sh
   secret-source | holon config credentials set wecom-local \
     --kind api_key --fields-json-stdin
   ```

   Expected stdin JSON shape (values come from your secret manager):

   ```json
   {"fields":{"wecomBotId":"<bot id>","wecomBotSecret":"<secret>"}}
   ```

3. **Register an instance** (staged configuration; `allow_launch` stays `false`):

   ```sh
   holon config connector add wecom-bot \
     --package agentinbox-wecom-mcp@0.1.0 \
     --credential wecom-local
   ```

   To grant specific office tools, add
   `--config wecomGatewayTools=<name>[,<name>...]` with reviewed tool names only.

4. **Review launch preview & explicitly approve launch**:

   ```sh
   holon config connector show wecom-bot
   holon config connector approve-launch wecom-bot
   ```

5. **Handshake, discover tools, and grant only required capabilities**:

   ```sh
   holon config connector sync wecom-bot
   holon config connector bind --agent <agent_id> --connector wecom-bot \
     --tool reply_stream \
     --tool get_status \
     --event wecom.aibot.messages
   ```

6. **Minimal verification**: confirm `holon config connector show wecom-bot`
   reports `allow_launch: true` and the 5 discovered tools without printing any
   credential material, then verify `reply_stream` / `send_text` or subscribe to
   `wecom.aibot.messages` against a dedicated test bot.
