# Email MCP (0.2.0)

Official read-only IMAP MCP stdio server definition backed by
`@holon-run/agentinbox-plugin-email@0.2.0` (`agentinbox-email-mcp`), providing
incoming IMAP mail events, bounded message body reading, and attachment
inspection/download without enabling outbound mail delivery.

## Launch command & prerequisites

- **Command**: `npx`
- **Arguments**: `-y`, `@holon-run/agentinbox-plugin-email@0.2.0`
- **Prerequisites**: Node.js (`^22.23.4 || ^24.22.1 || >=26.12.1`) and `npx`
  available on the host `PATH`.
- **Execution & network notice**: Installing or configuring this definition
  never spawns a subprocess, downloads npm packages, or grants agent tools.
  Approving launch executes `npx -y @holon-run/agentinbox-plugin-email@0.2.0`
  directly without a shell from a clean subprocess environment; on first launch
  (or when the npm cache is cold), `npx` may contact the npm registry to
  download the pinned package and execute local code. Holon never silently
  upgrades or falls back to another version.

## Read-only IMAP boundary

This official preset is strictly **IMAP read-only**:

- `emailProvider` is constrained to `imap` (no JMAP, Gmail, Graph, or SMTP
  submission settings are declared).
- No SMTP (`EMAIL_SMTP_*`), outbound policy (`EMAIL_OUTBOUND_*`), or JMAP
  submission (`EMAIL_JMAP_SUBMIT`) configuration fields are exposed; attempts to
  pass undeclared configuration keys are rejected by Holon.
- Only the three read-side tools (`read_message_body`, `inspect_attachment`,
  `download_attachment`) and the `email.message.received` event plane are
  exposed; outbound mail tools (`send_text`, `reply_text`) remain disabled.
  Starting in `0.2.0`, the plugin advertises `download_attachment` by default
  (writing into the connector's managed temporary directory with bounded
  default limits); restrict host grants when an agent should only read message
  metadata and bodies.

## Configuration & credentials

All secrets stay in Holon's host credential store (`$HOLON_HOME/credentials.json`)
and are referenced by `credential_profile` ID only. Do not `export` mailbox
credentials or outbound variables in your shell or daemon environment; Holon
resolves declared fields from `credentials.json` and injects them only as
child-process launch parameters.

Email instances require a non-HTTP-bound `api_key` profile providing explicit
`fields.emailUsername` and `fields.emailPassword`. Holon does **not** implicitly
read `basic` (`username`/`password`) credentials for this preset, and legacy
manual instances are never migrated or rebound automatically.

| Field | Kind | Target env | Required | Default | Notes |
| --- | --- | --- | --- | --- | --- |
| `emailProvider` | config (`enum`) | `EMAIL_PROVIDER` | required | `imap` | Allowed value: `imap` only. |
| `imapHost` | config (`string`) | `EMAIL_IMAP_HOST` | required | — | Implicit-TLS IMAP server hostname. |
| `imapPort` | config (`integer`) | `EMAIL_IMAP_PORT` | optional | `993` | Implicit-TLS IMAP port. |
| `mailbox` | config (`string`) | `EMAIL_MAILBOX` | optional | `INBOX` | Monitored IMAP folder name. |
| `emailUsername` | credential slot | `EMAIL_USERNAME` | required | — | Stored in `credentials.json` under `fields.emailUsername`. |
| `emailPassword` | credential slot | `EMAIL_PASSWORD` | required | — | Stored in `credentials.json` under `fields.emailPassword`. |

## Setup & minimal verification

1. **Install the pinned definition** (verifies per-file SHA-256 digests locally;
   does not launch `npx` or grant access):

   ```sh
   holon config connector install agentinbox-email-mcp --version 0.2.0
   ```

2. **Store a host credential profile with `fields.emailUsername` and
   `fields.emailPassword`** (pipe JSON from a secret manager rather than passing
   secrets as shell arguments):

   ```sh
   secret-source | holon config credentials set email-local \
     --kind api_key --fields-json-stdin
   ```

   Expected stdin JSON shape (values come from your secret manager):

   ```json
   {"fields":{"emailUsername":"reader@example.com","emailPassword":"<secret>"}}
   ```

3. **Register an instance** (staged configuration; `allow_launch` stays `false`):

   ```sh
   holon config connector add email-inbox \
     --package agentinbox-email-mcp@0.2.0 \
     --config emailProvider=imap \
     --config imapHost=imap.example.com \
     --config imapPort=993 \
     --config mailbox=INBOX \
     --credential email-local
   ```

4. **Review launch preview & explicitly approve launch**:

   ```sh
   holon config connector show email-inbox
   holon config connector approve-launch email-inbox
   ```

5. **Handshake, discover tools, and grant read-only capabilities explicitly**:

   ```sh
   holon config connector sync email-inbox
   holon config connector bind --agent <agent_id> --connector email-inbox \
     --tool read_message_body \
     --tool inspect_attachment \
     --event email.message.received
   ```

6. **Minimal verification**: confirm `holon config connector show email-inbox`
   lists only the 3 read-side tools (`read_message_body`, `inspect_attachment`,
   `download_attachment`) with no `send_text` or `reply_text` tool and no
   secret values, then verify `email.message.received` subscription and
   `read_message_body` against an isolated mailbox or local TLS mock IMAP server.
