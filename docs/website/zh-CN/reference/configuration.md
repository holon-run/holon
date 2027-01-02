---
title: 配置
summary: Holon 的配置文件、配置键、凭据、环境变量与诊断。
order: 15
---
<!-- maintenance: hand-written; verify against `holon config schema` and `holon config list` when config keys change. Last verified against v0.61.0. -->

# 配置参考

| 任务 | 参考页面 |
|------|----------|
| 设置默认与回退模型、配置提供商及 OAuth、查看模型列表或应用覆盖 | [模型与提供商](./configuration-models.md) |
| 保存或导入凭据、管理 OAuth profile，或查看提供商环境变量 | [凭据](./configuration-credentials.md) |
| 配置身份认证、会话超时、CORS、API 安全与 HTTP 寻址 | [安全与 HTTP](./configuration-security.md) |
| 注册连接器实例、管理访问授权或迁移旧版绑定配置 | [连接器](./configuration-connectors.md) |
| 调整数据库、保留策略、输出、磁盘与 Inbox 限制，以及 TUI、可观测性与 Web 工具 | [运行时](./configuration-runtime.md) |
| 配置附件、Projection Gate、调度、Decision、模板源、子 Agent 维护与 ACP | [Agent](./configuration-agents.md) |

关于配置与验证步骤，请参阅[配置模型、凭据与回退](/zh-CN/guides/configure-models.md)与[配置咨询决策](/zh-CN/guides/configure-decision-subsystem.md)。关于路由心智模型，请参阅[模型、提供商与路由](/zh-CN/concepts/models-and-providers.md)。

Holon 把运行时配置保存在 `~/.holon/` 下的 JSON 文件中：

| 文件 | 用途 |
|------|------|
| `~/.holon/config.json` | 提供商、默认模型、TUI、Web 与运行时设置 |
| `~/.holon/credentials.json` | 受权限保护的凭据存储（通过 `config credentials` 管理） |

## 配置键

用 `holon config get/set/unset/list` 读写配置键。这些命令优先走本地 daemon 的运行时配置
API，仅在 daemon 缺席时回退到离线配置存储。鉴权失败或超时不会触发离线写入。`set` 和 `unset` 会在
stderr 打印 `applied_via=daemon_api` 或 `applied_via=offline_store`，stdout 仍是脚本
使用的 JSON 值或状态。不被支持的 daemon 更新会失败，并给出 daemon 返回的拒绝原因。被
接受的 daemon 更新会持久化到 `config.json`；在支持重启或重载之前，运行中的 daemon 可能
继续使用当前生效的配置，CLI 会在 stderr 上提示这一点。

显式设置 `HOLON_HOME` 后，配置命令优先使用该 home 的 Unix socket（默认为
`$HOLON_HOME/run/holon.sock`，可用 `HOLON_SOCKET_PATH` 覆盖）。socket 不存在或平台不支持
Unix socket 时，只有显式设置了 `HOLON_HTTP_ADDR` 才会尝试 TCP。如果 daemon 仅监听 TCP，
请显式设置该变量；否则命令将使用所选 home 的离线存储，不会探测默认的 `127.0.0.1:7878`。
这些设置只用于选择端点，不验证 daemon 使用的是哪个 home。

用 `holon config schema` 查看所有可用的键及其类型、默认值和说明。

## 诊断

```bash
# 完整系统健康检查，包括模型可用性
holon config doctor

# 列出所有配置键及其类型和默认值
holon config schema
```

`config doctor` 报告：默认模型、回退模型、逐模型可用性、提供商设置和重试策略。

## 配置文件位置

Holon 按以下顺序解析配置目录：

1. `$HOLON_HOME/config.json`（设置了 `HOLON_HOME` 时）
2. `~/.holon/config.json`（回退）

凭据遵循同样的规则，使用 `credentials.json`。

## 按主题查找配置项

### 模型与提供商

- <a id="模型与提供商设置"></a>[模型与提供商设置](./configuration-models.md#模型与提供商设置)
- <a id="按模型策略"></a>[按模型策略](./configuration-models.md#按模型策略)
  - <a id="模型编目覆盖modelscatalog"></a>[模型编目覆盖（`models.catalog`）](./configuration-models.md#模型编目覆盖modelscatalog)
  - <a id="精确路由缓存覆盖modelsroutes"></a>[精确路由缓存覆盖（`models.routes`）](./configuration-models.md#精确路由缓存覆盖modelsroutes)
- <a id="提供商配置"></a>[提供商配置](./configuration-models.md#提供商配置)
  - <a id="列出已注册提供商"></a>[列出已注册提供商](./configuration-models.md#列出已注册提供商)
  - <a id="ollama本地"></a>[Ollama（本地）](./configuration-models.md#ollama本地)
  - <a id="添加自定义提供商"></a>[添加自定义提供商](./configuration-models.md#添加自定义提供商)
  - <a id="提供商-http-超时"></a>[提供商 HTTP 超时](./configuration-models.md#提供商-http-超时)
  - <a id="提供商端点与-plan"></a>[提供商端点与 Plan](./configuration-models.md#提供商端点与-plan)
  - <a id="提供商模型发现provider-discovery"></a>[提供商模型发现（Provider Discovery）](./configuration-models.md#提供商模型发现provider-discovery)
  - <a id="删除提供商"></a>[删除提供商](./configuration-models.md#删除提供商)
- <a id="提供商-oauth-与登录流程"></a>[提供商 OAuth 与登录流程](./configuration-models.md#提供商-oauth-与登录流程)
  - <a id="openai-codex-oauth"></a>[OpenAI Codex OAuth](./configuration-models.md#openai-codex-oauth)
  - <a id="vercel-ai-gateway-oidc"></a>[Vercel AI Gateway OIDC](./configuration-models.md#vercel-ai-gateway-oidc)
- <a id="列出可用模型"></a>[列出可用模型](./configuration-models.md#列出可用模型)
- <a id="agent-级模型覆盖"></a>[Agent 级模型覆盖](./configuration-models.md#agent-级模型覆盖)

### 凭据

- <a id="凭据管理"></a>[凭据管理](./configuration-credentials.md#凭据管理)
  - <a id="设置凭据"></a>[设置凭据](./configuration-credentials.md#设置凭据)
  - <a id="导入凭据"></a>[导入凭据](./configuration-credentials.md#导入凭据)
  - <a id="oauth-凭据"></a>[OAuth 凭据](./configuration-credentials.md#oauth-凭据)
  - <a id="列出与删除"></a>[列出与删除](./configuration-credentials.md#列出与删除)
  - <a id="环境变量"></a>[环境变量](./configuration-credentials.md#环境变量)
  - <a id="凭据来源"></a>[凭据来源](./configuration-credentials.md#凭据来源)

### 安全与 HTTP

- <a id="认证与-session-设置"></a>[认证与 Session 设置](./configuration-security.md#认证与-session-设置)
- <a id="http-api-cors"></a>[HTTP API CORS](./configuration-security.md#http-api-cors)
- <a id="http-寻址"></a>[HTTP 寻址](./configuration-security.md#http-寻址)
- <a id="身份认证与-api-安全"></a>[身份认证与 API 安全](./configuration-security.md#身份认证与-api-安全)
  - <a id="会话空闲策略"></a>[会话空闲策略](./configuration-security.md#会话空闲策略)
  - <a id="cookie-origin-守卫"></a>[Cookie Origin 守卫](./configuration-security.md#cookie-origin-守卫)

### 连接器设置

- <a id="mcp-plugin-host"></a><a id="connectors"></a><a id="连接器"></a>[连接器](./configuration-connectors.md#连接器)
  - <a id="connectorsinstancesid"></a>[`connectors.instances.<id>`](./configuration-connectors.md#connectorsinstances)
  - <a id="connectorsaccess规范与旧版-connectorsbindings"></a>[`connectors.access`（规范）与旧版 `connectors.bindings`](./configuration-connectors.md#connectorsaccess规范与旧版-connectorsbindings)
  - <a id="示例"></a>[示例](./configuration-connectors.md#示例)

### 运行时

- <a id="运行时数据库读池"></a>[运行时数据库读池](./configuration-runtime.md#运行时数据库读池)
- <a id="tui-设置"></a>[TUI 设置](./configuration-runtime.md#tui-设置)
- <a id="运行时可观测性"></a>[运行时可观测性](./configuration-runtime.md#运行时可观测性)
- <a id="web-抓取搜索设置"></a>[Web 抓取/搜索设置](./configuration-runtime.md#web-抓取搜索设置)
- <a id="运行时数据库保留策略retention"></a>[运行时数据库保留策略（Retention）](./configuration-runtime.md#运行时数据库保留策略retention)
- <a id="命令任务输出安全"></a>[命令任务输出安全](./configuration-runtime.md#命令任务输出安全)
  - <a id="环境变量-1"></a>[命令任务输出：环境变量](./configuration-runtime.md#环境变量)
- <a id="daemon-磁盘监控"></a>[Daemon 磁盘监控](./configuration-runtime.md#daemon-磁盘监控)
- <a id="inbox-保留与清理"></a>[Inbox 保留与清理](./configuration-runtime.md#inbox-保留与清理)
- <a id="inbox-载荷上限"></a>[Inbox 载荷上限](./configuration-runtime.md#inbox-载荷上限)

### Agent

- <a id="prompt-附件"></a>[Prompt 附件](./configuration-agents.md#prompt-附件)
- <a id="projection-gate"></a>[Projection Gate](./configuration-agents.md#projection-gate)
- <a id="调度器"></a>[调度器](./configuration-agents.md#调度器)
- <a id="decision-子系统配置"></a>[Decision 子系统配置](./configuration-agents.md#decision-子系统配置)
- <a id="agent-模板远程源"></a>[Agent 模板远程源](./configuration-agents.md#agent-模板远程源)
- <a id="decision-子系统"></a>[Decision 子系统](./configuration-agents.md#decision-子系统)
- <a id="受监督子-agent-维护"></a>[受监督子 Agent 维护](./configuration-agents.md#受监督子-agent-维护)
- <a id="acp-托管代理设置"></a>[ACP 托管代理设置](./configuration-agents.md#acp-托管代理设置)

## 另请参阅

- [CLI 参考](/zh-CN/reference/cli.md)：完整的 CLI 命令参考
- [入门指南](/zh-CN/getting-started/first-agent.md)：分步设置教程
- [Agent 模板](/zh-CN/reference/agent-templates.md)：内置 Agent 角色目录
