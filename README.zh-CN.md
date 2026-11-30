# Holon

[English](README.md) | 中文

[![Release](https://img.shields.io/github/v/release/holon-run/holon?sort=semver)](https://github.com/holon-run/holon/releases/latest)[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

**在自己的电脑或服务器上，创建和运行可自部署的常驻 AI Agent（Always-on AI Agent）。**

Holon 是开源、本地优先的常驻 AI Agent 工作台，底层由自研 **Rust Agent 运行时**驱动。个人和团队可以分配显式工作项（WorkItem）、跨会话保留持久状态，并让 Agent 基于事件等待与唤醒持续跟进工作，而不是套在第三方编码 CLI 外层的对话壳。

> 正在选型自部署 AI 助手或对比 Agent 运行时？请参阅英文对照页：[Architecture comparison](docs/website/concepts/architecture-comparison.md)。

## Holon 提供什么？

| 能力 | 说明 |
|---|---|
| **可延续的 Agent 工作现场** | 每个 Agent 在 Holon 中都有自己的连续工作现场，而不是随每次终端、请求或客户端连接重新开始。 |
| **Work-first 的任务模型** | Holon 把任务、等待、执行进展和最终交付组织为明确的 Work，而不是散落在一次次对话里。 |
| **事件驱动的等待与唤醒** | Agent 可以等待任务结果、外部事件或操作者输入，并在条件满足时回到对应工作继续推进。 |
| **明确的上下文与信任边界** | Holon 区分操作者输入、外部事件、工具结果和内部执行痕迹，避免不同来源的信息被混在一起。 |
| **本地优先的执行环境** | Holon 面向本地仓库、shell、worktree 和开发工具链，让 Agent 在真实工作环境中执行任务。 |

> Keep agent work alive in your local workspace.

## 快速开始

Holon 提供两种交互方式：**TUI**（终端）和 **Web GUI**（浏览器）。

### 1. 安装

```bash
brew tap holon-run/tap && brew install holon
```

或使用 npm 安装（Node.js 18+）：

```bash
npm i -g @holon-run/holon
```

或从 [GitHub Releases](https://github.com/holon-run/holon/releases/latest) 下载预编译二进制。

### 2. 配置 Provider

```bash
holon onboard
```

交互式引导配置 Provider 凭据。也可以在启动 daemon 后通过 Web GUI 的
**Settings** 页面配置 Provider。详见
[Configuration Reference](docs/website/reference/configuration.md) 和
[Web GUI 指南](docs/website/guides/use-web-gui.md)。

### 3. 启动 daemon

```bash
holon daemon start
```

### 4a. TUI（终端）

```bash
holon tui
```

选择 Agent 即可开始工作。TUI 断开后 Agent 仍会在 daemon 中继续运行。

### 4b. Web GUI（浏览器）

打开 <http://localhost:7878>，创建 Agent 并通过聊天界面工作，
内置文件浏览器、任务跟踪等功能。

更多：[TUI 指南](docs/website/reference/tui.md) · [Web GUI 指南](docs/website/guides/use-web-gui.md) · [首个 Agent](docs/website/getting-started/first-agent.md)

## 安装

Holon 通过预编译二进制、npm 包和容器镜像分发。

```bash
brew tap holon-run/tap
brew install holon
holon --help
```

也可以安装 npm 元包（Node.js 18+，自 `v0.63.0` 稳定版起可用；发布前请使用 Homebrew 或从 GitHub Releases 下载二进制）：

```bash
npm i -g @holon-run/holon
```

npm 通过 `optionalDependencies` 自动选择当前平台的二进制包
（`@holon-run/holon-darwin-arm64`、`@holon-run/holon-darwin-x64` 或
`@holon-run/holon-linux-x64-gnu`），无安装期脚本、无下载动作；
启动器将 argv、stdio、退出码与信号原样透传给二进制。升级使用
`npm i -g @holon-run/holon@latest`。Linux 需要 glibc 2.35 或更新版本；
musl（Alpine）与 linux-arm64 构建暂未发布。

也可以使用一条命令安装最新稳定版（Linux amd64、macOS amd64/arm64，自 `v0.63.0` 稳定版起可用；发布前请使用 Homebrew 或从 GitHub Releases 下载二进制）：

```bash
curl -fsSL https://get.holon.run/install.sh | sh
```

安装脚本会下载最新稳定版 release、校验归档 sha256，并把 `holon` 安装到
`~/.local/bin`（无需 sudo；可用 `--prefix <dir>` 或 `HOLON_INSTALL_DIR`
覆盖，PATH 缺失时会给出提示）。脚本本身也附加在每个稳定 release 的资产
中，因此 `https://github.com/holon-run/holon/releases/latest/download/install.sh`
同样可用。`HOLON_DOWNLOAD_BASE` 可指向镜像下载布局；`--version`、
`--dry-run` 与 macOS 应用相关选项见 `install.sh --help`。

也可以从 [GitHub Releases](https://github.com/holon-run/holon/releases/latest)
下载 Linux amd64、macOS amd64 和 macOS arm64 预编译二进制。
Linux amd64 二进制支持 Ubuntu 22.04 或更新版本（glibc 2.35 或更新版本）。

macOS 13 或更新版本的用户也可以从同一发布页面安装
`Holon-<version>.dmg`。原生菜单栏应用与 CLI 控制同一个 daemon，支持登录时
启动，并可将内置 CLI 安装到 `~/.local/bin`，不会覆盖其他安装来源。

### 更新渠道

CLI 与应用的更新归属各自的安装渠道，互不覆盖：

- 包管理器安装的 CLI（Homebrew、npm）通过同一包管理器升级
  （`brew upgrade holon`、`npm i -g @holon-run/holon@latest`）。
- `install.sh` 安装的 CLI 通过重新运行脚本更新（默认最新稳定版，可用
  `--version vX.Y.Z` 固定版本）。
- `Holon.app` 通过 Sparkle 自更新，自带运行时位于
  `Contents/Resources/bin/holon`；CLI 更新不会触碰它，因此应用与 CLI 的
  版本可能不一致，但两者控制的是同一个 daemon。

下文示例假设 `holon` 已在 `PATH` 中。

### Docker

发布镜像会推送到 GitHub Container Registry。容器以前台方式运行
`holon serve`；由于监听非 loopback 地址，必须配置 control token：

```bash
docker run --rm \
  -p 127.0.0.1:7878:7878 \
  -e HOLON_CONTROL_TOKEN='replace-with-a-long-random-token' \
  -e HOLON_MODEL='openai/gpt-5.4' \
  -e OPENAI_API_KEY \
  -v holon-home:/var/lib/holon \
  ghcr.io/holon-run/holon:latest
```

使用其他 provider 时，请替换模型和凭据环境变量。Holon 会在服务启动前校验
配置的模型 provider 是否可用。

基础镜像包含 Git 和常用 shell/网络工具。需要操作项目时，请把可写 workspace
挂载到 `/workspace`；如果 Agent 需要额外开发工具链，可以基于该镜像派生项目镜像。
当前发布镜像仅支持 Linux amd64。

若想在尚未配置模型提供商时通过浏览器快速试用，可使用仓库内置的 Compose 入口：

```bash
docker compose up --build
```

Compose 会将 Holon 状态和工作区持久化到具名卷中，以 `HOLON_BOOTSTRAP=1` 启动，并将浏览器自动重定向到 <http://localhost:7878/settings>。在此配置模型提供商凭据和默认模型即可；在运行时确认默认提供商就绪前，任务和工具变更操作保持阻断。若要向本机以外的网络暴露端口，请务必设置 `HOLON_CONTROL_TOKEN`。

[![Deploy on Railway](https://railway.com/button.svg)](https://railway.com/new/template/holon?utm_medium=integration&utm_source=button&utm_campaign=holon)

如需一键部署到 Railway，可使用上方模板按钮。模板固定稳定版镜像，并将运行时状态与工作区保存在同一个 Railway Volume 中。模板参数、手动配置与升级说明见 [Railway 部署说明](docs/deployment-railway.md)。

容器发布级 smoke，以及可选的真实 LLM workspace/WorkItem 验收用例，请参考
[Docker 发布验收](docs/testing/docker-acceptance.md)。

## Provider 配置

Holon 需要配置模型提供商后才能运行 Agent。推荐方式：

- **`holon onboard`** — 交互式 CLI 引导，安全配置 Provider 凭据，不会回显密钥。
- **Web GUI Settings** — 启动 daemon 后打开 <http://localhost:7878>，
  通过 Settings 页面配置 Provider。

Holon 支持 Anthropic、OpenAI、DeepSeek、OpenRouter、Qwen、GLM、Xiaomi、Kimi、
MiniMax 等常见 Provider。高级配置（credential profile、自定义 Provider、
Codex 订阅等）请看
[Configuration Reference](docs/website/reference/configuration.md) 和
[Supported Models](docs/website/reference/models.md)。

## 核心概念

助手会记录正在推进的工作，可以等待结果、事件或你的输入，再继续执行。WorkItem 记录目标与进展，让工作能够跨多轮对话持续推进。

Holon 把 Agent 工作拆成几个明确的运行时对象：

- **Agent** — 长期存在的本地身份，拥有自己的队列、状态和工作现场。
- **WorkItem** — 可持续推进的目标，包含计划、进度、阻塞、等待条件和完成报告。
- **Task** — 可监督的异步执行（命令、后台任务或子 Agent）。
- **WaitFor / wake** — 显式声明等待任务结果、外部事件或操作者输入，条件满足时恢复。
- **Workspace / worktree** — 在本地仓库中执行，把编码任务隔离到托管 worktree。
- **Origin / brief** — 保留输入来源和信任信息，把执行痕迹与操作者可见交付分开。

更详细的概念说明请看 [Concepts](docs/website/concepts/)。

## 状态与兼容性

Holon 正在积极开发中。当前推荐版本为
[`v0.62.0`](https://github.com/holon-run/holon/releases/tag/v0.62.0)。

当前项目重心仍是 Rust 运行时：agent 生命周期、队列、WaitFor/wake、task、WorkItem、
信任边界、本地 workspace 和结构化交付。

## 文档

- [Website docs](https://holon.run) — 安装、入门、概念、指南和参考
- [Documentation layers](docs/website/maintainers/documentation-layers.md)
- [Architecture overview](docs/architecture-overview.md)
- [RFCs](docs/rfcs/README.md)
- [Implementation decisions](docs/implementation-decisions/README.md)
- [Release process](docs/release.md)

## 从源码构建

Rust 二进制在编译时通过 `rust-embed` 嵌入 Web GUI 资源。先构建前端再编译二进制：

构建 Rust 二进制需要 Rust 1.85 或更高版本。WebFetch 的浏览器 TLS 指纹支持使用
Apache-2.0 许可的 `wreq` 和 `wreq-util`，它们会从源码构建 BoringSSL，因此构建环境
需要安装 CMake、Perl 和 Clang/libclang。

```bash
make all
holon --help
```

或分步：

```bash
make web    # 构建 Web GUI（需要 Node.js）
make build  # 构建 Rust 二进制
```

运行检查：

```bash
make ci
```

完整目标列表见 `make help`。

运行基准测试：

```bash
cd benchmark
npm install
npm test
```

## 社区

- [GitHub Discussions](https://github.com/holon-run/holon/discussions)
- [GitHub Issues](https://github.com/holon-run/holon/issues)

## 许可证

本项目采用 [Apache-2.0](LICENSE) 许可证。
