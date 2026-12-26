"""Strict, keyless subprocess for the three standard ACP profile tests."""
import json
import os
from pathlib import Path
import sys

profile = sys.argv[1]
case = Path("case").read_text() if Path("case").exists() else ""
assert sys.argv[2:] == (["--profile", "acp"] if profile == "dsh" else [])
assert not {"GEMINI_API_KEY", "GH_TOKEN", "GOOGLE_API_KEY"} & os.environ.keys()
if profile == "codex":
    assert os.environ["CODEX_PATH"] == "/fixture/codex"
if profile == "claude-code":
    assert os.environ["CLAUDE_CODE_EXECUTABLE"] == "/fixture/claude"


def option(key, values, category):
    return dict(id=key, type="select", name=key, category=category, currentValue=values[0],
                options=[dict(name=v, value=v) for v in values])


options = {
    "model": option("model", ["first", "second"], "model"),
    "reasoning_effort": option("reasoning_effort", ["low", "high"], "thought_level"),
}
if profile != "dsh":
    options["mode"] = option("mode", ["unsafe", "workspace-write" if profile == "codex" else "default"], "mode")
if profile == "codex":
    options["mode"]["options"].append(dict(name="read-only", value="read-only"))
if case in options:
    del options[case]


def send(**fields):
    print(json.dumps(dict(jsonrpc="2.0", **fields)), flush=True)


def update(event, **fields):
    send(method="session/update", params=dict(sessionId="shared-id", update=dict(sessionUpdate=event, **fields)))


for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if not method:
        continue
    params = request.get("params", {})
    with open("wire", "a") as log:
        print(method, params.get("configId", "") + "=" + params.get("value", ""), file=log)
    if method == "initialize":
        result = dict(protocolVersion=42 if case == "version" else 1,
                      agentCapabilities=dict(loadSession=case != "fresh"), authMethods=[])
    elif method in ("session/new", "session/load"):
        assert Path(params["cwd"]).resolve() == Path.cwd()
        assert not params.get("additionalDirectories") and "_meta" not in params
        if case == "auth":
            print("secret-fixture", file=sys.stderr)
            send(id=request["id"], error=dict(code=-32000, message="secret-fixture"))
            continue
        result = dict(sessionId="shared-id", configOptions=list(options.values()))
    elif method == "session/set_config_option":
        item = options[params["configId"]]
        assert params["value"] in [v["value"] for v in item["options"]]
        item["currentValue"] = params["value"]
        result = dict(configOptions=list(options.values()))
        if case.startswith("notify-") and params["configId"] == "reasoning_effort":
            response = json.dumps(dict(jsonrpc="2.0", id=request["id"], result=result))
            if case == "notify-missing":
                del options["mode"]
            elif case != "notify-same":
                options["mode"]["currentValue"] = "workspace-write"
            change = dict(sessionUpdate="config_option_update", configOptions=list(options.values()))
            notification = json.dumps(dict(jsonrpc="2.0", method="session/update",
                                           params=dict(sessionId="shared-id", update=change)))
            frames = [response, notification]
            if case == "notify-before":
                frames.reverse()
            print("\n".join(frames), flush=True)
            continue
    elif method == "session/prompt":
        assert options["model"]["currentValue"] == "second"
        assert options["reasoning_effort"]["currentValue"] == "high"
        assert "mode" not in options or options["mode"]["currentValue"] != "unsafe"
        if Path("fault").exists():
            Path("accepted").touch()
            fault = Path("fault").read_text()
            if fault == "disconnect":
                sys.exit(1)
            if fault == "error":
                send(id=request["id"], error=dict(code=-32603, message="queued"))
            continue
        update("tool_call", toolCallId="job", title="read", status="completed", kind="read")
        update("agent_message_chunk", content=dict(type="text", text="answer"))
        result = dict(stopReason="end_turn")
    elif method == "session/cancel":
        update("agent_message_chunk", content=dict(type="text", text="late"))
        continue
    else:
        raise AssertionError(method)
    send(id=request["id"], result=result)
