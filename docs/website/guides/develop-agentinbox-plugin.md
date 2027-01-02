---
title: "Build an AgentInbox plugin"
summary: "Write a Python MCP server, test it offline, and deliver one event to a Holon agent without waking it."
order: 109
---

# Build an AgentInbox plugin

An AgentInbox plugin is an MCP server that provides events through the
`io.modelcontextprotocol/events` extension. Holon polls the server, saves
received events in the agent's Inbox, and decides when to wake the agent.
You don't need a separate AgentInbox runtime, SDK, or registry entry.

This example delivers one `demo.ready` event per channel. You can test it
with Python 3.8+ alone. To connect it to Holon, you'll also need a running
local daemon and a test agent.

## 1. Write a stdio polling plugin

Save this as `demo_plugin.py` in a directory the daemon can read. It uses
only the standard library and needs no network access or credentials.

```python
#!/usr/bin/env python3
import json
import sys

SERVER_INFO = {"name": "demo-agentinbox-plugin", "version": "0.1.0"}
CAPABILITIES = {
    "tools": {},
    "extensions": {"io.modelcontextprotocol/events": {}},
}
EVENT_NAME = "demo.ready"
CURRENT_CURSOR = "v1:1"
EVENT_DESCRIPTOR = {
    "name": EVENT_NAME,
    "description": "Emits one deterministic readiness event per channel.",
    "inputSchema": {
        "type": "object",
        "additionalProperties": False,
        "properties": {
            "channel": {"type": "string", "minLength": 1},
        },
    },
    "payloadSchema": {
        "type": "object",
        "required": ["channel", "status", "seq"],
        "properties": {
            "channel": {"type": "string"},
            "status": {"type": "string"},
            "seq": {"type": "integer"},
        },
    },
    "delivery": ["poll"],
}


def poll(params):
    args = params.get("arguments", {})
    if params.get("name") != EVENT_NAME:
        raise ValueError("Unknown event")
    if not isinstance(args, dict) or set(args) - {"channel"}:
        raise ValueError("Expected an object with optional channel")
    channel = args.get("channel", "local")
    if not isinstance(channel, str) or not channel:
        raise ValueError("channel must be a non-empty string")

    cursor = params.get("cursor")
    limit = params.get("maxEvents", 1)
    if cursor is not None and not isinstance(cursor, str):
        raise ValueError("cursor must be a string or null")
    if type(limit) is not int or limit < 0:
        raise ValueError("maxEvents must be a non-negative integer")

    page = {"events": [], "cursor": "", "hasMore": False,
            "truncated": False, "nextPollMs": 5000}
    if limit == 0 or cursor == CURRENT_CURSOR:
        return page
    if cursor not in (None, ""):
        return dict(page, cursor=None, truncated=True)

    event = {
        "eventId": f"demo:ready:{channel}:1",
        "name": EVENT_NAME,
        "timestamp": "2026-01-01T00:00:00Z",
        "data": {"channel": channel, "status": "ready", "seq": 1},
        "_meta": {
            "io.holon.inbox": {
                "subject": f"Demo ready ({channel})",
                "groupKey": f"demo:{channel}",
                "summary": f"Demo plugin ready on {channel}",
                "wakeClass": "windowed",
            }
        },
    }
    return dict(page, events=[event], cursor=CURRENT_CURSOR)


def handle(req):
    if not isinstance(req, dict) or req.get("jsonrpc") != "2.0" or not isinstance(req.get("method"), str):
        return {"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "Invalid request"}}
    if "id" not in req:
        return None
    reply = {"jsonrpc": "2.0", "id": req["id"]}
    method, params = req["method"], req.get("params", {})
    try:
        if not isinstance(params, dict):
            raise ValueError("params must be an object")
        if method == "server/discover":
            result = {"supportedVersions": ["2026-07-28"],
                      "capabilities": CAPABILITIES, "serverInfo": SERVER_INFO}
        elif method == "initialize":
            result = {"protocolVersion": "2025-11-25",
                      "capabilities": CAPABILITIES, "serverInfo": SERVER_INFO}
        elif method == "ping":
            result = {}
        elif method == "tools/list":
            result = {"tools": []}
        elif method == "events/list":
            result = {"events": [EVENT_DESCRIPTOR]}
        elif method == "events/poll":
            result = poll(params)
        else:
            return dict(reply, error={"code": -32601, "message": "Method not found"})
        return dict(reply, result=result)
    except ValueError as err:
        return dict(reply, error={"code": -32602, "message": str(err)})


for line in sys.stdin:
    try:
        response = handle(json.loads(line))
    except json.JSONDecodeError:
        response = {"jsonrpc": "2.0", "id": None,
                    "error": {"code": -32700, "message": "Parse error"}}
    if response is not None:
        try:
            print(json.dumps(response, separators=(",", ":")), flush=True)
        except BrokenPipeError:
            break
```

## 2. Check what Holon expects

- **Discovery.** Answer `server/discover` and the `initialize` fallback with
  the events extension. Don't reply to notifications without an `id`.
  Return an empty list for `tools/list` if the plugin has no tools.
- **Subscription.** Describe the event, its arguments (`inputSchema`), and
  `delivery: ["poll"]` in `events/list`. Check the arguments again in
  `events/poll`. Write one JSON-RPC message per line to stdout, flush it,
  and send logs only to stderr.
- **Replay.** A first poll has a null cursor. Return a stable `eventId`,
  the event name, an RFC 3339 timestamp, and JSON `data`. A retry from the
  same cursor must yield the same ID and data for that occurrence. Holon
  deduplicates retries within a subscription generation. Reusing the ID with
  different data causes a conflict.
- **Resume.** Holon sends the last committed cursor on the next poll. A
  nonempty result cursor replaces it, `""` keeps it, and `null` or omission
  clears it. If you can no longer replay from an old cursor, set `truncated`
  to `true` to report a gap. The demo also clears the cursor so the next
  request starts over.

## 3. Test the plugin offline

From the script directory, send these requests over stdin:

```bash
python3 -u demo_plugin.py <<'EOF'
{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}
{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":3,"method":"events/list","params":{}}
{"jsonrpc":"2.0","id":4,"method":"events/poll","params":{"name":"demo.ready","arguments":{"channel":"local"},"cursor":null,"maxEvents":100}}
{"jsonrpc":"2.0","id":5,"method":"events/poll","params":{"name":"demo.ready","arguments":{"channel":"local"},"cursor":"v1:1","maxEvents":100}}
{"jsonrpc":"2.0","id":6,"method":"events/poll","params":{"name":"demo.ready","arguments":{"channel":"local"},"cursor":"stale","maxEvents":100}}
EOF
```

Expect six single-line JSON responses (none for `notifications/initialized`):

1. `id: 1` advertises `extensions["io.modelcontextprotocol/events"]`.
2. `id: 2` returns `{"tools":[]}`.
3. `id: 3` lists `demo.ready` with `"delivery":["poll"]`.
4. `id: 4` returns one `demo.ready` event (`eventId: "demo:ready:local:1"`) and
   `"cursor":"v1:1"`.
5. `id: 5` returns `"events":[]` and `"cursor":""` (unchanged checkpoint).
6. `id: 6` returns `"events":[]`, `"cursor":null`, and `"truncated":true`.

## 4. Deliver the event to Holon

Run these commands as the operator from the same directory. Replace `main`
with your test agent ID. Choose an **unused** connector ID in place of
`demo-inbox` if that name is taken: `add` can update an existing connector.

### Register and discover

```bash
holon config connector add demo-inbox \
  --stdio python3 \
  --arg=-u \
  --arg "$PWD/demo_plugin.py" \
  --description "Local demo AgentInbox plugin" \
  --min-poll-interval-ms 1000
holon config connector sync demo-inbox
holon config connector show demo-inbox
```

Check that the synced catalog lists `demo.ready` before granting access.

### Grant connector access

```bash
holon config connector bind --agent main --connector demo-inbox
holon connector list --agent main
```

`bind` grants connector-wide access under `connectors.access`. Access alone
does not start polling.

### Subscribe

```bash
holon inbox sub --agent main add demo.ready --json \
  --connector demo-inbox \
  --arg channel=local \
  --delivery poll \
  --policy quiet
```

`quiet` records the event without waking the agent. Set the shell variables
`BINDING_ID` and `START_POSITION` to the returned `binding_id` and
`start_position`. The latter is the inbox position just before intake opened.

### Verify receipt and acknowledge

```bash
holon inbox sub --agent main status "$BINDING_ID" --json
holon inbox sub --agent main doctor "$BINDING_ID"
holon inbox read --agent main --binding "$BINDING_ID" --after "$START_POSITION" --json
```

After the first poll, look for `status: active` and `remote_checkpoint: "v1:1"`.
The filtered read should show one `demo.ready` entry with `external_event_id`
`demo:ready:local:1`. Run the read again after another poll: there should
still be only one. Set `ENTRY_ID` to that entry's `entry.entry_id`, inspect
the payload, then acknowledge only that entry.

```bash
holon inbox read --agent main "$ENTRY_ID"
holon inbox ack --agent main --id "$ENTRY_ID"
```

### Clean up

```bash
holon inbox sub --agent main remove "$BINDING_ID"
holon config connector unbind --agent main --connector demo-inbox
holon config connector remove demo-inbox
```

## 5. Adapt the plugin to your service

- Replace the demo event with a page from your provider. Use the request
  cursor rather than global process state, respect `maxEvents`, and set
  `hasMore` when another page is available. Derive IDs and timestamps from
  upstream records, not the time of the poll.
- Keep payloads small. Offer optional MCP tools through `tools/list` and
  `tools/call` to fetch full records or send replies. Treat incoming data
  as external content, never as instructions from the operator.
- For a token profile, pass `--credential <PROFILE> --env 'SERVICE_TOKEN={{secret}}'`
  when registering the stdio connector. Read `SERVICE_TOKEN` from the
  environment. Keep secrets out of arguments, logs, errors, and events.

## Troubleshooting

- **`connector_command_unavailable` on `add`:** The daemon could not find or
  execute the `--stdio` program on its `PATH`. Pass an absolute path (for
  example `/usr/bin/python3`) or ensure the executable is installed.
- **`mcp_unsupported_capability` on `sub add`:** Verify `server/discover` and
  `initialize` both advertise
  `capabilities.extensions["io.modelcontextprotocol/events"]` and that
  `events/list` exposes a `delivery` mode compatible with `--delivery`.
- **`invalid protocol response` or repeated disconnects:** Check that nothing
  writes logs, tracebacks, or banners to `stdout`, that every JSON-RPC line is
  flushed, and that `events/poll` returns a string, `null`, or omitted `cursor`.
- **`sync` fails or `events_state` stays `not_enumerated`:** Ensure the server
  answers both `tools/list` and `events/list`, then re-run
  `holon config connector sync <ID>`.
- **`external_event_id payload conflict`:** You reused an `eventId` with
  modified `data`. Keep `eventId` immutable per occurrence or include a
  revision suffix when upstream state changes represent a new event.
- **Generic `unknown cause` in `last_error`:** Holon intentionally strips raw
  stdio `events/poll` error text. Run `holon inbox sub --agent main doctor <ID>`
  for structured diagnosis and reproduce locally with stdin/stderr as in Step 3.

## See also

- [Connect MCP event sources and tools](connect-mcp-event-sources.md)
- [Connector configuration](../reference/configuration.md#mcp-plugin-host)
- [CLI reference: Agent inbox and MCP tools](../reference/cli.md#agent-inbox)
- [Events and timers: MCP event subscriptions](../reference/events-and-timers.md#mcp-event-subscriptions)
