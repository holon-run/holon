---
title: 配置：模型与提供商
summary: 模型路由、提供商设置与 OAuth 登录、模型编目覆盖，以及 Agent 级模型选择。
order: 15.1
---

# 配置：模型与提供商

本页说明如何配置模型路由与提供商端点、完成 OAuth 提供商登录，以及查看或覆盖 Holon 的模型选择。

返回[配置参考](./configuration.md)。

## 模型与提供商设置

| 键 | 类型 | 说明 |
|-----|------|-------------|
| `vision.default` | model_route_ref_or_auto | ViewImage 视觉观测的路由引用。未设置时自动发现支持图像的提供商 |
| `image_generation.default` | model_route_ref_or_auto | GenerateImage 请求的路由引用。未设置时选择第一个支持图像生成的轮次模型 |
| `model.default` | model_route_ref | 默认可执行路由，例如 `"anthropic@default/claude-sonnet-4-6"` |
| `model.fallbacks` | model_route_ref_list_or_auto | 有序的可执行回退路由；条目也可以是 `auto`。未设置或为空时默认为 `auto`，即每个已认证提供商展开一个首选路由 |
| `runtime.disable_provider_fallback` | boolean | 禁用提供商/模型回退，要求确定性的单提供商执行 |

提供商链是主模型（agent 覆盖，未设置覆盖时为 `model.default`）后跟 `model.fallbacks`。
`model.default` 不会作为隐式回退加入链中；如需兜底，请在 `model.fallbacks` 中显式列出，
或依赖 `auto` 默认值。

```bash
# 设置默认模型
holon config set model.default "deepseek-anthropic@default/deepseek-v4-pro"

# 添加回退模型（JSON 数组）
holon config set model.fallbacks '["anthropic@default/claude-sonnet-4-6","minimax@default/MiniMax-M2.7"]'

# 使用 auto 默认值（每个已认证提供商一个首选路由）
holon config set model.fallbacks '["auto"]'

# 读取当前默认值
holon config get model.default

# 查看全部当前配置
holon config list

# 删除配置键（恢复默认值）
holon config unset model.fallbacks
```

## 按模型策略

`models.catalog` 键用于覆盖特定提供商/模型引用的运行时元数据。`model.unknown_fallback.*`
下的键控制缺少内置元数据的模型的策略。

模型元数据与可执行选择使用不同的身份：

- `provider/model` 是逻辑模型引用，供 `models.catalog` 使用。
- `provider@endpoint/model` 是模型路由引用，供默认值、回退、视觉与图像生成选择以及
  Agent 覆盖使用。

### 模型编目覆盖（`models.catalog`）

`models.catalog` 接收一个 JSON 对象，将逻辑模型引用（`provider/model`）映射到元数据覆盖对象。常见覆盖字段包括：

| 字段 | 类型 | 说明 |
|------|------|------|
| `capabilities.agent_turn` | 布尔值 | 模型是否可承载主要的 Agent 对话轮次 |
| `capabilities.decision` | 布尔值 | 是否允许模型参与咨询决策（Advisory Decisions） |
| `capabilities.image_input` | 布尔值 | 声明多模态视觉输入能力 |
| `capabilities.image_generation` | 布尔值 | 声明图像生成能力 |
| `capabilities.supports_reasoning` | 布尔值 | 是否启用推理强度（Reasoning Effort）调节 |
| `decision_protocol` | 枚举 | 决策模型的通信协议：`jev`、`cloudflare_clef`、`openai_decisions` 或 `openai_compatible` |
| `context_window_tokens` | 整数 | 模型上下文窗口总 Token 数 |
| `prompt_budget_estimated_tokens` | 整数 | 自动压缩触发前的预留 Prompt 预算 |
| `display_name` | 字符串 | 模型的用户界面显示名称 |

```bash
# 在模型编目中注册具备决策能力与通信协议的自定义模型
holon config set models.catalog '{"cloudflare/clef-flash":{"decision_protocol":"cloudflare_clef","capabilities":{"decision":true}}}'
```

旧的 `provider/model` 选择值仍被接受，但所有新的写入都会带上 endpoint。用以下命令检查
或显式重写现有配置与 Agent 状态：

```bash
holon config migrate-model-routes          # 试运行
holon config migrate-model-routes --write  # 经校验的规范化重写
```

写入会创建一次性配置备份，并在一个 SQLite 事务中更新所有 Agent 状态。无效或有歧义的
引用会阻止部分写入。

### 精确路由缓存覆盖（`models.routes`）

`models.routes` 将精确的 `provider@endpoint/model` 引用映射到端点／模型政策。
与 `models.catalog` 不同，必须明确写出 endpoint。例如，仅关闭一条路由的
Anthropic 显式缓存断点，不影响同端点的其他模型：

```json
{
  "models": {
    "routes": {
      "dashscope@token-plan/deepseek-v4.1-flash": {
        "cache_capabilities": { "cache_control": false }
      }
    }
  }
}
```

这是手动覆盖示例，不是对该路由服务端缓存支持的断言。缺省／null 继承；优先级为：
用户精确路由 > 用户显式 provider 配置 > 内置精确路由 > 端点默认 > 兼容默认
（`true`）。显式 `true` 和 `false` 都可覆盖较宽配置；非 Anthropic transport
不消费此政策。

通过 `holon config get/set/unset models.routes` 查看、替换或移除整个对象；
设置时保留无关条目。非法字段、格式错误的路由和冲突别名会报错；移除覆盖后恢复继承。
关闭显式控制也会关闭依赖缓存的 Claude Code 请求伪装，但不关闭服务端隐式缓存，
也不保证降低费用。每轮 `provider_request_diagnostics.anthropic_cache` 分别记录
实际开关、来源、精确路由与 wire 断点数；服务端缓存 usage 仍单独记录在
`provider_cache_usage`。旧记录缺失的新字段表示未知。

## 提供商配置

Holon 内置 40+ 个提供商的定义。你可以在 `config.json` 中添加或覆盖提供商。

### 列出已注册提供商

```bash
holon config providers list
```

每个提供商条目会显示它的 transport 协议（`anthropic_messages`、`openai_chat_completions`
等）、base URL 和凭据要求。

### Ollama（本地）

Holon 内置 [`ollama`](/zh-CN/reference/models.md) 提供商，用于通过
[Ollama](https://ollama.com) 在本地运行模型。它不需要 API key，通过 Anthropic Messages
transport 连接本地 Ollama 服务器 `http://127.0.0.1:11434`。

1. 安装并启动 Ollama，然后拉取模型，例如 `ollama pull qwen3.8:latest`。
2. 在 `holon onboard` 中选择 Ollama，或直接设置：

```bash
holon config set model.default "ollama/qwen3.8:latest"
```

Holon 启动时不会自动探测未配置的免凭据提供商。只有在你主动启用后，系统才会发现并加载本地
Ollama（或 `vllm`）模型——例如在模型路由中引用该提供商（`model.default`、
`model.fallbacks`、`vision.default`、`vision.candidates`、`image_generation.default`
或 `models.catalog`），在 `config.json` 中声明 `providers.ollama`，或手动执行一次模型
刷新。

### 添加自定义提供商

`holon config providers set <provider> [options]` 用于创建或更新提供商。

选项：
- `--transport`：协议，取值为 `anthropic_messages`、`openai_chat_completions` 或 `openai_responses`
- `--base-url`：API 端点基础 URL
- `--credential-source`：`none`、`env`、`credential_profile` 或 `external_cli`
- `--credential-kind`：`none`、`api_key` 或 `session_token`
- `--credential-env`：环境变量名（当 source 为 `env` 时）
- `--credential-profile`：凭据存储 profile（当 source 为 `credential_profile` 时）
- `--credential-external`：外部凭据命令（当 source 为 `external_cli` 时）

通过 HTTP 控制面（`PATCH /api/control/runtime/config`）或 Web GUI 设置页，也可以在
同一批更新中为一个新的提供商 ID 同时声明 `providers.<id>.transport` 和有效的
`providers.<id>.base_url` 来创建自定义提供商。

### 提供商 HTTP 超时

自定义提供商与持久化提供商接受可选的 `timeouts` 对象，包含键
`connect_secs`、`request_secs`、`text_headers_secs`、`body_secs`、`idle_ms`
和 `total_secs`。所有字段均为可选的正整数；`0`、未知字段与超范围取值都会被视为配置错误。

| 键 | 含义 | 全局默认值 |
|-----|---------|----------------|
| `connect_secs` | 连接超时（秒） | `30` |
| `request_secs` | 请求超时（秒） | `300` |
| `text_headers_secs` | 文本响应头超时（秒） | `90` |
| `body_secs` | 响应体超时（秒） | `300` |
| `idle_ms` | 流式空闲超时（毫秒） | `300000` |
| `total_secs` | 总截止时间（秒） | 未设置（无总截止时间） |

解析优先级为 环境变量 > 端点 > 提供商 > 内置 > 全局默认值，未设置的字段继承下一层的取值。唯一覆盖默认值的内置提供商是 `llamacpp`（`text_headers_secs`：`600`）。

### 提供商端点与 Plan

提供商配置把提供商账号与其具体端点分开。旧版提供商键仍用于配置默认端点：

```bash
holon config set providers.openai.transport openai_responses
holon config set providers.openai.base_url "https://api.openai.com/v1"
```

它们是 `providers.openai.endpoints.default.transport` 和
`providers.openai.endpoints.default.base_url` 的快捷方式。当同一提供商账号需要另一个
transport、base URL 或凭据策略时，使用端点键：

```bash
holon config set providers.volcengine.endpoints.image-openai.transport openai_chat_completions
holon config set providers.volcengine.endpoints.image-openai.base_url "https://ark.cn-beijing.volces.com/api/plan/v3"
holon config set providers.volcengine.plans.image-openai.endpoint image-openai
```

plan 把稳定的提供商别名（例如 `volcengine-image-openai`）映射到具名端点。规范化选择会
显式持久化该路由，例如 `volcengine@image-openai/model-id`。已有的内置别名和更旧的
`provider/model` 引用继续作为兼容输入可用。

同一提供商的协议子端点共用同一个提供商账号，因此会继承主入口配置的凭据。为
`opencode-go` 配置 credential profile 后，其 `@messages` 路由同样可用；为
`tencent-tokenhub` 配置后，其 `@messages` 与 `@responses` 路由同样可用：

```bash
holon config set providers.opencode-go.auth.source credential_profile
holon config set providers.opencode-go.auth.kind api_key
holon config set providers.opencode-go.auth.profile "opencode-go:default"
```

- 继承只发生在同一提供商的 `(provider, endpoint)` 组合之间，不跨提供商复用凭据。
- 只有共用提供商账号的子端点才会继承：自带独立密钥的 plan 端点（`dashscope-token-plan`、`stepfun-plan`、`byteplus-coding`）保留自己的密钥，不会回落到主账号。
- 子端点显式配置的凭据优先：`providers.<子端点 id>.auth` 或 `providers.<provider>.endpoints.<endpoint_id>.auth` 均优先于继承。
- 主入口没有配置凭据时，子端点保留内置默认值，不会凭空获得凭据。

### 提供商模型发现（Provider Discovery）

模型发现与推理 `transport` 分开配置，因此支持多种协议的网关可以共用同一份模型列表：

```bash
holon config set providers.my-gateway.discovery.kind openai_models
holon config set providers.my-gateway.discovery.path /models
holon config set providers.my-gateway.discovery.decoder magpie
holon config set providers.my-gateway.endpoints.anthropic.discovery.path /v1/models
```

- `providers.<id>.discovery` 是提供商级默认配置；`providers.<id>.endpoints.<endpoint_id>.discovery` 可按端点覆盖。
- `kind`：`openai_models` 或 `disabled`。`disabled` 会关闭包括 `openai_chat_completions` 默认 `/v1/models` 回退在内的自动发现。
- `path`：相对于生效端点的 `base_url`。配置加载时会拒绝绝对 URL、`..` 路径段、查询串、片段和百分号转义，拼接后的 URL 不会离开端点所在源。
- `decoder`：可选，指定如何解析模型列表响应。默认为 `openai_compatible`。内置 `magpie` 提供商已默认启用 `magpie` 解码器；若自定义网关返回带 `display_name`/`owned_by`/`context_window`/`kind` 的 Magpie 形态列表，也可显式设为 `magpie`。支持的解码器包括 `openai_compatible`、`magpie`、`aiapi_network`、`martllm`、`hugging_face`、`kilo`、`near_ai`、`open_code_go`、`open_router`、`synthetic`、`tencent_token_hub`、`trusted_router`、`venice`、`vercel_ai_gateway`、`arcee`；`ollama` 由专用路径处理，不可配置。设置 `decoder` 时必须同时配置 `kind`，且 `disabled` 不能搭配 `decoder`；未知值或 `disabled` + `decoder` 属于配置错误。
- 未配置 `discovery` 时保持原有行为。未知 `kind` 值与未知字段会直接报配置错误，不会静默回退。
- 发现缓存按 `provider@endpoint` 隔离；修改某端点的 `base_url` 或 `discovery.path` 只会让该端点的缓存失效。

### 删除提供商

```bash
holon config providers remove my-proxy
```

## 提供商 OAuth 与登录流程

部分提供商使用 OAuth 或浏览器登录，而不是静态 API key。Holon 支持两种 OAuth 风格流程：

### OpenAI Codex OAuth

Codex 支持两种 OAuth 流程：

- **设备 OAuth（推荐）**：Holon 请求设备码，打印验证 URL 和用户码。在任意浏览器中打开
  该 URL 并输入用户码，daemon 会自动轮询完成状态。整个流程作为后台任务运行（见 Web GUI
  的任务监控）。
- **浏览器 OAuth**：`codex` CLI 打开浏览器进行 OAuth 登录，并把凭据存储在本地。Holon
  通过 `external_cli` 读取它。

浏览器 OAuth 使用 `credential_source: external_cli` 和 `credential_kind: oauth`；设备
OAuth 则通过引导向导完成。

如果凭据过期，再次运行 `holon onboard`：向导会检测到过期并引导你重新认证。

### Vercel AI Gateway OIDC

Vercel AI Gateway 使用 OpenID Connect（OIDC）进行认证。当选择 Vercel 作为提供商时，
引导向导支持这一流程。

对于 OAuth 和 OIDC 流程，推荐的设置路径是：

```bash
holon onboard
```

向导会处理整个 OAuth 流程并安全存储凭据。除非你在编写无头部署脚本，否则不要尝试在
`config.json` 中手动配置 OAuth 提供商。

## 列出可用模型

```bash
holon config models list
```

默认仅列出已就绪、可选的模型。加 `--all` 可包含不可用模型及其诊断原因（等价于
`include_unavailable=true`），并可用 `--provider <provider>` 或
`--operation <view_image|generate_image>` 进一步收窄。每条记录包含规范
`model_ref`、可用性、可选标记、凭据状态、媒体能力与策略（上下文窗口、最大输出
token 数、能力）。

`holon config providers list` 仍是配置平面清单：列出全部内置与已配置提供商，不含
可用性与媒体聚合。若需要运行时解析后的投影（可用性、transport、凭据状态、按媒体
操作的可选模型计数），使用 `holon config model-providers list`，它与
`GET /api/models/providers` 同源：

```bash
holon config model-providers list                        # 可达的提供商
holon config model-providers list --operation generate_image
holon config model-providers list --all                  # 包含不可用提供商
```

## Agent 级模型覆盖

每个 Agent 都可以覆盖默认模型：

```bash
holon agent model set "anthropic@default/claude-sonnet-4-6" reviewer
```

该覆盖存储在 Agent 自己的配置中，而不是全局的 `model.default`。
