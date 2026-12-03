---
title: "为 Agent 配置外部事件 Webhook：从 GitHub 到即时通讯通知响应"
summary: 在自然语言对话中让 Agent 配置外部 Webhook 回调，利用事件驱动与唤醒机制实现零 Token 挂起等待，并在收到外部通知后安全核验与闭环执行。
order: 100
---

# 为 Agent 配置外部事件 Webhook：从 GitHub 到即时通讯通知响应

在持续集成（CI）、代码审查、系统报警与团队协作等长周期任务中，让 Agent 持续运行循环轮询外部状态不仅耗尽模型 Token，还会白白占用进程与系统资源。

在 Holon 中，你可以为 Agent 接入外部事件 Webhook，让它在等待长周期任务时进入**零 Token 消耗的挂起状态**。当 GitHub Actions 构建完成、GitLab 合并请求更新、或即时通讯工具（Slack / 飞书 / 企业微信 / 钉钉 / Alertmanager）发送通知时，Webhook 会唤醒 Agent；Agent 随后主动核验外部真实状态再继续推进。

## 前置条件

- 正在运行的 Holon 运行时与 [Web GUI](./use-web-gui.md)（默认地址 `http://localhost:8080`）或 CLI 环境。
- 一个处于活跃状态的长生命周期 Agent（例如负责审查或发布的 `builder` 或 `main`）。
- 外部发送方（如 GitHub 仓库设置、监控报警系统或自建服务）能够通过网络访问该回调 URL（本机调试可使用内网或端口映射工具如 Cloudflare Tunnel / tailscale）。
- 无需手写底层 JSON：通过 `holon agent trigger url`（或让具备 `ExternalTrigger` 能力的 Agent）获取回调 URL，再在对话中交待等待与核验规则。

> **需要持久化缓冲 Webhook 载荷、去重或静默窗口合并唤醒？** 请改用 `holon inbox webhook url` 与 `holon inbox read` / `ack`；详情见[事件与定时器参考](/zh-CN/reference/events-and-timers.md#收件箱-webhook-与消费契约)和[用 Agent Inbox 统一收口外部通知](connect-event-inbox.md)。

---

## 操作步骤

### 1. 理解事件唤醒机制（Wake-Hint）与信任边界

Holon 采用**事件驱动内核**，外部事件接入遵循两项核心架构原则：

1. **唤醒提示（Wake-Hint）模式**：外部 Webhook POST 请求到达时，它只是作为**唤醒信号**，通知调度器唤醒挂起的 Agent。在等待期间，Agent 进程彻底挂起，不调用大模型，不消耗任何推理 Token。
2. **严格的信任边界（Trust Boundary）**：外部 Webhook 属于**非受信任数据源（Untrusted Input）**。恶意第三方可能会伪造 Webhook 请求。因此，Holon 设计规定：**Webhook 唤醒绝不等于授权通过，更不能直接作为提权指令执行**。Agent 醒来后，必须使用受控工具（例如通过 GitHub API 查验对应 Commit SHA 或 CI 执行结果）回查真实环境，确认无误后方可推进业务。

---

### 2. 获取 Webhook 回调地址

Holon 按需创建每个 Agent 的默认 `wake_hint` 回调 URL，不会将其直接注入模型上下文。在有权限的终端执行 `holon agent trigger url --agent <agent_id>`（或让具备 `ExternalTrigger` 能力的 Agent 代为获取），查看返回的 `trigger_url`：

```bash
holon agent trigger url --agent <agent_id>
```

如果只想检查触发器是否已激活、或确认 `callback_base_url` 是否仅监听本机回环而不想打印密钥，可执行：

```bash
holon agent trigger status --agent <agent_id>
```

拿到 `trigger_url` 后，按以下步骤配置 GitHub 仓库 Webhook：

- **Webhook URL**：`https://your-holon-host.example.com/api/callbacks/wake/cb_xxxxxx...`
- **HTTP 方法**：`POST`
- **内容类型**：`application/json` 或空请求体
- **GitHub 仓库配置指引**：
  1. 打开你的 GitHub 仓库 -> **Settings** -> **Webhooks** -> **Add webhook**。
  2. 将 `trigger_url` 粘贴到 **Payload URL**。
  3. Content type 选择 `application/json`。
  4. 在事件选择中勾选 **Workflow runs**（工作流运行）。

> **安全提醒**：该 URL 内嵌了专属的 Capability Secret，拥有该 URL 即可向该 Agent 发送唤醒信号。切勿将该 URL 提交到公开 Git 仓库或公开聊天频道。

---

### 3. 指示 Agent 启动任务并进入挂起等待

当外部集成配置妥当后，在对话中交待具体任务。Agent 会自动将目标记录进工作项（WorkItem），并调用运行时等待原语挂起自己：

**操作者对话示范**：
> “我们在 PR #42 上推送了关键重构。请发起 CI 检查并挂起等待结果；当 CI 结束时唤醒你，核验测试是否全绿，如果失败帮我提取失败日志，全部通过则向我汇报。”

**Agent 的执行流程**：
1. Agent 创建一个跟踪该任务的工作项；
2. 登记外部等待条件（如等待外部资源 `github:owner/repo#run/42`，并设置 30 分钟的超时自动复查保底）；
3. Agent 给出简短报告后**挂起**，当前会话让出执行权，等待 Webhook 到达。

---

### 4. 测试唤醒与端到端闭环验证

在外部真实事件触发前，你可以发送一条测试请求验证链路连通性：

**手动模拟测试唤醒**：
在外部机器或本地终端，对该回调 URL 发起一次 POST 请求：

```bash
curl -X POST "https://your-holon-host.example.com/api/callbacks/wake/cb_xxxxxx..."
```

**观察 Agent 行为**：
1. Webhook 服务端立即返回 `200 OK`；
2. Holon 内核调度器捕捉到该唤醒信号，将挂起的工作项唤醒；
3. Agent 恢复执行，首先通过 GitHub 工具检查真实的 PR #42 CI 状态；
4. 若 CI 尚未结束（例如误触发或外部测试仍在进行中），Agent 会识别到并自动重新挂起等待；
5. 若 CI 已经结束，Agent 读取测试日志，在 Web GUI 中向你交付完整的验收简报。

---

### 5. 常见集成场景配置速查

| 外部系统 | 触发场景 | Webhook 配置建议 |
|---|---|---|
| **GitHub Actions** | CI 流水线跑完时通知 Agent 进行代码审查或合并 | 仓库 Webhook 勾选 `Workflow runs`，Agent 收到后核验 Commit SHA 与 check-runs 状态。 |
| **GitLab CI/CD** | 管道（Pipeline）成功/失败时唤醒 Agent | 在项目 Webhooks 中勾选 `Pipeline events`。 |
| **监控报警（Alertmanager / Sentry）** | 生产服务出现异常告警，唤醒诊断 Agent | 配置 Webhook 接收器，Agent 唤醒后利用只读诊断工具拉取集群日志与指标定位故障。 |
| **即时通讯（Slack / 飞书 / 钉钉机器人）** | 团队成员在群里 @机器人 触发特定排障指令 | 配置即时通讯机器人的事件回调，Agent 收到后创建独立工作项并在群内回传进展。 |

---

## 生产安全与凭据生命周期

### 1. 凭据轮换（Rotation）
如果回调 URL 意外泄漏到公开日志中，或者团队成员发生变更，请立即通过 CLI 轮换凭据（也可委托具备 `ExternalTrigger` 能力的 Agent 执行）：

```bash
holon agent trigger rotate --agent <agent_id>
```

轮换会吊销旧 URL 并生成新地址，旧地址的请求会立刻返回 `404`/`401`。如需停用外部回调而不生成新 URL，可执行：

```bash
holon agent trigger revoke --agent <agent_id>
```

不要把返回的 URL 留存在共享聊天记录、Issue 评论或版本控制中。

### 2. 停止 Agent 自动安全清理
当一个临时 Agent 完成其历史使命并被安全删除时，Holon 运行时会自动注销并吊销该 Agent 绑定的所有外部 Webhook 触发器，防止出现孤儿端点或悬挂调用。

---

## 常见问题与排障

### 外部发送了 Webhook，但 Agent 没有任何反应？
- **检查网络可达性**：如果 Holon 部署在本地笔记本（`127.0.0.1`），外部公网的 GitHub 无法直接访问该地址。需配置反向代理或公网隧道（如 Cloudflare Tunnel）。
- **检查 Agent 是否处于挂起状态**：如果 Agent 正在执行其他高优先级任务，唤醒事件会进入队列排队，待当前轮次结束后自动激活。
- **检查凭据是否已被重置**：如果之前执行过凭据轮换，请确认外部系统中填写的 Payload URL 是否已同步更新为最新地址。

### Webhook 唤醒后，为什么 Agent 没有盲目执行操作？
- 这是 Holon 的**预期安全行为**。Webhook 请求体可能伪造，Agent 被唤醒后必须亲自调用受信任的只读工具去目标系统查询最新状态。这正是防止外部 Prompt 注入和非授权执行的核心防线。

---

## 另见

- [事件、等待与唤醒核心概念](/zh-CN/concepts/events-and-waits.md) — 深入了解 Holon 异步事件驱动内核
- [用 Agent Inbox 统一收口外部通知与异步事件](connect-event-inbox.md) — 多源通知统一订阅、过滤与分批收口
- [调度 Agent 执行定时任务](schedule-agent-work.md) — 了解基于时间 Cron/Timer 的定时调度机制
- [用自托管 changedetection.io 唤醒 Agent](changedetection-webhook-setup.md) — 网页变更监听与 Webhook 端到端实操
- [信任边界与权限治理](/zh-CN/concepts/trust-boundaries.md) — 了解外部不可信数据源与防注入安全设计
