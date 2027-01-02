---
title: "Configuration: Credentials"
summary: Credential profiles, CLI imports, OAuth login profiles, and provider environment variables.
order: 15.2
---

# Configuration: Credentials

Use this page to store, import, or remove credential profiles and to see how Holon resolves OAuth credentials and provider environment variables.

Back to [Configuration Reference](./configuration.md).

## Credential Management

Credentials are stored securely in `~/.holon/credentials.json`. Use `config credentials` subcommands — **never edit this file directly**.

### Setting Credentials

`holon config credentials set --kind <kind> --stdin <profile>` reads secret
material from standard input. `--material <value>` is also accepted, but can
expose the secret in shell history and process arguments; use `--stdin`.
See the [credential setup steps](/guides/configure-models.md#steps).

The `<PROFILE>` argument is a label you choose (e.g. `deepseek`, `bigmodel`, `openai`).

### Importing Credentials

`holon config credentials import <PROFILE> --from gh [--hostname github.com]`
runs `gh auth token --hostname <host>` and stores the result as a `bearer_token`
profile. This is an explicit import and requires `gh` to already be
authenticated for that host.

### OAuth Credentials

Use `holon config credentials oauth` to store and maintain OAuth credential
profiles (for example, to bind a connector instance with
`holon config connector add ... --credential <PROFILE>`):

- **Desktop / interactive login (`oauth login`)**:
  `holon config credentials oauth login <PROFILE> --endpoint <MCP_RESOURCE_URL>`
  discovers OAuth protected-resource and authorization-server metadata and
  dynamically registers a client when supported. The default
  `authorization_code` flow opens a temporary loopback callback on `127.0.0.1`
  (random port), prints the authorization URL, and tries to open the browser;
  passing `--redirect-uri` skips the loopback listener and prompts for the full
  callback URL. `--flow device_code` and `--flow client_credentials` are also
  available (`--redirect-uri` is rejected for both), along with `--scope`
  (when omitted, both `oauth login` and `oauth start` default to
  `scopes_supported` from protected-resource metadata, falling back to
  authorization-server metadata, or omit `scope` when neither advertises
  scopes; when passed, Holon requests only the specified scopes without merging
  metadata scopes—prefer explicit `--scope` when using a shared authorization
  server that advertises broader scopes, especially with non-interactive
  `client_credentials`),
  `--client-id`, `--client-secret-stdin` (reads from redirected stdin; refuses
  an interactive terminal), `--registration-redirect-uri` (adds a
  registration-only `redirect_uris` entry for device-code dynamic registration
  when a provider requires one; it opens no callback listener), and discovery
  overrides (`--issuer`,
  `--authorization-endpoint`, `--token-endpoint`, `--registration-endpoint`,
  `--resource-metadata-url`, `--device-authorization-endpoint`).
- **Headless PKCE login (`oauth start` + `oauth complete`)**:
  `holon config credentials oauth start <PROFILE> --endpoint <URL> --redirect-uri <REGISTERED_URI>`
  begins a 15-minute one-time session and prints
  `{profile, kind, session_id, authorization_url, scopes, expires_at}`. Finish
  with `holon config credentials oauth complete <PROFILE> --session-id <ID> [--authorization-response <CALLBACK_URL_OR_CODE>]`
  (omit `--authorization-response` to read from stdin; prefer the full callback
  URL so `state` and issuer validation run).
- **Refresh and logout**:
  `holon config credentials oauth refresh <PROFILE>` forces a token refresh
  (requires a refresh token). `holon config credentials oauth logout <PROFILE>`
  removes the local OAuth profile and outstanding login sessions without
  revoking consent at the provider.

See [Connect MCP event sources and tools](/guides/connect-mcp-event-sources.md)
for the end-to-end MCP credential and binding workflow.

### Listing & Removing

```bash
holon config credentials list
holon config credentials remove deepseek
```

### Environment Variables

As an alternative to the credential store, Holon reads API keys from environment variables:

| Provider | Environment Variable |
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
| NEAR AI Cloud (TEE inference) | `NEARAI_API_KEY` |
| Volcengine | `VOLCENGINE_API_KEY` or `ARK_API_KEY` |
| StepFun | `STEPFUN_API_KEY` |
| Qwen | `QWEN_API_KEY` or `DASHSCOPE_API_KEY` |
| HuggingFace | `HUGGINGFACE_API_KEY` or `HF_TOKEN` |
| Venice | `VENICE_API_KEY` |
| Chutes | `CHUTES_API_KEY` |
| NVIDIA | `NVIDIA_API_KEY` |

For a complete, up-to-date list, run `holon config providers list`.

### Credential sources

| Source | Description |
|--------|-------------|
| `none` | No credential required (local-only providers) |
| `env` | Read credential from an environment variable |
| `credential_profile` | Read credential from `~/.holon/credentials.json` by profile name |
| `external_cli` | Run an external CLI (e.g., `codex`) to obtain a credential |
