---
title: "CLI：运行时、Daemon 与配置文件"
summary: 管理连接配置文件、远程 CLI、daemon、HTTP 服务、终端 UI 与调试工具的 CLI 命令和关键参数。
order: 10.5
---

# CLI：运行时、Daemon 与配置文件

管理连接配置文件、远程 CLI、daemon、HTTP 服务、终端 UI 与调试工具的 CLI 命令和关键参数。

返回 [CLI 参考](./cli.md) 查看命令树。

## 连接配置文件与远程 CLI

命名连接配置文件存放在 `$HOLON_HOME/profiles.toml`，只保存连接元数据
（规范化的 `scheme://host[:port]` origin、可选的
`$HOLON_HOME/credentials.json` 引用、按配置文件记录的 LAN HTTP 确认，
以及创建时的 `instance_id`）。原始 Token、配对票据与会话机密绝不会写入
`profiles.toml`。内置的 `local` 配置文件始终可用，且不能被覆盖或删除。

把根级 `--profile <NAME>` 标志放在子命令**之前**，即可把 CLI 读取、写入、
流式输出、消息收发或 `tui` 路由到远程 daemon：

```bash
# 离线管理配置文件
holon profile add server https://server.example.com --credential server-token
holon profile pair lab [--session-store system|file]
holon profile list
holon profile show lab
holon profile check lab
holon profile remove lab

# 认证、确认身份并退出登录
holon --profile cloud login [--device] [--session-store system|file]
holon --profile lab whoami
holon --profile lab logout

# 运行远程 CLI 命令
holon --profile lab agent list
holon --profile lab agent get worker
holon --profile lab tail --agent worker --include-progress --follow
holon --profile lab prompt --agent worker "Summarize status"
holon --profile lab agent send --from peer-a peer-b "Check status"
holon --profile lab agent invoke --from peer-a --agent peer-b "Audit PR"
holon --profile lab agent invocation <INVOCATION_ID> --wait-ms 10000
holon --profile lab agent enqueue --agent peer-b "Continue verification"
```

- **配置文件管理（`holon profile`）：**
  `add NAME URL [--credential <CREDENTIAL_PROFILE>]` 注册配置文件；
  `list` 与 `show NAME` 离线查看元数据；`check NAME` 探测连通性、
  `/api/auth/method` 能力发现、认证与所需握手能力，且不会启动本地
  daemon；`remove NAME` 删除配置文件并清除其本地会话，同时保留
  `credentials.json` 中的共享凭据；`pair NAME [--session-store system|file]`
  以隐藏终端输入读取一次性配对链接（`<origin>/login#pair=<ticket>`），
  确认规范化目标（必要时确认 LAN HTTP 风险），再通过
  `POST /api/auth/pairing/redeem/native` 兑换。根级 `--profile` 不能与
  `holon profile` 子命令组合使用。
- **OIDC 登录（`holon --profile NAME login`）：** 面向配置了 `redirect_uri`
  的 `auth.mode = "oidc"` 服务器认证。默认打开浏览器并在 `127.0.0.1`
  绑定临时回环回调；`--device` 走跨设备浏览器授权，适合 SSH 或无头终端，
  不需要打开浏览器，也不绑定端口。服务器通过 `GET /api/auth/method` 上的
  `native_oidc_loopback` 与 `device_login` 声明支持。`login` 拒绝 `local`
  与静态 Token 配置文件。
- **身份与退出（`whoami`、`logout`）：** `whoami` 查询服务器实际认证身份
  （`GET /api/auth/session/me`）。`logout` 分两步执行：先尝试远程吊销会话
  （`POST /api/auth/session/logout`），再移除本地会话副本；即使远程吊销
  失败，本地副本也会被清除并给出警告。`logout` 不会改动静态 Token 或
  其他配置文件。
- **共享会话存储：** 会话按
  `(HOLON_HOME, profile, canonical origin, instance_id)` 隔离，配置文件之间
  绝不复用会话；重新创建已删除的配置文件也不会继承旧会话。默认使用系统
  安全存储（macOS Keychain 或 Linux Secret Service），绝不静默降级为文件。
  显式选用受限文件存储（`$HOLON_HOME/sessions.json`，权限 `0600`）的方式：
  `--session-store file`、`profiles.toml` 中的
  `[session_store] backend = "file"`，或 `HOLON_SESSION_STORE=file`。同一
  用户的 CLI 与 TUI 进程按配置文件共享登录，机密不会复制到环境变量、
  `AgentHome` 或工作区。
- **远程目标与兼容性规则：**
  - 单 Agent 远程命令必须显式指定目标（`--agent`、`<AGENT_ID>` 或
    `--from`），且拒绝 `self`。
  - 远程 `prompt` 以当前配置文件认证的 operator 主体执行。携带本地调用方
    声明（`HOLON_CALLER_AGENT_ID`）时，它只作为溯源元数据记录，既不用于
    认证，也不会切换身份。携带该声明时，CLI 会先确认远端 daemon 能确认
    prompt 来源（匹配的干净 Git 构建，或稳定版远端 daemon `>= 0.66.0`）；否则
    不会发出该 prompt。
  - 远程 `agent send` 与 `agent invoke` 接受显式 `--from <ID>`，表示在远端
    daemon 上解析的发送方或委派方，认证所用的配置文件主体会单独审计。
    对已存在的目标省略 `--from` 时，命令会以认证主体发送跨节点消息或调用，
    不会回退到本地调用方：

    ```bash
    holon --profile lab agent send peer-b "Record this"
    holon --profile lab agent invoke --agent peer-b "Reply with the status"
    holon --profile lab agent invocation <INVOCATION_ID>
    ```

    跨节点 `send` 拒绝 `--from self` 以及 peer 路由、关联或幂等选项。不带
    `--from` 的跨节点 `invoke` 只接受已有目标并返回 `invocation_id`；带显式
    `--from` 时沿用 Agent 间调用路径并返回任务句柄。对于绑定主体的调用，需要另用
    `holon --profile lab agent invocation <INVOCATION_ID> --wait-ms <MS>` 等待。
    `--new-subagent` 与 `--reply-timeout-ms` 仍必须配合显式 `--from`。
    `agent invocation` 只支持非本地 `--profile`，且仅同一认证主体可用：未知、
    无权访问、已删除或重建的目标都没有可用句柄。`--wait-ms` 在前台按预算
    轮询，超时后 `status` 保留为 `pending`，绝不重发或取消工作；`replied`
    表示收到回复，不代表所请求的工作已经完成。
  - 远程 `agent enqueue` 必须显式 `--agent`，并在发送任何写入前检查
    `GET /api/control/runtime/status`：远端 daemon 必须上报
    `control_protocol_version >= 1`，且产品兼容
    `>= v0.64.0-beta.20261224`（或 `> 0.64.0` / 精确构建匹配）；更旧的
    构建会在投递前被拒绝。
  - 纯静态命令（`docs`、`commands`、`config schema`）即使设置了
    `--profile` 也保持本地执行，不访问网络。
- **仅本地命令拒绝（退出码 `2`）：** 管理本地进程、本地 SQLite 数据库、
  本地机密，或语义含糊的相对路径的命令，会在读取本地文件、数据库、机密
  或建立网络连接之前以退出码 `2` 拒绝。代表性示例包括 `context`、
  `serve`、`onboard`、`run`、`solve`、`memory-index rebuild`、
  `models-dev *`、`events tail --offline`、
  `daemon start|restart|prepare-update|logs|validate-startup`（以及不带
  `--retry` 的裸 `daemon quarantine`）、
  `debug latency|runtime-db *|scheduler-*`、
  `config get|list|doctor|web-providers|models refresh|providers doctor`、
  `config credentials --offline|oauth|import|set --package`，以及相对路径
  的 `workspace attach|repair|switch --path`、
  `workspace worktree create|remove --path`、`task run --workdir`、
  `skills add|install`（不带 `--remote`）与
  `config connector import --file`。
- **传输与重试安全：** 配置文件 URL 只接受裸 origin
  （`scheme://host[:port]`；路径、userinfo、查询串、fragment、`0.0.0.0`
  与 `::` 均被拒绝）。请求与重连锁定已校验的 DNS IP，明文 LAN HTTP 需按
  配置文件确认，拒绝转发凭据的 HTTP 重定向，绝不回退到本地 socket 或
  本地配置，也绝不自动重试被中断的非幂等写入。

## 调试与运维工具

Holon 在 `holon debug` 下提供一系列用于检查运行时指标、Trace 追踪与数据库健康状态的运维子命令：

```bash
# 性能、延迟与 Trace 诊断
holon debug latency
holon debug performance
holon debug trace <trace_id>

# 运行时数据库审计、压缩与修复
holon debug runtime-db audit
holon debug runtime-db compact
holon debug runtime-db retention
holon debug runtime-db agent-relations
holon debug runtime-db wait-final-brief-publication --dry-run
holon debug runtime-db turn-settlement

# 调度器状态诊断与恢复
holon debug scheduler-recovery
holon debug scheduler-fixture
```

## Daemon 管理

```bash
holon daemon start
holon daemon start --port 8787 --access tunnel
holon daemon status
holon daemon logs
holon daemon restart
holon daemon stop
```

### 机器可读输出

每个 daemon 子命令都共用 daemon 级的 `--json` 参数，该参数可写在子命令之前或之后：

```bash
holon daemon --json status
holon daemon logs --json --tail 40
```

JSON 模式会在 stdout 上只输出一个 `{ schema_version, command, status, data, error }`
信封，其中 `status` 为 `ok`、`failed` 或 `blocked`。不加 `--json` 时，同一结果
会渲染为有界且脱敏的人类可读文本。两种模式共用 daemon 退出码 `0`、`1`、`20`、
`21` 以及保留的 `22`；详情请参阅[CLI 退出码](./cli-exit-codes.md)与
[Agent 故障排查指南](../guides/troubleshooting.md)。此前未包裹的 daemon JSON
输出已不再保留兼容模式：脚本须改用 `--json` 并读取 `data`。

`daemon logs` 在人类可读输出和 JSON 输出中都会给出 `log_source`，说明后面的日志来自哪里：`managed`（运行中的 daemon 写入规范的 `run/daemon.log`）、`unmanaged`（daemon 继承 stdout/stderr，应改读启动方的输出流，例如 `docker logs` 或 `journalctl`）、`stale`（规范日志早于当前 daemon，因此不显示旧日志）、`unknown`（无法确认日志来源或 daemon 状态，因此不显示日志）、`history`（检查时没有 daemon 在运行，显示的日志与日志健康信息属于历史）。

生命周期命令的 JSON 包含 `process_created`：仅当本次命令创建了返回的 daemon
进程时为 true。幂等 Start 复用已有 daemon 时为 false；成功返回不代表取得进程管理权。
在停止流程中，stop 路径会在短暂延迟后复核进程存活状态，并将僵尸进程（状态 Z 或 X）正确视作
已退出而非仍在运行的守护进程，避免因操作系统进程回收延迟引发多余的 TERM+KILL 失败报警。
`holon daemon status` 通过有界的诊断检查报告就绪状态，并避免等待繁忙的运行时数据库。
daemon 会在启动恢复完成前先行绑定监听端口，因此 `holon daemon status` 会立即返回结构化的 `startup` 阶段进度，而不是拒绝连接。

`last_failure` 是跨重启持久化的 daemon 本地摘要，只覆盖 daemon 自行记录的启动、关闭与运行时轮次失败；该字段为空并不保证没有公开 Agent 失败过。摘要可能来自更早一代 daemon：在外部 supervisor 下重启会保留该摘要，人类可读输出会追加 `(previous run)`，JSON 输出则报告 `last_failure_from_previous_run`。`holon daemon start` 成功启动新运行时后，会在新 daemon 就绪时清除保留的摘要；`holon daemon stop` 在停止运行中的 daemon 时，会连同其他 run 状态一并移除该摘要。

`holon daemon quarantine` 直接从磁盘读取最近记录的启动隔离报告，无需连接运行中的
daemon，即使 daemon 已离线也能查看被隔离的 Agent 启动故障。

```bash
holon daemon quarantine
```

如果某个 Agent 因当前 provider recovery 证据无法验证而在构造阶段被隔离，
operator 可运行 `holon daemon quarantine --retry AGENT`，让运行中的 daemon
重新执行正常构造和启动校验。该命令不修复证据；如果校验仍失败，Agent 会继续处于隔离状态。

`holon daemon validate-startup` 在不启动 daemon 的前提下，检查当前二进制是否
可以基于现有运行时目录启动。默认以只读方式运行（只读打开数据库，遇到需要迁移
时以退出码 `22` 报告 `migration_required`）；当 daemon 已停止时，传入 `--migrate`
可在执行同一套校验前先完成待处理的 schema 迁移与回填。
其他只读的离线 CLI 查询命令遵循同一规则，不会隐式执行数据库 schema 迁移。

```bash
holon daemon validate-startup
holon daemon validate-startup --migrate
```

## HTTP 服务端

```bash
holon serve --port 8787
holon serve --port 8787 --token "secret"
holon serve --access tunnel
```

## 终端 UI

```bash
holon --profile lab tui
holon tui
holon tui --no-alt-screen
holon tui --connect http://remote:8787 --token "secret"
```

## `holon serve` 参数

`serve`、`daemon start` 和 `daemon restart` 会从
`HOLON_HOME/daemon/serve_profile.json` 继承已接受的启动配置，干净退出删除
`run/daemon.json` 不影响它；stop 和 prepare-update 也不清除该文件。
优先级为：显式 CLI > 明确提供的启动环境变量 > profile >
仅迁移时使用的有效旧 metadata > 默认。`HOLON_HTTP_ADDR` 和
`HOLON_CONTROL_TOKEN` 可显式覆盖；环境变量未设置不算覆盖。
对 `serve`、`daemon start` 与 `daemon restart`，数字型 `PORT` 变量
（容器平台通用约定）作为通配监听默认值（`0.0.0.0:$PORT`）生效：低于
`HOLON_HTTP_ADDR` 与显式 CLI，高于继承的 profile，因此持久化的
`HOLON_HOME` 不会把旧端口钉死在重新部署之间。非法 `PORT` 直接启动
失败，而不是静默回退到 loopback 默认值。
启动日志说明来源、覆盖字段及变量名，不输出凭据值。服务管理器持续传入的
CLI/env 仍会覆盖保存值，排查时先看这些诊断。

token-file、web-dist 路径保存为绝对路径，token 内容永不落盘。内联或环境
token 只保存 `external_required` 标记；下次即使监听 loopback，也必须明确
提供 token 或 token-file。文件缺失或内容为空会拒绝启动，不降级为无认证。
只覆盖认证字段不会改变网络、桌面等设置。

serve/start/restart 的 `--reset-serve-options` 显式丢弃继承配置，再按当前
CLI/env/默认解析，例如：

```bash
holon daemon restart --reset-serve-options --access local
```

参数、凭据读取、进程身份或幂等 start 配置冲突等校验失败，不覆盖 profile
也不停旧进程。合法意图一旦接受，后续 bind/readiness 失败仍保留该意图，
但不代表启动成功；请查看 daemon status 和日志。损坏或不支持的 profile
会报错，不静默使用默认值；stop 和 prepare-update 仍可在核验运行身份后
安全停机，不读取或替换损坏的 profile。旧 binary 不读新 profile，降级需显式传入
参数与凭据；旧版本已经删除的历史参数无法恢复。

| 参数 | 说明 |
|--------|-------------|
| `--port <PORT>` | 监听端口 |
| `--host <HOST>` | 绑定主机 |
| `--listen <ADDR>` | 监听地址 |
| `--access <MODE>` | `local`、`tunnel`、`cloudflare`、`lan`、`tailnet` |
| `--token <TOKEN>` | 用于鉴权的 Bearer token |
| `--token-file <PATH>` | 从文件读取 token |
| `--advertise <URL>` | 对外公布的 URL |
| `--cloudflare-token-file <PATH>` | Named Tunnel connector token 文件；要求 cloudflare 模式与 HTTPS 公网域名 |
| `--web-dist <PATH>` | Web 静态资源目录，保存为绝对路径 |
| `--reset-serve-options` | 丢弃继承配置，使用明确的 CLI/env 与默认值 |
| `--desktop-integration[=true\|false]` | 允许已授权调用操作 daemon 主机 Finder；仅支持 macOS，与 LAN/Serve 无关，默认关闭 |
| `--desktop-integration-if-unconfigured` | 仅在生命周期锁内接受请求时仍无 profile 或有效旧配置才开启桌面集成；显式 desktop 参数优先，不能与 reset 组合 |

## `holon daemon start` 参数

| 参数 | 说明 |
|--------|-------------|
| `--port <PORT>` | Daemon 端口 |
| `--access <MODE>` | 访问模式（与 serve 相同） |
| `--host <HOST>` | 绑定主机 |
| `--listen <ADDR>` | 监听地址 |
| `--token <TOKEN>` | 鉴权 token |
| `--token-file <PATH>` | 从文件读取 token，仅保存绝对路径 |
| `--advertise <URL>` | 对外公布的 URL |
| `--cloudflare-token-file <PATH>` | 与 serve 相同；仅保存绝对路径，不保存 connector token |
| `--web-dist <PATH>` | Web 静态资源目录 |
| `--reset-serve-options` | 与 serve 相同；daemon restart 也支持 |
| `--desktop-integration[=true\|false]` | 与 serve 相同；restart 继承设置，除非显式覆盖 |
| `--desktop-integration-if-unconfigured` | 与 serve 相同，restart 也支持；仅为首次启动请求提示，不持久化为覆盖参数 |
