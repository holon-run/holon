---
title: 架构对比
summary: 对比 Holon 常驻 Agent 运行时与单会话编码 CLI、桌面多会话编码面板（T3 Code / Orca / Cindy）及封闭云端 Bot 平台。
order: 160
---

# 架构对比：常驻 Agent 运行时 vs. 编码 CLI 与桌面多开面板

如果你正在评估**自托管常驻 Agent 工作台**，或者纠结该如何搭配 **Claude Code / Codex**、**桌面多 Agent 控制面板（如 T3 Code、Orca、Cindy）** 与 **Holon**，可以把这些工具放进四个不同的架构层级来看。仅比较界面特征往往会掩盖核心问题：**长周期目标状态、外部事件唤醒、多角色分工以及多人多端接入究竟由谁掌控？**

## 四个工具与架构层级

| 类别 | 代表项目 | 主循环与状态归属 | 核心优势 | 边界与取舍 |
|---|---|---|---|---|
| **自托管常驻 Agent 运行时** | **Holon**（Rust 守护进程） | Holon 运行时（同时支持 Native 多模型与 **ACP 驱动外部 Harness**） | 持久化 `WorkItem`、内置 **Event Inbox** 与 **40+ 连接器**（MCP / OpenAPI）、`git worktree` 隔离、个人多端与小团队服务器共享 | 采用灵活的宿主本地执行（`host_local`），未内置重型单动作级 VM 沙箱、实时语音或捆绑浏览器内核 |
| **单会话编码 CLI / Harness** | `Claude Code`、`Codex`、`Antigravity CLI (agy)` | 终端会话内的编码 Harness | 单次编程任务内循环极强，具备成熟的代码读写、上下文压缩与厂商订阅配额 | 会话即生命周期：关窗口即停，缺少跨天角色职责、内置外部事件降噪收口与非研发角色协同（**兼容 ACP 的 Harness 可直接被 Holon 作为子 Agent 调度**） |
| **桌面多会话编码面板 / ADE** | `T3 Code`、`Orca`、`Cindy`、OpenMausBot | 被包装的本地编码 CLI + 桌面进程 | 在单台电脑上并排管理多个编码 CLI 线程、查看 Git Worktree 代码 Diff，直接复用本地订阅 | 本质仍是“人在桌面触发的会话多开器”：缺少独立无头服务器的事件降噪 Inbox 闭环与多人类成员 + 多常驻 Agent 的团队共事模型 |
| **封闭云端托管 Bot 平台** | 各类云端 SaaS Agent / 托管 Bot | 厂商云端宿主 | 零本地部署门槛，开箱提供托管环境或 IM 入口 | 单一厂商与计费锁定，代码库与凭据需交由第三方云端托管，难以直连私有本地开发工具链 |

*注：文中列举的第三方工具名称仅用于说明不同架构层级的典型产品形态，各自侧重的使用场景不同。*

## Holon 在运行时层面的核心差异

在自己的电脑或服务器上支撑持续几天甚至长期值守的工作流时，真正的分水岭发生在后台运行时：

1. **客户端断开与进程重启后工作依然存活。** Web 工作台、终端 TUI、macOS 菜单栏应用以及 iOS / Android 客户端共同连接同一个后台 `holon` 守护进程。任务句柄（`TaskHandle`）与长期工作项（`WorkItem`）持久化在运行时存储中，不绑定在某个浏览器标签页或终端窗口里。
2. **双向外部连接：40+ 连接器与内置 Event Inbox。** 运行时内嵌 `UXC` 多协议调用引擎（统一支持本地/远程 MCP、OpenAPI 3、GraphQL 与 JSON-RPC，连接器凭据由宿主机凭据库代管），同时内置持久化 **Event Inbox**（支持 MCP Events `SEP-3415` 与收件箱 Webhook），对高频并发通知先做落盘、去重、`follow-pr` 范围聚合与静默窗口合并，再按需唤醒处于零 Token 休眠中的 Agent。
3. **双模执行：自有模型路由 + ACP 驱动外部编码 Harness。** Holon 并非要替代你顺手的编码 Harness：日常值守、事件分拣、调研、文档与跨角色协调可直接运行在原生模型路由（Anthropic、OpenAI、Gemini、DeepSeek 或本地 Ollama / `llama.cpp`）上；重度编码子任务则可通过标准 **Agent Client Protocol（ACP）** 拉起外部专业编码 Harness（内置 Antigravity `agy acp` Profile，支持自定义 ACP Profile）作为受监督子 Agent 执行并复用会话。
4. **工作区、Git Worktree 与角色级技能隔离。** 每个常驻角色将独立的 `agent_home`（身份、记忆、笔记、专属 `skills/`）与挂载的项目工作区分离，避免把几十个技能塞进同一个上下文；针对同一代码库的并行修改在受控的关联 `git worktree` 中隔离推进。
5. **灵活的宿主执行与清晰的来源分级。** 为保持真实工程与运维效率，Holon 采用灵活的宿主本地执行模型（`host_local`），不引入繁重的单命令虚拟化枷锁；同时在运行时层面严格区分操作者输入与外部不可信 `wake_hint` 事件来源，配合角色契约（`AGENTS.md`）在合并、发版、对外发布等关键节点停下来交由人类拍板。

## 当前已交付能力与明确边界

| 维度 | Holon 当前实现（仓库实证） | 评估说明 |
|---|---|---|
| **运行时与部署** | Rust 二进制（`holon`）、后台守护进程、Docker Compose | 支持个人电脑常驻或 Linux 服务器自托管；Linux amd64、macOS arm64/amd64 |
| **客户端与团队协同** | Web GUI、TUI、CLI、macOS 菜单栏应用、iOS 与 Android 原生客户端 | 支持单人跨端配对，也支持共享服务器部署 + OIDC 单点登录与小团队人机共事 |
| **角色模板与多 Agent** | 35+ 检入仓库的 `agent_templates`、`InvokeAgent` 受监督子 Agent、对等 `SendAgentMessage` | 覆盖研发、审阅、测试、文档、调研、增长、邮件、运维等全栈分工 |
| **连接器与事件收件箱** | 内置 `Event Inbox` + 官方目录 40+ 连接器包（MCP `stdio` / `streamable_http` + OAuth、OpenAPI 3、GraphQL、JSON-RPC） | 连接器凭据保存在宿主机 `credentials.json`，事件经过聚合降噪后按需唤醒 |
| **执行驱动（Native + ACP）** | `NativeTurnDriver`（云端与本地模型直连）+ `AcpTurnDriver`（标准 ACP `stdio` 外部 Harness 驱动） | 内置 `antigravity`（`agy acp`）Profile，支持配置自定义 ACP Harness Profile |
| **宿主机执行边界** | 工作区作用域内的 Shell 命令、补丁、Git Worktree 与后台 `command_task` | 灵活的 `host_local` 本地工具链执行；不包含桌面鼠标 GUI 自动化或强沙箱隔离 VM |
| **实时语音与捆绑浏览器** | 运行时不捆绑 TTS/STT 或内置浏览器引擎 | 网页自动化通过官方 `playwright-mcp` / `chrome-devtools-mcp` 连接器包按需接入 |

## 如何选择适合你的方案

- **选择单次编码 CLI**（如 `Claude Code`、`Codex`）：如果你当前只需要坐在终端前完成一次明确的代码修改或交互式调试。
- **选择桌面多会话编码面板**（如 `T3 Code`、`Orca`、`Cindy`）：如果你的核心诉求是在一台本地电脑的桌面界面里并排切换几个编码 CLI 会话、直观对比多分支代码 Diff。
- **选择 Holon**（或用 Holon 统筹你的模型与 ACP 编码 Harness）：如果你需要一套**合上电脑依然在线的常驻 AI 团队**——能够通过连接器与内置 Inbox 自动跟进 GitHub、飞书、Telegram 和邮件事件，把研发、调研、文档和运营交给固定角色长期负责，支持你在手机上远程拍板，也能让小团队成员与常驻 Agent 在同一个工作现场协同推进。

## 如何在本地自行验证这些能力

按照常规指南即可在本地核验 Holon 的核心运行时行为：

1. **进程重启存活与零 Token 挂起等待：** 按[运行长生命周期任务](../guides/run-long-lived-task.md)操作。在任务处于等待态时重启守护进程：
   ```bash
   holon work-item list --agent main
   holon timer list --agent main
   holon daemon stop && holon daemon start
   holon daemon status
   ```
   重启前后同一个 `WorkItem` 与定时器完整保留，等待期间不产生空转轮询。
2. **MCP 连接器与内置 Inbox 事件唤醒：** 按[接入 MCP 事件源与工具](../guides/connect-mcp-event-sources.md)从官方目录安装并绑定连接器，体验凭据宿主代管与收件箱合并唤醒。
3. **物理 Git Worktree 分支隔离：** 按[在项目工作区与 Git Worktree 中工作](../guides/work-with-workspaces.md)操作并运行 `git worktree list`，验证并行任务改动与主工作区互不干扰。

## 延伸阅读

- [运行时模型](./runtime-model.md) —— 守护进程、客户端、Agent、工作项与工作区如何协同运作
- [工作项与任务](./work-items-and-tasks.md) —— 持久化目标与受监督执行句柄
- [事件、等待与唤醒](./events-and-waits.md) —— Agent 如何在定时器、任务与外部事件之间暂停并恢复工作
- [接入 MCP 事件源与工具](../guides/connect-mcp-event-sources.md) 与 [将 HTTP API 接入为 Agent 工具](../guides/connect-http-connectors.md) —— 官方连接器与内置收件箱实操指南
- [开始使用](../getting-started/) —— 安装 Holon 并跑通第一个常驻角色
