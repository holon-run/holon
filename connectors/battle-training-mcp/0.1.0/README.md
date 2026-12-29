# battle.training MCP (0.1.0)

Connect Holon agents to the hosted [battle.training](https://battle.training) remote MCP server (`https://api.battle.training/mcp`) over Streamable HTTP.

## What it provides

The host performs the MCP handshake and discovers tools dynamically per session. At verification time on 2026-12-29, the endpoint advertised 21 tools split across public read-only inspection and account-scoped bot management:

- **Public read-only tools** (no account key required): `get_started`, `controller_api`, `get_starter`, `get_starter_sub`, `get_rules`, `get_ladder`, `list_ladders`, `get_cup`, `list_matches`, `get_match`, `get_live`.
- **State-changing / account tools** (require creating or supplying an account API key in tool arguments): `create_account`, `whoami`, `create_bot`, `set_bot_x`, `set_operator_x`, `upload_version`, `get_bot`, `enrol_ladder`, `set_payout_wallet`, `scrimmage`.

## Authentication

The MCP transport handshake itself does not require an HTTP `Authorization` header (`auth.type: none`). Account-mutating tools accept a battle.training account key at invocation time.

## Notes

- Keep read-only exploration (`get_started`, `get_rules`, `get_ladder`, `get_live`) separate from write calls (`create_account`, `upload_version`, `enrol_ladder`, `set_payout_wallet`) and confirm explicitly before invoking state-changing tools.
- Documentation and arena overview: https://battle.training/
