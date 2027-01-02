---
title: "开发 AgentInbox 插件"
summary: "用 Python 编写 MCP 轮询插件，离线验证协议，再向 Holon Agent 的收件箱投递一条事件，不唤醒 Agent。"
order: 109
---

# 开发 AgentInbox 插件

AgentInbox 插件是一个 MCP 服务器，通过 `io.modelcontextprotocol/events` 扩展提供事件。Holon 轮询插件，把事件保存到 Agent 的收件箱，并决定何时唤醒 Agent。你不需要单独运行 AgentInbox 服务、安装 SDK 或注册软件包。

这个示例会为每个频道生成一条 `demo.ready` 事件。离线测试只需要 Python 3.8 或更高版本。接入 Holon 时，还需要在本机启动 daemon，并准备一个测试 Agent。

## 1. 编写 stdio 轮询插件

将脚本保存为 `demo_plugin.py`，放在 daemon 可读取的目录下。它只用 Python 标准库，无需联网或配置凭据。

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

## 2. 核对协议行为

- **发现能力。** 在 `server/discover` 和兼容旧客户端的 `initialize` 响应中声明事件扩展。不要回复没有 `id` 的通知。插件没有工具时，`tools/list` 返回空列表。
- **订阅。** 用 `events/list` 描述事件、参数（`inputSchema`）和投递方式 `delivery: ["poll"]`。处理 `events/poll` 时再次校验参数。stdout 每行只写一条 JSON-RPC 消息，写完立即刷新。日志只写到 stderr。
- **重放。** 首次轮询的游标为 `null`。每条事件都要有稳定的 `eventId`、事件名、RFC 3339 时间戳和 JSON 格式的 `data`。从同一游标重试时，同一条事件的 ID 和数据必须保持一致。Holon 会在同一代订阅内去重。若 ID 相同而数据不同，Holon 会报冲突。
- **续传。** Holon 下次轮询时会发回上次提交的游标。响应中的非空字符串会替换游标，`""` 表示保留，`null` 或省略字段表示清除。若上游已无法从旧游标重放，返回 `truncated: true` 标明历史记录有缺口。示例还会清除游标，让下一次轮询从头开始。

## 3. 离线验证插件

在脚本所在目录运行以下命令，通过 stdin 发送请求：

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

预期收到 6 行单行 JSON 响应（`notifications/initialized` 无响应）：

1. `id: 1` 声明了 `extensions["io.modelcontextprotocol/events"]`。
2. `id: 2` 返回 `{"tools":[]}`。
3. `id: 3` 列出 `demo.ready`，且 `"delivery":["poll"]`。
4. `id: 4` 返回一条 `demo.ready` 事件（`eventId: "demo:ready:local:1"`）和 `"cursor":"v1:1"`。
5. `id: 5` 返回 `"events":[]` 和 `"cursor":""`（保持检查点不变）。
6. `id: 6` 返回 `"events":[]`、`"cursor":null` 和 `"truncated":true`。

## 4. 将事件投递到 Holon

在同一目录下以操作员身份运行以下命令。把 `main` 换成测试 Agent 的 ID。`add` 可以更新已有连接器，所以如果 `demo-inbox` 已被占用，请在所有命令中换用一个**未使用的连接器 ID**。

### 注册并发现事件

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

确认同步后的事件列表中有 `demo.ready`，再授予访问权限。

### 授予连接器访问权限

```bash
holon config connector bind --agent main --connector demo-inbox
holon connector list --agent main
```

`bind` 在 `connectors.access` 下授予连接器级访问权限。仅有访问权限不会启动轮询。

### 创建订阅

```bash
holon inbox sub --agent main add demo.ready --json \
  --connector demo-inbox \
  --arg channel=local \
  --delivery poll \
  --policy quiet
```

`quiet` 只记录事件，不唤醒 Agent。将返回的 `binding_id` 和 `start_position` 分别赋给 shell 变量 `BINDING_ID` 和 `START_POSITION`。后者是订阅开始接收事件前的收件箱位置。

### 验证收件并确认

```bash
holon inbox sub --agent main status "$BINDING_ID" --json
holon inbox sub --agent main doctor "$BINDING_ID"
holon inbox read --agent main --binding "$BINDING_ID" --after "$START_POSITION" --json
```

首次轮询后，确认 `status` 为 `active`，`remote_checkpoint` 为 `"v1:1"`。按订阅筛选后应只看到一条 `demo.ready`，其 `external_event_id` 为 `demo:ready:local:1`。等下一次轮询后再读一次，确认没有重复条目。将这条记录的 `entry.entry_id` 赋给 `ENTRY_ID`，检查载荷后只确认这一条。

```bash
holon inbox read --agent main "$ENTRY_ID"
holon inbox ack --agent main --id "$ENTRY_ID"
```

### 清理

```bash
holon inbox sub --agent main remove "$BINDING_ID"
holon config connector unbind --agent main --connector demo-inbox
holon config connector remove demo-inbox
```

## 5. 接入真实服务

- 用上游 API 返回的一页记录替换示例事件。以请求中的游标为准，不要用进程全局变量记录进度。每页最多返回 `maxEvents` 条事件，还有下一页时设置 `hasMore: true`。用上游记录生成事件 ID 和时间戳，不要用轮询时间。
- 只在事件里放必要的数据。需要获取全文或发送回复时，可以通过 `tools/list` 和 `tools/call` 提供工具。把收到的数据视为外部内容，不要当作操作员指令。
- 如果凭据配置中存放的是令牌，注册 stdio 连接器时添加 `--credential <PROFILE> --env 'SERVICE_TOKEN={{secret}}'`，然后从环境变量 `SERVICE_TOKEN` 读取令牌。不要把密钥写进命令行参数、日志、错误消息或事件。

## 故障排查

- **`add` 返回 `connector_command_unavailable`：** daemon 无法在其 `PATH` 中找到或执行 `--stdio` 指定的程序。请改为绝对路径（如 `/usr/bin/python3`），或先安装对应可执行文件。
- **`sub add` 返回 `mcp_unsupported_capability`：** 检查 `server/discover` 与 `initialize` 是否都声明了 `capabilities.extensions["io.modelcontextprotocol/events"]`，以及 `events/list` 声明的 `delivery` 模式是否与 `--delivery` 兼容。
- **出现 `invalid protocol response` 或频繁断连：** 检查是否有日志、堆栈或启动横幅写到了 `stdout`，每条 JSON-RPC 输出是否已 flush，以及 `events/poll` 返回的 `cursor` 是否为字符串、`null` 或省略。
- **`sync` 失败或 `events_state` 停留在 `not_enumerated`：** 确认插件同时响应了 `tools/list` 与 `events/list`，然后重新执行 `holon config connector sync <ID>`。
- **出现 `external_event_id payload conflict`：** 相同 `eventId` 对应了不同的 `data` 内容。保持每次事件发生的 `eventId` 不可变；若上游状态变化属于新事件，请在 ID 中加入版本或修订后缀。
- **`last_error` 只显示 `unknown cause`：** Holon 默认不保留 stdio `events/poll` 的原始错误文本。先用 `holon inbox sub --agent main doctor <ID>` 查看结构化诊断，再按第 3 节方式在本地通过 stdin/stderr 复现排查。

## 另请参阅

- [接入 MCP 事件源与工具](connect-mcp-event-sources.md)
- [连接器配置](../reference/configuration.md#mcp-plugin-host)
- [CLI 参考：Agent 收件箱与 MCP 工具](../reference/cli.md#agent-收件箱)
- [事件与定时器：MCP 事件订阅](../reference/events-and-timers.md#mcp-事件订阅)
