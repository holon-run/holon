---
title: "为 Agent 配置外部事件 Webhook：从 GitHub 到即时通讯通知响应"
summary: 向内置收件箱发送 Webhook，验证投递、确认单条消息，并轮换或吊销回调地址。
order: 100
---

# 为 Agent 配置外部事件 Webhook：从 GitHub 到即时通讯通知响应

如果 CI 或告警服务能向 Holon 发送 HTTP POST，就可以直接使用内置收件箱 Webhook。下面以 GitHub Actions 为例，先验证消息是否送达，再确认 Agent 能否根据真实的构建结果恢复工作。

如果需要 Holon 主动轮询，请看 [MCP 事件订阅](connect-mcp-event-sources.md)。如果要让 Agent 查询 API，请看 [HTTP 连接器](connect-http-connectors.md)。不同方式需要哪些权限，见[连接器与访问控制](../concepts/connectors-and-access.md)。

## 前置条件

- 已启动的 Holon 运行时、测试用 Agent 和管理其 Webhook 的权限（`ExternalTrigger`）。
- 私密的 Bash 终端，已安装 `holon`、`jq` 和 `curl`。
- 发送方可访问的回调地址。对公网发送方使用 HTTPS，只开放 Webhook 路由，并在请求日志中隐藏路径。

完整的 HTTP 路由、请求头映射、限额与过滤规则请参阅[事件与定时器参考](../reference/events-and-timers.md#收件箱-webhook-与消费契约)。

---

## 操作步骤

### 1. 理解事件唤醒机制（Wake-Hint）与信任边界

投递和恢复工作要分开验证。`202 Accepted` 回执说明 Holon 如何处理了请求。`inserted` 表示条目已保存，但唤醒可能延迟，策略也可能禁止唤醒。

拿到 URL 的人都能发送消息。只把载荷当作线索，读完条目后用可信的只读工具查证。唤醒只通知 Agent，不会自动解除工作项的 `WaitFor(wake="external")`。

---

### 2. 获取 Webhook 回调地址

将 `builder` 换成测试 Agent 的 ID。把 `--agent` 放在 Webhook 子命令之前。先做只读检查：

```bash
AGENT=builder
holon inbox webhook --agent "$AGENT" list
```

该输出经过脱敏，只返回每个绑定的 `webhook_name`、`status`、`token_fingerprint`、唤醒策略以及 `callback_base_url_is_loopback`，不会泄露能力 token。如果 `callback_base_url_is_loopback` 为 `true`，公网云服务将无法访问生成的地址，请先配置外部可达的 `callback_base_url` 或公网隧道。

选择未使用的名称，将地址保存到变量，不在终端打印：

```bash
set +x
WEBHOOK_URL=$(holon inbox webhook --agent "$AGENT" url --name github-ci \
  --policy coalesced --quiet-window-ms 5000 --max-hold-ms 30000 \
  --json | jq -er '.webhook_url')
```

`url` 会修改配置。同名绑定仍有效时，它复用原 token，但会应用传入的策略和过滤条件。省略过滤条件会清空旧规则。只想查看状态时用 `list`。

地址含有密钥（`iwh_…`），不要放进聊天、Issue、共享日志或代码库。完成下方测试后，通过安全渠道把它填入发送方的 Webhook 配置。GitHub 可选 **Workflow runs**，用 `POST` 发送 JSON。

---

### 3. 指示 Agent 启动任务并进入挂起等待

跟踪真实构建时，给 Agent 一个能核验的条件：

> 跟踪 PR #42 最新提交的 CI。收到通知后，先核对构建对应的提交和 PR 最新提交，再检查必需的任务。没跑完就继续等待。失败时只报告，不重试。

Agent 可用 `WaitFor(wake="external", …)` 挂起，并设置 `recheck_after_ms` 定时复查。等待本身不会配置发送方。确认条件满足后，Agent 可用 `PickWorkItem(work_item_id=…, clear_blocker=true, reason=…)` 恢复工作项。

---

### 4. 测试唤醒与端到端闭环验证

在同一私密终端执行。用标准输入传递 URL，避免它出现在 `curl` 的进程参数中：

```bash
printf 'url = "%s"\n' "${WEBHOOK_URL:?}" | curl -q --config - -i -X POST \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: test-delivery-001" \
  -H "X-Holon-Event: workflow_run" \
  -H "X-Holon-Subject: PR #42 CI dry-run" \
  -d '{"repo":"owner/repo","pr":42,"status":"in_progress"}'
```

应返回 `202 Accepted`。实际位置和 ID 以回执为准：

```json
{
  "ok": true,
  "binding_id": "webhook:<agent_id>:github-ci",
  "disposition": "inserted",
  "entry_id": "<entry_id>",
  "position": 1
}
```

使用相同的 `Idempotency-Key: test-delivery-001` 与相同请求体再次发送时，Holon 会返回 `202 Accepted` 且 `"disposition": "duplicate"`，沿用同一个 `entry_id` 与 `position`（如果复用同一个去重 ID 却发送**不同**载荷，则会返回 `409 external_event_id_conflict`）。内置入口会自动依次取 `Idempotency-Key`、`Webhook-Id`、`X-GitHub-Delivery` 或 `X-Request-Id` 作为去重 ID。

把 `ENTRY_ID` 换成回执里的 `entry_id`。即使 Agent 已经确认过，也可以按 ID 查询测试条目：

```bash
ENTRY_ID='replace-with-entry-id'
holon inbox status --agent "$AGENT"
holon inbox read --agent "$AGENT" --binding "webhook:$AGENT:github-ci" --limit 10
holon inbox read "$ENTRY_ID" --agent "$AGENT"
```

检查载荷，再确认这条消息。不要用 `--through`，它也会确认该位置及之前其他绑定的消息。

```bash
holon inbox ack --agent "$AGENT" --id "$ENTRY_ID"
```

测试消息不能证明 CI 已结束。接通真实发送方后，确认 Agent 核验了对应提交的状态，且只在条件满足时恢复工作。

---

### 5. 常见集成场景配置速查

| 外部系统 | 触发场景 | 推荐的收件箱 Webhook 配置 |
|---|---|---|
| **GitHub Actions** | CI 流水线跑完时通知 Agent 进行代码审查或合并 | 仓库 Webhook 勾选 `Workflow runs`。Holon 会自动读取 `X-GitHub-Delivery` 去重、以 `X-GitHub-Event` 作为事件名；建议设置较短的 `--quiet-window-ms` 合并多 Job 并发通知，Agent 唤醒后核验 Commit SHA 与 check-runs 状态。 |
| **GitLab CI/CD** | 管道（Pipeline）成功/失败时唤醒 Agent | 在项目 Webhooks 中勾选 `Pipeline events`，使用独立命名绑定（如 `--name gitlab-ci`）并可附带 `X-Holon-Event`；Agent 唤醒后主动查询 GitLab 状态再推进工作。 |
| **监控报警（Alertmanager / Sentry）** | 生产服务出现异常告警，唤醒诊断 Agent | 使用命名 Webhook（如 `--name alerts --policy coalesced --quiet-window-ms 5000 --max-hold-ms 30000`）吸收告警风暴；Agent 读取条目后用只读工具拉取集群指标与日志，并逐条 `ack` 已排查告警。 |
| **即时通讯（Slack / 飞书 / 钉钉机器人）** | 机器人出站 Webhook 通知 Agent 处理事件 | 为机器人事件配置独立命名绑定（如 `--name chat-events`）；若需要双向结构化事件订阅与受控工具调用，而非原始 Webhook，请参阅[接入 MCP 事件源与工具](connect-mcp-event-sources.md)。 |

---

## 生产安全与凭据生命周期

### 1. 凭据轮换（Rotation）

如果 URL 泄露，立即轮换，并将发送方保存的地址换成新地址：

```bash
set +x
WEBHOOK_URL=$(holon inbox webhook --agent "$AGENT" rotate --name github-ci --json | jq -er '.webhook_url')
```

轮换会递增绑定的 `generation`，立刻使旧能力 token 失效，并返回新的 `webhook_url`（`Cache-Control: no-store`）。发往旧地址的请求会立即返回 `403 Forbidden`。

如需停用某个 Webhook 绑定且不签发替代地址，可执行吊销：

```bash
holon inbox webhook --agent "$AGENT" revoke --name github-ci
unset WEBHOOK_URL
```

对已吊销的名称再次执行 `url` 会生成新 token 并重新启用绑定。

<a id="2-停止-agent-自动安全清理"></a>

### 2. 停止和删除 Agent 的区别

停止 Agent **不会**吊销内置 Webhook。已停止的 Agent 会忽略唤醒。要停止接收消息，请显式吊销 Webhook。删除 Agent 则会清理收件箱条目、绑定和 token。

### 3. 从已废弃的 `holon agent trigger` 与旧版 wake 路由迁移

`holon agent trigger`、`holon agent reset-callback` 和 `/api/callbacks/wake/:callback_token` 已弃用。创建有名称的收件箱 Webhook，更新发送方地址，核对回执和条目。确认新路径可用后，用 `holon agent trigger revoke --agent "$AGENT" --id <trigger_id>` 吊销旧触发器。省略 `--id` 会吊销默认触发器。

完整的兼容路由对照表见[已废弃的回调兼容路由](../reference/events-and-timers.md#已废弃的回调兼容路由)。

---

## 常见问题与排障

### 外部发送了 Webhook，但 Agent 没有任何反应？

- **检查网络可达性与 `callback_base_url`**：执行 `holon inbox webhook --agent <agent_id> list` 检查 `callback_base_url_is_loopback`。如果 Holon 仅监听 `127.0.0.1`，公网服务无法直接访问，需要配置反向代理或公网隧道。
- **核对 HTTP 响应状态码**：
  - `403 Forbidden`：检查地址是否有误、已轮换或已吊销。不要用 `url` 查询状态。
  - `409 external_event_id_conflict`：发送方复用了同一个去重请求头（`Idempotency-Key`、`Webhook-Id`、`X-GitHub-Delivery` 或 `X-Request-Id`）却发送了不同的载荷。
  - `413 payload_too_large`：请求体超过收件箱载荷上限（默认 256 KB）。
  - `429 inbox_backpressure`：该 Agent 的未读收件箱达到配额上限（10,000 条或 64 MiB）；请使用 `holon inbox read` 与 `holon inbox ack` 清理积压。
- 收到 `202` 时先查 `disposition`。`filtered` 表示没有保存条目。如果条目已保存但未唤醒，请检查 `--policy quiet`、`--wake-filter`、`X-Holon-Wake-Class: record_only` 以及 Agent 是否正在运行。

### Webhook 唤醒后，为什么 Agent 没有盲目执行操作？

- 这是 Holon 刻意设计的安全边界。由于任何获得 URL 的调用方都可能伪造或篡改请求体，Webhook 载荷只作为非受信任的外部证据存入收件箱。Holon 将入站 Webhook 视为唤醒与证据信号，Agent 必须通过受信任的只读工具核查权威外部状态后再采取行动，从而防止 Prompt 注入与越权执行。

---

## 另见

- [连接器与访问控制](../concepts/connectors-and-access.md) — 了解 Webhook、MCP 事件源、HTTP 连接器与访问控制边界的分工
- [事件、等待与唤醒](../concepts/events-and-waits.md) — 深入了解 Holon 事件驱动内核与显式 `WaitFor` 语义
- [事件与定时器参考](../reference/events-and-timers.md#收件箱-webhook-与消费契约) — 完整的 HTTP 路由、请求头、限额与 CLI 契约
- [接入 MCP 事件源与工具](connect-mcp-event-sources.md) — 通过受控凭据将外部结构化事件以流式或轮询方式接入内置 Inbox
- [将 HTTP API 接入为 Agent 工具](connect-http-connectors.md) — 绑定 OpenAPI、GraphQL 或 JSON-RPC 接口，让被唤醒的 Agent 安全核验外部状态
- [调度 Agent 执行定时任务](schedule-agent-work.md) — 单次、周期与日历定时器调度
- [用自托管 changedetection.io 唤醒 Agent](changedetection-webhook-setup.md) — 网页变更监听与 Webhook 端到端实操
- [信任边界与权限治理](../concepts/trust-boundaries.md) — 了解外部不可信数据源与防注入安全设计
