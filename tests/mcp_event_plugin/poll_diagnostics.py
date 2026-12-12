import json
import pathlib
import sys
import time
import uuid

mode, connected_flag = sys.argv[1:]
connected_flag = pathlib.Path(connected_flag)
process_id = uuid.uuid4().hex
taint = (
    "SYNTHETIC_5028_TOKEN https://example.invalid/poll?secret=SYNTHETIC_5028_QUERY "
    "Authorization: Bearer SYNTHETIC_5028_HEADER SYNTHETIC_5028_FREE_TEXT"
)

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    response = {"jsonrpc": "2.0", "id": request["id"]}
    method = request["method"]
    if method in ("server/discover", "initialize"):
        if mode == "connect-timeout" and connected_flag.exists():
            continue
        response["result"] = {
            "protocolVersion": "2026-07-28" if method == "server/discover" else "2025-11-25",
            "capabilities": {"extensions": {"io.modelcontextprotocol/events": {}}},
            "serverInfo": {"name": "poll-diagnostics-fixture", "version": "1.0.0"},
        }
    elif method == "events/list":
        connected_flag.touch()
        response["result"] = {
            "events": [{
                "name": "telegram.bot.updates",
                "inputSchema": {"type": "object"},
                "delivery": ["poll"],
            }],
        }
    elif method == "events/poll":
        if mode == "scripted":
            polls = connected_flag.with_suffix(".polls")
            index = len(polls.read_text().splitlines()) if polls.exists() else 0
            with polls.open("a") as log:
                print(json.dumps({"process": process_id, "cursor": request["params"]["cursor"]}), file=log)
            reply = connected_flag.with_suffix(f".reply-{index}")
            while not reply.exists():
                time.sleep(0.01)
            outcome = json.loads(reply.read_text())
            if outcome == "disconnect":
                sys.exit(0)
            response.update(outcome)
        elif mode == "decode":
            response["result"] = {"events": {"unexpected": taint}}
        else:
            print(taint, file=sys.stderr, flush=True)
            category = {
                "conflict": "GET_UPDATES_CONFLICT",
                "authentication": "AUTHENTICATION_FAILED",
                "unknown": "UNRECOGNIZED_FAILURE",
                "uncategorized": None,
                "invalid": "GET_UPDATES_CONFLICT ",
            }[mode]
            data = {"message": taint}
            if category is not None:
                data["code"] = category
            response["error"] = {
                "code": -32000,
                # All modes use the same prose so only the structured
                # category can distinguish conflict and authentication.
                "message": f"Telegram getUpdates failed (HTTP 409). {taint}",
                "data": data,
            }
    else:
        raise AssertionError(f"unexpected method: {method}")
    print(json.dumps(response), flush=True)
