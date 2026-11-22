"""Local MCP 2026-07-28 Events fixture, backed by an append-only JSON array.

The fixture represents a replayable upstream. It has no local subscriptions,
inbox, per-agent delivery state or ACK endpoint.
"""

import json
from pathlib import Path
import sys

VERSION = "2026-07-28"
EXTENSION = "io.modelcontextprotocol/events"
NAME = "issue.opened"
REPO = "example/project"
FILE = Path(sys.argv[1])
MODE = sys.argv[2] if len(sys.argv) > 2 else "normal"


def dispatch(method, params):
    if params["_meta"]["io.modelcontextprotocol/protocolVersion"] != VERSION:
        raise ValueError("unexpected protocol version")
    if method == "server/discover":
        return {
            "supportedVersions": [VERSION],
            "capabilities": {
                "extensions": {} if MODE == "no-events" else {EXTENSION: {}},
            },
            "_meta": {
                "io.modelcontextprotocol/serverInfo": {
                    "name": "example-issues",
                    "version": "0.1.0",
                },
            },
        }
    if method == "events/list":
        if params.get("cursor") is None:
            return {"events": [], "nextCursor": "more"}
        if params["cursor"] != "more":
            raise ValueError("invalid catalog cursor")
        return {
            "events": [{
                "name": NAME,
                "delivery": ["poll"],
                "inputSchema": {
                    "type": "object",
                    "properties": {"repo": {"const": REPO}},
                    "required": ["repo"],
                    "additionalProperties": False,
                },
                "payloadSchema": {"type": "object"},
            }],
        }
    if method != "events/poll":
        raise LookupError("method not found")
    if params["name"] != NAME or params["arguments"] != {"repo": REPO}:
        raise ValueError("event or repository outside fixture scope")
    source = json.loads(FILE.read_text(encoding="utf-8"))
    if params["cursor"] is None:
        return page([], len(source), False, False)
    start = int(params["cursor"].removeprefix("fixture:"))
    end = min(start + params["maxEvents"], len(source))
    events = [event for event in source[start:end] if event["data"]["repo"] == REPO]
    return page(events, end, MODE == "gap", end < len(source))


def page(events, position, truncated, has_more):
    return {
        "events": events,
        "cursor": f"fixture:{position}",
        "truncated": truncated,
        "hasMore": has_more,
        "nextPollMs": 100,
    }


for line in sys.stdin:
    request = json.loads(line)
    response = {"jsonrpc": "2.0", "id": request["id"]}
    try:
        result = dispatch(request["method"], request["params"])
        response["result"] = {"resultType": "complete", **result}
    except LookupError as error:
        response["error"] = {"code": -32601, "message": str(error)}
    except ValueError as error:
        response["error"] = {"code": -32602, "message": str(error)}
    print(json.dumps(response), flush=True)
