---
title: 配置：凭据
summary: 凭据 profile、CLI 导入、OAuth 登录凭据与提供商环境变量。
order: 15.2
---

# 配置：凭据

本页说明如何保存、导入或移除凭据 profile，并介绍 Holon 对 OAuth 凭据与提供商环境变量的解析方式。

返回[配置参考](./configuration.md)。

## 凭据管理

凭据安全存储在 `~/.holon/credentials.json`。使用 `config credentials` 子命令，**不要直接编辑这个文件**。

### 设置凭据

```bash
# 推荐：用 --stdin 避免 shell 历史泄露
holon config credentials set --kind api_key --stdin deepseek
# 粘贴 API key 后回车（Ctrl+D 结束）

# 备选：--material（会出现在 shell 历史中，不推荐）
holon config credentials set --kind api_key --material "sk-..." deepseek
```

`<PROFILE>` 参数是你自选的标签（例如 `deepseek`、`bigmodel`、`openai`）。

### 导入凭据

`holon config credentials import <PROFILE> --from gh [--hostname github.com]`
会运行 `gh auth token --hostname <host>`，并把结果存储为 `bearer_token`
profile。这是一次显式导入，要求 `gh` 已针对该主机完成认证。

### OAuth 凭据

使用 `holon config credentials oauth` 存储和维护 OAuth 凭据 profile（例如通过
`holon config connector add ... --credential <PROFILE>` 绑定到某个连接器实例）：

- **桌面 / 交互式登录（`oauth login`）**：
  `holon config credentials oauth login <PROFILE> --endpoint <MCP_RESOURCE_URL>`
  会从 `--endpoint` 发现 OAuth protected-resource 与授权服务器元数据，并在服务器支持时动态注册客户端。默认的 `authorization_code` 流程会在 `127.0.0.1` 上打开临时回环回调（随机端口），打印授权 URL 并尝试打开浏览器；传 `--redirect-uri` 会跳过回环监听，改为提示粘贴完整回调 URL。也可以使用 `--flow device_code` 和 `--flow client_credentials`（两者都不接受 `--redirect-uri`），以及 `--scope`（省略时，`oauth login` 与 `oauth start` 默认请求 protected-resource metadata 声明的 `scopes_supported`，未声明时回退到授权服务器元数据的 `scopes_supported`，两处都未声明时不发送 `scope` 参数；显式传入 `--scope` 时仅请求指定的 scope，不与元数据 scope 合并；共享授权服务器可能列出超出目标资源所需的权限，尤其是无交互式确认的 `client_credentials` 流程，建议按需显式指定 `--scope`）、`--client-id`、`--client-secret-stdin`（从重定向的标准输入读取；拒绝交互式终端）、`--registration-redirect-uri`（当服务商的 device_code 动态注册要求 redirect URI 时，补充一条仅用于注册的 `redirect_uris`；不会打开回调监听）和发现覆盖项（`--issuer`、`--authorization-endpoint`、`--token-endpoint`、`--registration-endpoint`、`--resource-metadata-url`、`--device-authorization-endpoint`）。
- **无头 PKCE 登录（`oauth start` + `oauth complete`）**：
  `holon config credentials oauth start <PROFILE> --endpoint <URL> --redirect-uri <REGISTERED_URI>`
  会启动一个 15 分钟后过期的一次性会话，并输出
  `{profile, kind, session_id, authorization_url, scopes, expires_at}`。随后用
  `holon config credentials oauth complete <PROFILE> --session-id <ID> [--authorization-response <CALLBACK_URL_OR_CODE>]`
  完成（省略 `--authorization-response` 时从标准输入读取；优先使用完整回调 URL，以便执行 `state` 与 issuer 校验）。
- **刷新与登出**：
  `holon config credentials oauth refresh <PROFILE>` 强制刷新 token（需要 refresh token）。`holon config credentials oauth logout <PROFILE>` 删除本地 OAuth profile 与待完成的登录会话，但不会在提供方撤销授权。

端到端的 MCP 凭据与绑定流程见[接入 MCP 事件源与工具](/zh-CN/guides/connect-mcp-event-sources.md)。

### 列出与删除

```bash
holon config credentials list
holon config credentials remove deepseek
```

### 环境变量

作为凭据存储的替代方案，Holon 从环境变量读取 API key：

| 提供商 | 环境变量 |
|----------|---------------------|
| Anthropic | `ANTHROPIC_AUTH_TOKEN` |
| DeepSeek | `DEEPSEEK_API_KEY` |
| OpenAI | `OPENAI_API_KEY` |
| BigModel (Zhipu) | `BIGMODEL_API_KEY` |
| MiniMax | `MINIMAX_API_KEY` |
| Xiaomi MiMo | `XIAOMI_API_KEY` |
| OpenRouter | `OPENROUTER_API_KEY` |
| Fireworks | `FIREWORKS_API_KEY` |
| Together | `TOGETHER_API_KEY` |
| TrustedRouter | `TRUSTEDROUTER_API_KEY` |
| AI API (aiapi.network) | `AIAPI_NETWORK_API_KEY` |
| Mistral | `MISTRAL_API_KEY` |
| xAI | `XAI_API_KEY` |
| Moonshot | `MOONSHOT_API_KEY` |
| NEAR AI Cloud（TEE 推理） | `NEARAI_API_KEY` |
| Volcengine | `VOLCENGINE_API_KEY` 或 `ARK_API_KEY` |
| StepFun | `STEPFUN_API_KEY` |
| Qwen | `QWEN_API_KEY` 或 `DASHSCOPE_API_KEY` |
| HuggingFace | `HUGGINGFACE_API_KEY` 或 `HF_TOKEN` |
| Venice | `VENICE_API_KEY` |
| Chutes | `CHUTES_API_KEY` |
| NVIDIA | `NVIDIA_API_KEY` |

完整且最新的列表请运行 `holon config providers list`。

### 凭据来源

| 来源 | 说明 |
|--------|-------------|
| `none` | 不需要凭据（仅本地提供商） |
| `env` | 从环境变量读取凭据 |
| `credential_profile` | 按 profile 名从 `~/.holon/credentials.json` 读取凭据 |
| `external_cli` | 运行外部 CLI（例如 `codex`）获取凭据 |
