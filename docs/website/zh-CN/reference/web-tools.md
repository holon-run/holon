---
title: Web 工具
summary: WebFetch 和 WebSearch 的参数、提取模式、搜索提供商、截断和来源处理。
order: 42
---

# Web 工具

Holon Agent 内置两个网络工具，用于检索和搜索公开网络。它们属于 `Web` 能力族，默认对
每个 Agent 可用。

## WebFetch

`WebFetch` 抓取指定的 HTTP 或 HTTPS URL，提取可读文本，并返回结构化的来源信息。Agent
用它读取网页、文档或 API 响应。

### 参数

| 参数 | 必填 | 说明 |
|-----------|----------|-------------|
| `url` | 是 | 要抓取的 HTTP 或 HTTPS URL |
| `max_chars` | 否 | 返回的最大字符数（默认使用 `web.fetch.max_chars`，即 20000；更大的请求值会被封顶到该上限） |
| `extract_mode` | 否 | 如何从响应中提取内容 |
| `provider` | 否 | 已配置的远程抓取提供商 ID；省略则走本地 HTTP（无效覆盖会在错误 `details` 中返回 `available_providers`） |

### 提取模式

| 模式 | 行为 |
|------|----------|
| `auto`（默认） | 检测内容类型：把 HTML 转换为可读文本，同时跳过非内容元素（`script`、`style`、`noscript`、`template`、`svg`、`iframe`、`object`、`embed`、`canvas`），纯文本则原样传递 |
| `text` | 剥离 HTML 标签并返回纯文本，同样跳过这些非内容元素 |
| `raw` | 返回未处理的原始响应体 |

### WebFetch 返回什么

每次响应都带着来源元数据：

- 最终 URL（重定向之后）
- HTTP 状态码
- 状态来源（本地 HTTP 为 `target_http`，远程抓取为 `provider_api`）
- 提供商 ID（本地 HTTP 为 `null`，或所选的远程提供商 ID）
- 内容类型
- 大小与截断字段：
  - `bytes_read` 与 `truncated`（因任何原因发生截断时为 `true`）
  - `response_truncated`（响应体超过 `web.fetch.max_response_bytes`（默认 750000 字节）时为 `true`）
  - `output_truncated`（提取后的文本超过生效上限时为 `true`）与 `effective_max_chars`（生效上限：请求的 `max_chars` 与 `web.fetch.max_chars` 中的较小值）
- 内容哈希（SHA-256）

本地 HTTP 抓取会返回上述三个详细截断字段；远程提供商响应会省略这些字段，因为无法得知上游截断情况。

运行 `holon config web-providers`（或在显式 `provider` 覆盖失败时查看错误 `details.available_providers`）可查看当前可用的抓取路由：默认本地 HTTP
路由（`provider_id: null`）以及各个可调用的远程提供商 ID、类型 `kind` 和支持的
`extract_modes`。远程抓取目前支持 `kind=deepseek`（仅 `auto`）、`kind=tavily`
（`auto` 或 `text`）、`kind=exa`（仅 `auto`）与 `kind=firecrawl`（仅 `auto`）。

抓取到的内容被运行时视为**不可信的外部内容**。Agent 收到的是带来源包装的内容，并被要求
不能仅凭抓取内容就提升信任级别。

### 用法示例

Agent 像调用其他工具一样调用 WebFetch：

```
WebFetch { url: "https://example.com/docs/api", max_chars: 5000 }
```

运行时抓取该 URL，应用 Holon 的网络策略，提取可读文本，并返回结果。

### 远程抓取提供商

远程提取直接复用已配置的 `web.providers.<id>` 条目（通过 `credential_profile` 引用 API 密钥，以及可选的 `base_url`），无需另外建立抓取配置。传给 `WebFetch(provider="<ID>")` 后会直接请求该服务，失败时不回退到其他提供商或本地 HTTP。

| 类型 | 支持的 `extract_mode` | `source` | `final_url` 与前提要求 |
|---|---|---|---|
| `deepseek` | 仅 `auto` | `deepseek_remote` | `final_url=null`；需要 API key profile |
| `tavily` | `auto`、`text` | `tavily_remote` | `final_url=null`；需要 API key profile |
| `exa` | 仅 `auto` | `exa_remote` | `final_url=null`；需要 API key profile；不保证结果实时性 |
| `firecrawl` | 仅 `auto` | `firecrawl_remote` | 有重定向记录时返回提供商上报的 `final_url`，否则为 `null`；需要 API key profile（Search 的免费额度不适用于 Scrape） |

远程抓取会把 URL 路径和查询参数发往所选服务，并返回**提供商 API** 的 HTTP 状态码（`status_source=provider_api`）。若实例配置了自定义 `allowed_hosts`/`denied_hosts` 规则或非默认的重定向上限，远程抓取会被拒绝；需要本地策略检查或 `raw` 模式时请省略 `provider`。

### DeepSeek 独立 Search / Fetch

引用已有 DeepSeek API key profile，不要把密钥写入配置：

```sh
holon config set web.providers.deepseek.kind deepseek
holon config set web.providers.deepseek.credential_profile deepseek:default
```

把 `deepseek:default` 换成实际 profile 名称。无需切换对话模型或 transport，
其他模型也可通过通用工具使用：

```text
WebSearch { query: "DeepSeek API 文档", provider: "deepseek", max_results: 5 }
WebFetch { url: "https://api-docs.deepseek.com/", provider: "deepseek", max_chars: 5000 }
```

Search 支持 `site:`、`-site:`、`lang:`、`after:`、`before:` 等查询运算符，
查询须为 1–128 个 Unicode 字符，空结果是合法响应。Fetch 只支持 `auto`，
返回 Markdown。两种 API 均独立计费，不包含在模型 token 费用中。

远程抓取会向 DeepSeek 披露目标 URL。Holon 校验初始公共 URL 并限制输出，
后续 DNS、重定向由服务方控制，无法在本地检查。因此设置了自定义 host 规则
或重定向上限时会拒绝远程抓取；需要这些策略或 `text`/`raw` 时请省略 `provider`。
远程来源信息为 `source=deepseek_remote`、`final_url=null`，`status` 表示
**提供商 API** 状态，不冒充源站 HTTP 状态；哈希和字节数描述返回的 Markdown。

## WebSearch

`WebSearch` 通过 Holon 的网络提供商注册表搜索网络，返回带引用的结构化结果。

### 参数

| 参数 | 必填 | 说明 |
|-----------|----------|-------------|
| `query` | 是 | 搜索查询字符串 |
| `max_results` | 否 | 返回的最大结果数 |
| `provider` | 否 | 省略则沿用已配置默认与模式；`"auto"` 按自动候选顺序配合已配置模式执行；`"aggregate"` 仅本次按顺序聚合查询并按规范 URL 去重；或传具体提供商 ID（不回退） |
| `language` | 否 | 可选语言提示；仅能力元数据声明支持区域/语言的提供商会消费（Google 和 SearchApi 映射为 `hl`，Brave 映射为 `search_lang`，SearXNG 传入其 `language` 参数以替代自动检测），其余提供商忽略 |
| `region` | 否 | 可选区域提示；由同一批提供商消费（Google 和 SearchApi 映射为 `gl`，Brave 映射为 `country`；SearXNG 在存在不含区域子标签的语言提示时将其合并进 `language` 区域字段，仅传区域提示时保持自动检测） |

### 路由与提供商发现

- 省略 `provider`：使用实例已配置的提供商与路由模式。
- 传入 `provider: "auto"`：按自动候选顺序配合已配置的路由模式查询。
- 传入 `provider: "aggregate"`：仅本次调用按顺序查询自动候选并按规范 URL 去重，直到拿够去重结果或达到尝试上限（`web.search.max_provider_attempts`）。
- 传入具体提供商 ID：仅查询该提供商，不做回退。

`auto` 和 `aggregate` 属于保留的选择器取值。若配置里注册了同名提供商，按该名称显式
调用会失败，需改名或省略 `provider`。

运行 `holon config web-providers`（或在显式 `provider` 覆盖被拒绝时查看错误 `details.available_providers`）可根据本地配置列出排序后的唯一可用搜索提供商
ID，直接传给 `WebSearch(provider="<ID>")`。每个条目带 `source` 来源标记：`configured`
（显式 `web.providers` 条目）、`builtin`（内置免 key 路由）或 `derived`（由具备
可独立派发原生搜索能力的已认证模型提供商自动派生）。路由选择器（`auto`、`aggregate`）
以及仅限对话轮次的原生搜索不会出现在列表中。

### 搜索提供商

Holon 使用基于提供商的搜索模型，有多种提供商可选。未配置任何提供商时，`auto`
模式使用内置的免 key 回退链：Firecrawl -> Keenable -> DuckDuckGo；显式配置的
提供商始终优先于该链。

- **DuckDuckGo（托管）**：Holon 内置的 HTML 搜索提供商，不需要 API key，是免 key
  回退链的最后一环。
- **腾讯云 WSA**：腾讯云 SearchPro / Web Search API。需要把 API key 存为凭据 profile。
  配置方式：`holon config set web.providers.tencent.kind tencent_cloud_wsa` 和
  `holon config set web.providers.tencent.credential_profile <profile>`。
- **博查 AI 搜索**：博查 AI Web Search API。需要把 API key 存为凭据 profile。配置方式：
  `holon config set web.providers.bocha.kind bocha` 和
  `holon config set web.providers.bocha.credential_profile <profile>`。
- **Google 可编程搜索**：通过 Programmable Search 引擎背后的 Custom Search
  JSON API 获取官方 Google 结果。需要 API key 凭据 profile 与引擎 ID（`cx`）；
  在 programmablesearchengine.google.com 创建引擎并启用"搜索整个网络"，
  使查询覆盖整个网络而非受限站点索引。配置方式：
  `holon config set web.providers.google.kind google`、
  `holon config set web.providers.google.engine_id <cx>` 和
  `holon config set web.providers.google.credential_profile <profile>`。
- **SearchApi**：通过 SearchApi 的 Google 引擎以结构化 JSON 获取 Google 结果页，
  无需创建搜索引擎 ID。需要把 API key 存为凭据 profile。配置方式：
  `holon config set web.providers.searchapi.kind searchapi` 和
  `holon config set web.providers.searchapi.credential_profile <profile>`。
- **Tapline**：通过 Tapline API 获取 Brave 网页结果。需要把 API key 存为凭据
  profile。配置方式：
  `holon config set web.providers.tapline.kind tapline` 和
  `holon config set web.providers.tapline.credential_profile <profile>`。
- **Keenable**：面向 Agent 的独立网页索引。公共端点无需 API key，配置密钥后改用
  认证端点，且属于默认免 key 回退链。配置方式：`holon config set web.providers.keenable.kind keenable`；
  需要密钥时再加
  `holon config set web.providers.keenable.credential_profile <profile>`。
- **Firecrawl**：搜索端点的免费额度无需 API key，配置密钥可提升限额，是免 key
  回退链的第一选择。配置方式：`holon config set web.providers.firecrawl.kind firecrawl`；
  需要密钥时再加
  `holon config set web.providers.firecrawl.credential_profile <profile>`。
- **模型原生搜索**：部分模型提供商（OpenAI、Anthropic）通过自家 API 支持原生网络搜索。
  在 "Auto" 模式下，对话轮次会优先使用它们。独立的 `WebSearch` 原生提供商是另一回事：
  只有通过 `WebSearch.provider` 显式点名才会运行。具备可用凭证且声明可独立派发原生
  搜索能力的模型提供商（目前为 `openai`、`openai-codex` 与 `gemini`）会自动派生原生条目
  并绑定模型目录 preferred route；同 id 的显式 `web.providers.<id>.model_route` 条目
  优先于派生路由。
- **DeepSeek**：独立 Search / Fetch API，通过 `kind=deepseek` 引用 API key profile，
  任意对话模型均可使用。绑定在官方站点 `https://api.deepseek.com` 的已认证 DeepSeek
  模型提供商也会自动派生仅显式点名可用的 `deepseek` 搜索条目（不进入默认、`auto` 或
  `aggregate` 候选链）。
- **Z.AI / BigModel**：`api.z.ai`（`kind=zai`，引擎 `search-prime`）与
  `open.bigmodel.cn`（`kind=bigmodel`；引擎 `search_std`、`search_pro`、
  `search_pro_sogou`、`search_pro_quark`，默认 `search_pro`）上的独立
  `POST /api/paas/v4/web_search` 服务。可用
  `web.providers.<name>.engine_id` 选择非默认引擎。已有对应官方模型 API key
  时也会自动派生匹配的仅显式点名条目；派生条目不会进入默认、`auto` 或
  `aggregate` 候选链。发现不代表账号已具备搜索权限，实际搜索请求可能计费。
- **SearXNG（自托管）**：开源元搜索引擎后端，无需 API 凭据，适合自托管与本地私密网络环境。配置方式：`holon config set web.providers.searxng.kind searxng` 与 `holon config set web.providers.searxng.base_url <url>`。详细部署与排错请参阅[用自托管 SearXNG 配置搜索后端指南](/zh-CN/guides/searxng-websearch-provider.md)。

所有提供商返回的搜索结果都会标准化为一致格式，包含标题、URL 和摘要文本。引用会被保留，
以便 Agent 用 `WebFetch` 跟进读取完整页面。

搜索配置属于引导流程的一部分，之后可用 `holon config set` 修改。

### WebSearch 返回什么

每条结果包含：

- 标题和 URL
- 摘要或概述文本
- 来源归属

结果是结构化的，Agent 可以在需要时用 `WebFetch` 跟进读取完整页面。工具描述明确告诉
Agent："Use WebFetch after search when full page content is needed."

### 用法示例

```
WebSearch { query: "Rust async runtime design patterns", max_results: 5 }
```

## 网络策略

Holon 对所有抓取和搜索操作应用可配置的网络策略：

- **允许的协议**：仅 `http` 和 `https`
- **域名过滤**：可配置的允许/拒绝列表
- **超时**：可配置的单请求超时
- **重定向**：跟随到可配置的上限

策略通过 Holon 配置控制，统一作用于 WebFetch 和 WebSearch。

## Agent 何时使用这些工具

Agent 根据任务上下文决定何时使用网络工具。常见模式：

- **调研**：Agent 用 WebSearch 找到信息，再用 WebFetch 读取具体页面。
- **查文档**：Agent 从网络上抓取 API 文档、RFC 或包文档。
- **验证**：Agent 用公开来源交叉核对说法。

运行时在面向模型的工具 schema 中暴露这两个工具，Agent 在任务需要网络访问时通过正常的
工具调用选择它们。

## XSearch

`XSearch` 使用 xAI 托管的 `x_search` 端点搜索公开的 X（Twitter）帖子。它作为一次隔离的
提供商请求运行，独立于主对话模型，并返回带引用的持久文本。

### 何时使用 XSearch

用于 X 特有的内容、账号或讨论。一般网页搜索用 `WebSearch`。

`query` 可以是关键词或自然语言问句。Holon 会为每个查询附加搜索意图指令，
使关键词式查询同样触发真实检索，而不是退化为聊天式回复。

### 参数

| 参数 | 必填 | 说明 |
|-----------|----------|-------------|
| `query` | 是 | 搜索查询字符串 |
| `allowed_x_handles` | 否 | 只保留这些 X 账号的结果（最多 10 个，不带 `@`） |
| `excluded_x_handles` | 否 | 排除这些 X 账号的结果（最多 10 个，不带 `@`） |
| `from_date` | 否 | 起始日期，`YYYY-MM-DD` 格式 |
| `to_date` | 否 | 结束日期，`YYYY-MM-DD` 格式 |

### XSearch 返回什么

| 字段 | 说明 |
|-------|-------------|
| `text` | 模型响应中的搜索结果文本 |
| `citations` | 结构化引用，含 URL、标题和文本位置索引 |
| `provider` | 始终为 `xai` |
| `backend` | 始终为 `x_search` |
| `model` | 用于搜索的 xAI 模型 |
| `diagnostics` | 提供商请求 ID、延迟和托管条目类型计数；模型未调用搜索工具直接作答时包含 `search_not_triggered: true` |

### 前置条件

XSearch 需要：

1. **配置好 xAI 提供商**，使用 `openai_responses` transport 和有效凭据（通过 Codex 的
   OAuth 设备登录，或 API key）。
2. **启用 XSearch**（有 xAI 凭据时默认启用）。

停用 XSearch：

```bash
holon config set x_search.enabled false
```

### 配置

XSearch 配置使用这些键：

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `x_search.enabled` | boolean | `true` | 有 xAI 凭据时启用 XSearch |
| `x_search.model` | model_ref | `grok-4.3` | 隔离 XSearch 请求使用的 xAI 模型路由 |
| `x_search.timeout_seconds` | integer | `60` | 请求超时秒数 |

默认模型是 `grok-4.3`。XSearch 使用 xAI 提供商的 OAuth 凭据，只在收到 401 Unauthorized
响应时刷新 token。

### 用法示例

```
XSearch { query: "Holon runtime agent framework", from_date: "2026-01-01" }
```

## 配置

网络工具通过 Holon 的 web 配置项控制：

```bash
# 查看当前 web 配置
holon config get web.search.enabled

# 完全停用网络工具
holon config set web.fetch.enabled false
holon config set web.search.enabled false
```

完整的 web 配置 schema 见[配置参考](/zh-CN/reference/configuration.md)。

## 另见

- [模型工具 schema 清册](/zh-CN/reference/model-tool-schema-inventory.md)：工具注册与稳定性
- [集成指南](/zh-CN/guides/automate-over-http.md)：HTTP 控制平面和 webhook
- [配置参考](/zh-CN/reference/configuration.md)：网络策略设置
