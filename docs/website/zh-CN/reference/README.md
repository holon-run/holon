---
title: 参考
summary: Holon CLI、配置和控制平面的当前契约快照。
order: 40
---

# 参考

参考页面描述 Holon 当前公开接口的实际行为——而不是计划或承诺中的行为。
适用时基于编译产物（`holon --help`、`holon config schema`、路由清单）核对；
描述某个工具或功能接口的页面会标出来源。它们是语法、参数与接口的权威事实来源。

## 涵盖内容

- **命令行接口 (CLI)：** 完整命令树、选项参数与状态退出码。
- **配置项规范：** 配置文件格式、配置键校验与环境变量映射。
- **HTTP 控制面：** RESTful API 端点、认证令牌机制与请求响应 Schema。
- **模型编目与内置工具：** Provider 模型支持列表与内置工具契约。

分步任务操作教程请查阅 [指南](/zh-CN/guides/)；内部调度器与状态机契约请查阅 [运行时规格](/zh-CN/spec/)。

> **稳定性说明：** 运行时处于 1.0 之前。CLI 形态、配置键和 HTTP 端点可能不经通知即变更。
> 各参考页面在适用处记录了最后一次重新生成时对应的版本。设计方向和稳定性状态见仓库
> [RFC 索引](https://github.com/holon-run/holon/tree/main/docs/rfcs)（英文）。

> 本节页面均已译为中文。数据快照（`openapi.json`、`*-inventory.json`）和由源码生成的
> `models.md` 正文保持英文，随英文版同步。

## 手写页面与生成基线

手写页面基于某个运行时产物核对，并记录最后一次核对的版本。生成页面和机器可读基线
由源码刷新，不在此手工编辑。

| 页面 | 事实来源 | 刷新方式 |
|---|---|---|
| `cli.md` | `holon --help` | 命令树变化时重新生成 |
| `configuration.md` | `holon config schema`、`holon config list` | 配置键变化时重新核对 |
| `http-control-plane.md`, `http-control-plane-*.md` | Axum 路由树、OpenAPI 3.1 schema（`openapi.json`） | 路由或载荷变化时重新核对 |
| `models.md` | 由 `crates/holon-model-catalog/src/lib.rs` 生成 | `cargo run --bin holon-docgen -- models > docs/website/reference/models.md`，再执行 `python3 docs/website/.tools/sync-generated-pages.py` |
| `*-inventory.md`、`*-inventory.json` | 生成的 JSON 基线 | `make snapshots-refresh`，然后审查差异 |

<!-- INDEX:START -->

- [CLI 参考](./cli.md)
  按任务查找 CLI 命令、参数和示例。命令树基于 v0.61.0。
  <!-- mdorigin:index kind=article -->

- [CLI：Agent](./cli-agents.md)
  创建、发现、运行、观测、消息通信与管理 Holon Agent 的 CLI 命令和关键参数。
  <!-- mdorigin:index kind=article -->

- [CLI：任务、队列与定时器](./cli-tasks.md)
  管理 Agent 队列、后台任务、WorkItem、定时器与多轮运行的 CLI 命令。
  <!-- mdorigin:index kind=article -->

- [CLI：工作区与 Worktree](./cli-workspace.md)
  查看和切换 Agent 工作区以及管理受管 Worktree 的 CLI 命令。
  <!-- mdorigin:index kind=article -->

- [CLI：连接器、事件与收件箱](./cli-connectors.md)
  管理连接器配置与包、运行时事件、Agent 收件箱与连接器工具调用的 CLI 命令。
  <!-- mdorigin:index kind=article -->

- [CLI：运行时、Daemon 与配置文件](./cli-runtime.md)
  管理连接配置文件、远程 CLI、daemon、HTTP 服务、终端 UI 与调试工具的 CLI 命令和关键参数。
  <!-- mdorigin:index kind=article -->

- [CLI：模型、配置与记忆](./cli-models.md)
  管理模型选择、提供商、凭据、运行时配置、初始化、记忆检索与离线内置手册的 CLI 命令。
  <!-- mdorigin:index kind=article -->

- [CLI 契约清单](./cli-contract-inventory.md)
  Holon 命令行参数、输出和后续契约工作的第一版稳定性清单。
  <!-- mdorigin:index kind=article -->

- [CLI 稳定性策略](./cli-stability-policy.md)
  Holon 命令行接口与机器可读输出契约的支持策略。
  <!-- mdorigin:index kind=article -->

- [CLI 退出码](./cli-exit-codes.md)
  Holon 命令行界面的退出码与流路由契约。
  <!-- mdorigin:index kind=article -->

- [配置](./configuration.md)
  Holon 的配置文件、配置键、凭据、环境变量与诊断。
  <!-- mdorigin:index kind=article -->

- [配置：模型与提供商](./configuration-models.md)
  模型路由、提供商设置与 OAuth 登录、模型编目覆盖，以及 Agent 级模型选择。
  <!-- mdorigin:index kind=article -->

- [配置：凭据](./configuration-credentials.md)
  凭据 profile、CLI 导入、OAuth 登录凭据与提供商环境变量。
  <!-- mdorigin:index kind=article -->

- [配置：安全与 HTTP](./configuration-security.md)
  控制平面 API 的身份认证、会话生命周期、CORS 与来源保护，以及 HTTP 寻址。
  <!-- mdorigin:index kind=article -->

- [配置：连接器](./configuration-connectors.md)
  连接器实例、Agent 访问授权与旧版绑定配置迁移。
  <!-- mdorigin:index kind=article -->

- [配置：运行时](./configuration-runtime.md)
  Daemon 存储、保留策略、资源限制、可观测性、TUI 与 Web 工具设置。
  <!-- mdorigin:index kind=article -->

- [配置：Agent](./configuration-agents.md)
  Agent 执行控制、模板源、Decision 子系统、子 Agent 维护与 ACP 托管代理。
  <!-- mdorigin:index kind=article -->

- [HTTP 控制平面](./http-control-plane.md)
  按任务查找 HTTP 端点，核对认证要求与信任边界。
  <!-- mdorigin:index kind=article -->

- [HTTP：Agent](./http-control-plane-agents.md)
  查询 Agent 状态、简报与事件流，以及创建、修复与删除 Agent 的 HTTP 端点。
  <!-- mdorigin:index kind=article -->

- [HTTP：消息、队列与操作者绑定](./http-control-plane-messages.md)
  公共入队、prompt、send、invoke、跨节点投递、队列操作、消息结构与操作者传输绑定的 HTTP 端点。
  <!-- mdorigin:index kind=article -->

- [HTTP：任务、工作项与定时器](./http-control-plane-tasks.md)
  管理命令任务、持久工作项与 Agent 定时器的 HTTP 端点。
  <!-- mdorigin:index kind=article -->

- [HTTP：收件箱、Webhook 与回调](./http-control-plane-inbox.md)
  管理 Agent Event Inbox、收件箱 Webhook、MCP 订阅及 Webhook 或回调唤醒的 HTTP 端点。
  <!-- mdorigin:index kind=article -->

- [HTTP：连接器与授权](./http-control-plane-connectors.md)
  管理连接器包与实例、OAuth 授权流程、MCP 会话池以及 Agent 连接器绑定的 HTTP 端点。
  <!-- mdorigin:index kind=article -->

- [HTTP：工作区、工作树与桌面集成](./http-control-plane-workspace.md)
  管理 Agent 工作区、受管 Git 工作树、文件引用解析与桌面集成的 HTTP 端点。
  <!-- mdorigin:index kind=article -->

- [HTTP：运行时、模型、ACP 与 Local Apps](./http-control-plane-runtime.md)
  管理运行时健康检查、配置与诊断、模型目录与覆盖、ACP 控制以及 Local Apps 的 HTTP 端点。
  <!-- mdorigin:index kind=article -->

- [API 契约清单](./api-contract-inventory.md)
  Holon HTTP 控制平面 API 参数、响应和第二阶段契约工作的基线后稳定性清单。
  <!-- mdorigin:index kind=article -->

- [Full status 弃用](./full-status-deprecation.md)
  detail=full agent status 读取的弃用与迁移说明（#5336）。
  <!-- mdorigin:index kind=article -->

- [模型工具 schema 清单](./model-tool-schema-inventory.md)
  Holon 面向模型的内置工具 schema、结果信封和稳定性标签的版本化清单。
  <!-- mdorigin:index kind=article -->

- [运行时状态枚举清单](./runtime-status-enum-inventory.md)
  稳定序列化运行时生命周期和状态枚举的机器可读基线。
  <!-- mdorigin:index kind=article -->

- [Workspace 与执行环境](./workspaces.md)
  Workspace、执行根目录与 Worktree 的绑定、切换及隔离契约。
  <!-- mdorigin:index kind=article -->

- [Agent 模板](./agent-templates.md)
  模板目录、选择规则，以及初始化 Agent 所用的 AGENTS.md、template.toml 和 skills.toml schema。
  <!-- mdorigin:index kind=article -->

- [Skills](./skills.md)
  Skill 来源规范、管理命令以及用于安装、启用、更新和校验的 API 端点。
  <!-- mdorigin:index kind=article -->

- [TUI](./tui.md)
  终端 UI 参考：斜杠命令、快捷键、面板和连接控制。
  <!-- mdorigin:index kind=article -->

- [工作项](./work-items.md)
  工作项字段、状态、生命周期操作，以及操作它们的 CLI 和 HTTP 接口。
  <!-- mdorigin:index kind=article -->

- [事件与定时器](./events-and-timers.md)
  回调路由、交付模式、定时器字段与显式等待契约。
  <!-- mdorigin:index kind=article -->

- [可观测性](./observability.md)
  Trace 导出、受保护的指标端点、OTLP 字段定义以及运行时性能快照契约。
  <!-- mdorigin:index kind=article -->

- [Web 工具](./web-tools.md)
  WebFetch 和 WebSearch 的参数、提取模式、搜索提供商、截断和来源处理。
  <!-- mdorigin:index kind=article -->

- [图像观察](./view-image.md)
  图像观察工具的输入、视觉模型选择、响应元数据和兼容性限制。
  <!-- mdorigin:index kind=article -->

- [图像生成](./image-generation.md)
  图像生成工具的参数、支持的模型、输出尺寸和格式，以及错误行为。
  <!-- mdorigin:index kind=article -->

- [Local App 参考](./local-apps.md)
  由 Agent 托管的应用清单字段、浏览器 SDK 方法、事件作用域与托管限制。
  <!-- mdorigin:index kind=article -->

- [支持的模型](./models.md)
  Holon 内置支持的所有模型和提供商的完整参考。
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
