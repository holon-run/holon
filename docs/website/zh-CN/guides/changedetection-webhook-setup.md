---
title: 用自托管 changedetection.io 让网页变更唤醒 Holon agent
summary: "自托管 changedetection.io 监控任意网页，检出变更后通过 webhook 回调唤醒 Holon agent：Docker 部署、watch 与通知配置、端到端验证，全程本地闭环。"
order: 189
---

# 用自托管 changedetection.io 让网页变更唤醒 Holon agent

changedetection.io 是开源（Apache-2.0）的网页变更监控工具：你告诉它盯住哪个 URL，它在内容变化时通过通知渠道（含自定义 webhook）告诉你。把它接到 Holon 的外部回调入口后，「某个网页变了」就变成一条能唤醒 agent 的事件——agent 被唤醒后可以自己去读变更内容、更新任务、或按你预先写好的规则行动。本文给出从部署到端到端验证的完整流程，全部步骤在一台机器上即可复现，不需要任何外部账号。

本文场景对应 Holon 的[连接外部事件](./connect-external-events.md)工作流：webhook 只是一个唤醒信号（`wake_hint`），agent 醒来后检查外部状态再决定下一步。changedetection.io 0.70 版本还内置了 MCP server 接口，可作为工具面接入，本文不展开。

## 前置条件

- 一台已安装 Docker 并预载 changedetection.io 镜像的一次性 Linux 虚拟机。
- 隔离虚拟机前，准备好可离线运行的本地模型，并配置专用的 Holon 测试 agent 使用该模型。不要在虚拟机中放置真实凭据。
- Holon 0.59.0 或更高（支持外部回调入口 `POST /api/callbacks/wake/:token`；v0.64.0 起提供 `holon agent trigger`，更早版本可用兼容命令 `holon agent reset-callback`）。
- changedetection.io 0.70.3（2026-11-10 实测版本）。

## 第 1 步：部署 changedetection.io

**执行下列任何命令前，先将虚拟机与所有外部网络隔离，并在整个测试期间保持隔离。** Holon 和测试页也要在同一台虚拟机内运行。host 网络让容器能通过回环地址访问二者，但在此模式下 Docker 会忽略 `-p`，默认无需登录的管理界面可能通过虚拟机的其他网络接口在 5000 端口对外开放。

**仅限隔离的本机测试，禁止用于生产环境。** 示例会放宽 SSRF 防护，让 watch 能访问回环地址上的测试页。确认隔离后，才可在同一 Bash 会话中将 `ISOLATED_TEST_ONLY` 设为 `true`，否则下列命令不会启动容器。

```bash
[[ ${ISOLATED_TEST_ONLY:?请先确认虚拟机已隔离} == true ]] &&
  docker run -d --name changedetection \
    --network host \
    -e "ALLOW_IANA_RESTRICTED_ADDRESSES=$ISOLATED_TEST_ONLY" \
    -v "$PWD/cdet-data:/datastore" \
    dgtlmoon/changedetection.io:0.70.3
```

两个实测要点：

- **数据卷挂载点是 `/datastore` 而不是 `/data`**。0.70.3 镜像内的数据目录是 `/datastore`（每个 watch 一个 `<uuid>/watch.json`，外加全局 `changedetection.json`）。挂错到 `/data` 不会有任何报错，重启后配置全部丢失——这是最常见的坑。
- 启用 `ALLOW_IANA_RESTRICTED_ADDRESSES` 会放宽 changedetection.io 的 SSRF 防护（GHSA-rph4-96w6-q594），不仅允许访问回环地址，还允许访问私有地址。生产环境应保留默认防护，防止内网端口扫描。

启动后在虚拟机内访问 `http://127.0.0.1:5000` 即管理界面。界面无需登录（可用环境变量另设密码），所有操作也可以通过 REST API（`/api/v1/...`，需在 Settings 里生成 API key）完成。

## 第 2 步：准备 watch 目标

本文用同机的一个静态页演示。生产场景可以是任意你能访问的 URL：文档页、发布页、价格页、issue 列表等。

```bash
mkdir -p /srv/watch-target
printf '<html><body><h1>status page v1</h1></body></html>\n' > /srv/watch-target/page.html
python3 -m http.server 8088 --directory /srv/watch-target --bind 127.0.0.1 &
```

在 changedetection.io 界面「Add a watch」填入 `http://127.0.0.1:8088/page.html`，保存后它会立即做第一次快照作为基线。检查节奏默认 3 小时一次，可在 watch 设置里调小（本例为了演示用手动触发：列表页点「Check now」，或 `POST /checknow?uuid=<watch-uuid>`）。

## 第 3 步：获取 Holon 回调能力

Holon 按需创建每个 agent 的默认外部回调 URL。执行 `holon agent trigger url` 获取或按需创建（如要为隔离实验替换已有 token，可用 `holon agent trigger rotate`，或兼容命令 `holon agent reset-callback`）：

```bash
(
  callback_file=$(mktemp) || exit 1
  trap 'rm -f -- "$callback_file"' EXIT
  holon agent trigger url --agent '<agent-id>' > "$callback_file" || exit 1
  jq -r '.delivery_mode' "$callback_file" || exit 1  # 期望 wake_hint
  printf '私有文件：%s\n' "$callback_file"
  read -r -p '完成第 4 步后按回车删除文件。'
)
```

回调 URL 是 capability secret：任何持有者都能唤醒该 agent。命令等待输入时，用本地查看器打开私有文件，只将 `trigger_url`（下文用 `<wake-url>` 占位）复制到第 4 步的 changedetection.io 配置中，不要将其输出到终端或日志。关闭查看器后按回车删除文件。

agent 侧在等待期间注册外部等待（这是 agent 工具调用，不是 HTTP 配置）：

```json
{"wake": "external", "resource": "cdet:watch:<watch-uuid>", "reason": "网页变更后检查最新内容", "delivery": "silent"}
```

## 第 4 步：配置 watch 的 webhook 通知

编辑 watch，在 Notifications 区填写：

| 字段 | 实测值 | 说明 |
|---|---|---|
| Notification URL | `json://127.0.0.1:7878/api/callbacks/wake/<token>` | apprise JSON 渠道，即把 `<wake-url>` 的 `http://` 换成 `json://`。apprise 会向该地址发 JSON POST |
| Notification Title | `changedetection: {{watch_title}} changed` | 模板变量在 apprise 侧渲染 |
| Notification Body | `watch {{watch_url}} detected a change; event id {{watch_uuid}}` | 随 payload 发出 |
| Notification Format | `text` | **必须小写**；填 `Text` 会在发送时报 `Invalid notification format: "Text"`，通知静默失败 |

通知格式合法值为 `text` / `html` / `htmlcolor` / `markdown` / `System default`（`System default` 默认 `htmlcolor`）。`json://` 渠道最终 POST 的 payload 形如：

```json
{"version": "1.0", "title": "...", "message": "...", "attachments": [], "type": "info"}
```

## 第 5 步：端到端验证

1. 修改目标页内容（v1 → v2），点「Check now」。
2. changedetection.io 日志应出现 `Change detected in UUID <uuid>`（实测从触发到检出 <1s），随后是 `Notifying 1 service(s)`。`JSON POST URL` 日志可能包含完整回调 URL，不要分享未脱敏的日志。
3. agent 被 wake 唤醒续跑：`holon tail --agent <agent-id> --include-progress` 可见新 turn 与「外部唤醒已到达」进度；agent 自查目标页确认新内容后交付结论。

反向用例实测（0.70.3 × Holon 0.59.0，2026-11-10~19）：

| 用例 | 行为 |
|---|---|
| 无效回调 token | Holon 返回 403 + `{"code":"forbidden","error":"invalid callback token","ok":false}`，不唤醒 |
| watch 目标 404 | 不视为变更、不发通知（保留旧快基线，日志 `checksum ... the same, nothing todo`），无误报 |
| 通知端点超时 | apprise 记录 `Connection error ... Read timed out`，watch 状态页可见失败记录 |
| 通知端点不可达（connection refused） | 单次尝试即失败，无自动重试（150s 观察窗内仅 1 次投递）；`last_notification_error` 立即置位，本次变更通知丢失（2026-11-19 实测） |
| 通知端点返回非 2xx（HTTP 500） | 同样单次投递无重试（假端点仅收到 1 次 POST）；失败记入 watch 状态（`Notification error detected, goto notification log.`），本次变更通知丢失（2026-11-19 实测） |

## 投递语义：单次投递、不去重、不重试

端到端时延实测（0.70.3 × Holon 0.59.0，2026-11-18/19）：

| 环节 | 实测值 |
|---|---|
| 检出变更 → 通知 POST | <30ms |
| 通知 POST → Holon admission | ~26ms |
| admission → agent 实际续跑 | 44–125s（Holon 调度节奏，非承诺值） |

投递行为决定了消费方该怎么写：

- **单次投递、无重试**：apprise 对不可达端点和非 2xx 响应都只尝试一次，失败立即记录到 watch 状态，本次变更通知即丢，直到下次变更才再次触发。
- **投递层不去重**：同一 watch 连续变更会逐次通知（不合并事件）；Holon 侧对密集到达的 wake hint 有合并（coalesce），agent 可能一次续跑覆盖多条通知。
- **消费方幂等**：agent 醒来后应以目标页当前内容为准做幂等处理（按内容 hash 或自身版本号判断），不要依赖「每次通知恰好处理一次」。

工程含义：webhook 唤醒是 best-effort 信号——适合「有变化就来瞧一眼」的场景，不适合要求每条事件必达的审计/计费类集成。本场景天然能弥补丢失窗口：agent 醒来读的是页面最新内容，漏掉中间态不影响最终一致。

## 已知问题：wake 回调响应延迟（历史间歇现象）

早期验证（2026-11-10，Holon 0.59.0）中曾出现 `POST /api/callbacks/wake/:token` 对有效 token 不及时返回 HTTP 响应（发送方 4s/30s 超时均收不到 ack，但 delivery 实际生效且唤醒延迟可达分钟级）的情况，详见历史记录 [holon-run/holon#4016](https://github.com/holon-run/holon/issues/4016)（已于 2026-11-19 作为 [holon-run/holon#4043](https://github.com/holon-run/holon/issues/4043) 同类个例按 `not_planned` 关闭，未单独宣称修复）。

2026-11-18 在同一 Holon 0.59.0 上的复测中，通知 POST 后 ~26ms 即被 Holon admission 接受，未再观察到响应挂起，端到端延迟主要由调度节奏主导（见上文「投递语义」）。若在部分环境仍遇到客户端超时噪音：

- changedetection.io（apprise 默认 4s 超时）记录「失败」时，事件仍可能已送达，不要据此立即重配或轮换 URL；
- 如需延长 apprise 超时，可在通知 URL 追加超时参数（apprise 通用参数）降低误报噪音；
- 需要精确判断是否送达时，以 agent 侧 tail/状态为准，不要依赖 HTTP 状态码。

## 排错速查

| 现象 | 原因与处理 |
|---|---|
| 重启后 watch 全部丢失 | 数据卷挂到了 `/data`；改挂 `/datastore` |
| 添加 watch 报 400（自动化/API 场景） | 表单有 CSRF 保护：先 GET 页面取 `csrf_token` 与 session cookie 再 POST |
| 添加本机 URL 报不可达/拒绝 | 仅在隔离测试虚拟机内检查是否按第 1 步显式允许访问回环地址。生产环境不要放宽 SSRF 防护 |
| 通知报 `Invalid notification format: "Text"` | 格式字段必须用小写合法值（`text`/`html`/`markdown` 等） |
| 通知报 `Read timed out` 但 agent 确实被唤醒 | Holon #4016 的响应挂起问题，见上一节 |
| agent 没被唤醒 | 确认 agent 已注册 `WaitFor(wake=external)` 且未停止；停止的 agent 会吊销其全部外部 trigger，发送方保存的旧 URL 随之失效 |
| 通知只失败一次、之后不再发 | 正常行为：apprise 单次投递不重试，失败记入 watch 状态，下次变更才再次触发（见「投递语义」） |

## 清理

验证结束后：删除 watch 与容器（`docker rm -f changedetection` 及数据卷），删除测试页进程与文件；用 `holon agent trigger revoke --agent <agent-id>` 显式吊销测试回调（或停止 agent 以吊销其 trigger），并确认第 3 步的私有文件已删除。
