---
title: 创建你的第一个 Agent
summary: 安装 Holon、配置模型，并从具名 Agent 获得经核实的交付结果。
order: 20
aliases:
  - /zh-CN/guides/quick-examples
  - /zh-CN/guides/quick-examples.md
---

<a id="run-your-first-holon-task"></a>

<a id="create-your-first-agent"></a>

# 创建你的第一个 Agent

本教程带你完整跑通从零开始的配置流程，并最终由一个具名 Agent 回答一个简单请求。在发送请求前先配置模型，随后无论在终端还是浏览器中都可以与同一个 Agent 交互。

<a id="prerequisites"></a>

## 前置条件

你需要一个终端环境以及对受支持模型提供商的访问权限。如果使用本地模型提供商，必须确保其模型服务已正常运行且网络可达。第一次执行无需准备模板、项目工作区或外部事件集成。

<a id="step-1-install-holon"></a>

## 步骤 1：安装 Holon

<a id="option-a-homebrew-recommended"></a>

### 方式 A：Homebrew 安装（推荐）

```bash
brew tap holon-run/tap
brew install holon
```

<a id="option-b-one-command-installer"></a>

### 方式 B：一键安装脚本（`install.sh`）

```bash
curl -fsSL https://get.holon.run/install.sh | sh
```

支持 Linux amd64 与 macOS（Intel 与 Apple Silicon，也可从 `https://github.com/holon-run/holon/releases/latest/download/install.sh` 直接获取同一脚本）。脚本会下载最新稳定版压缩包、校验 SHA-256，并在无需 `sudo` 的情况下将 `holon` 安装到 `~/.local/bin`。如需更改安装目录，可传入 `--prefix <dir>` 或设置 `HOLON_INSTALL_DIR`；设置 `HOLON_DOWNLOAD_BASE` 可指向镜像地址；传入 `--version vX.Y.Z` 可固定版本。在未安装 Homebrew cask 的 macOS 上，交互式运行还会询问是否顺带安装 `Holon.app`（可通过 `--yes` 或 `--no-app` 控制）。

<a id="option-c-npm"></a>

### 方式 C：npm 安装（`@holon-run/holon`）

需要 Node.js 18 或更高版本：

```bash
npm i -g @holon-run/holon
```

npm 通过 `optionalDependencies` 选择对应的平台二进制包（`@holon-run/holon-darwin-arm64`、`@holon-run/holon-darwin-x64` 或 `@holon-run/holon-linux-x64-gnu`），安装阶段不执行脚本也不额外下载文件。Linux 需要 glibc 2.35 或更高版本；暂不支持 musl（Alpine）、Linux arm64 与 Windows。

<a id="option-d-direct-binary-download"></a>

### 方式 D：直接下载二进制

从 [GitHub Releases](https://github.com/holon-run/holon/releases/latest) 下载适用于 Linux amd64、macOS amd64 或 macOS arm64 的二进制文件，按需添加执行权限后放入系统的 `PATH` 路径中。macOS 13 及以上用户也可在同一发布页下载 `Holon-<version>.dmg`。菜单栏应用与 CLI 共用同一个守护进程，并可将内置 CLI 安装到 `~/.local/bin`，不会覆盖已有安装。

<a id="option-e-build-from-source"></a>

### 方式 E：源码编译

如果你打算对 Holon 自身进行开发，请遵循[本地编译工作流程](../maintainers/local-runtime.md)。

<a id="verify-the-install"></a>

### 验证安装

```bash
holon --help
```

若提示找不到命令，请在继续前检查并修正你的 `PATH` 环境变量。

<a id="update-channels"></a>

### 更新渠道

不同安装方式各自通过对应渠道更新，互不覆盖：

- **Homebrew 与 npm**：通过同一包管理器升级（`brew upgrade holon` 或 `npm i -g @holon-run/holon@latest`）。
- **`install.sh`**：重新运行脚本即可更新到最新稳定版，或传入 `--version vX.Y.Z` 固定版本。
- **`Holon.app`（macOS）**：通过 Sparkle 跟踪稳定版自更新，运行时自带在 `Contents/Resources/bin/holon`。CLI 升级不会改动应用包内的二进制，因此应用与 CLI 显示的版本号可能不同，但两者连接的仍是同一个守护进程。

**升级大型运行时数据库：** 如果一次升级改变了运行时数据库的 schema，新版本首次启动会在守护进程开始处理请求之前，执行 schema 迁移及一次性历史 input evidence（messages、turns、tool executions、briefs、transcripts 和 execution-protocol records）回填；无法证明的证据会标记为 degraded，而不是中止升级。每个迁移步骤完成后即提交：某一步被中断时，只有该步骤会回滚并在下次启动时重试，此前已完成的步骤保持已应用状态。在发布测试中，基于 97 GB 冻结快照、从 schema v124 迁移到 v136 时，整条迁移链耗时 10 小时 25 分，从 `serve` 启动到服务就绪耗时 14 小时 17 分；其中 v133 单个迁移耗时 3 小时 41 分（reclaim 扫描与应用约 3 小时 27 分，commit 约 14 分钟）。请按这一量级预留维护窗口：迁移完成前守护进程不会处理请求，实际耗时会随数据库大小、起始 schema 与磁盘吞吐变化。

- **升级前准备：** 停止守护进程，把 `$HOLON_HOME`（默认 `~/.holon`）复制到其他位置；至少复制运行时数据库（默认 `state/runtime.sqlite`）及其 `-wal`/`-shm` sidecar 文件。确认磁盘有足够空间同时容纳该副本和自动升级前备份，并保留旧版二进制或记下如何重装上一版本。新版二进制在修改已有 schema 之前，会在数据库旁生成经过校验的备份 `state/runtime.sqlite.schema-upgrade.<timestamp>.bak`，并保留最新 3 份。该备份与数据库同盘，不能替代你自己的副本。
- **检查与迁移：** 在守护进程停止时，启动新版本前请先运行 `holon daemon validate-startup`。它会以只读方式打开现有运行时数据库，检查新二进制能否启动，并在需要 schema 迁移时以退出码 `22` 退出。如果希望在维护窗口内完成升级而非等到首次启动时执行，可在守护进程停止时运行 `holon daemon validate-startup --migrate`；它会先应用待处理的迁移与回填，完成后即可启动守护进程。其他离线 CLI 查询命令不会隐式迁移已有 schema，而是直接失败并给出升级提示。
- **观察进度：** `holon daemon logs` 会记录每个迁移的开始与结束。耗时的 v133 迁移还会在进入每个阶段时记录日志（`reclaim`、`reclaim_identities`、`current_scan`、`current_apply`、`cold_scan`、`cold_apply`、`cold_check_index`、`cold_create_index`、`drop_view`、`drop_table`、`register`、`commit`），并带上当前处理的表、索引、agent 或 family，以及自迁移开始以来的耗时。处理记录行的阶段完成时还会输出一行 `finished v133 phase`，包含 `processed_candidates` 与 `reclaimed_rows`；心跳行约每 30 秒重复一次当前阶段。两者都不会估算完成百分比或剩余时间。在这一量级下，单个阶段耗时数小时属于正常情况，请不要中断。
- **回滚：** 停止守护进程，恢复升级前备份，运行旧版二进制。旧版二进制无法打开 schema 比它支持版本更新的数据库，只替换二进制不算回滚。

<a id="step-5-configure-models"></a>
<a id="recommended-quick-setup-with-holon-onboard"></a>
<a id="7-set-up-api-credentials"></a>

<a id="step-2-configure-a-model"></a>

## 步骤 2：配置模型

```bash
holon onboard
holon config doctor
```

交互式向导会引导你选择模型提供商、配置凭据并选定模型。如果你在提示过程中需要指导，请参考[引导配置指南](onboarding.md)。在继续之前解决所有凭据缺失或模型不可用的报错；切勿在 Agent 对话中直接粘贴敏感密钥。

<a id="step-2-start-the-holon-runtime"></a>
<a id="option-b-daemon-mode-recommended-for-agents"></a>
<a id="4-run-as-a-background-daemon"></a>

<a id="step-3-start-the-runtime"></a>

## 步骤 3：启动运行时

```bash
holon daemon start
holon daemon status
```

<a id="verify-the-daemon-is-running"></a>

### 验证守护进程是否正常运行

检查状态命令是否报告守护进程处于运行中。守护进程负责托管 Agent 及其工作状态，支持各类客户端随时连接与断开。

<a id="step-4-create-an-agent"></a>
<a id="2-create-an-agent"></a>

<a id="step-4-create-a-named-agent"></a>

## 步骤 4：创建具名 Agent

选择一个未被使用的 ID；本示例使用 `first-helper`：

```bash
holon agent create first-helper
holon agent list
holon run --agent first-helper "用三句话解释 Rust 的所有权机制。不要修改任何文件。"
```

确认列表中包含 `first-helper`，且请求输出了有效解答。Agent 出现在列表中仅代表创建成功，不代表模型一定能正常应答；这句简短的请求同时对这两者进行了验证。如果报错，请检查错误提示并再次运行 `holon config doctor`。

<a id="the-default-agent"></a>

### 默认 Agent

全新的运行时也内置提供了 `main` Agent。你可以直接使用它，而无需专门创建具名 Agent。不过，具名 Agent 有助于将持续的独立职责与其他日常交互分离开来；详见 [Agent、角色与指引](../concepts/agents.md)。

<a id="create-a-named-agent"></a>
<a id="list-agents"></a>
<a id="step-3-connect-with-the-tui"></a>
<a id="5-use-the-terminal-ui-tui"></a>

<a id="step-5-continue-in-a-client"></a>

## 步骤 5：在客户端中继续交互

<a id="start-the-tui"></a>

### 启动终端 UI（TUI）

```bash
holon tui
```

<a id="tui-basics"></a>

### TUI 基础操作

在发送后续请求前，先选择 `first-helper`。输入 `/` 可打开命令菜单，输入 `/help` 可查看当前快捷键。有关界面导航和命令用法，请参阅 [TUI 参考](../reference/tui.md)。

<a id="basic-navigation"></a>
<a id="switch-agents-in-the-tui"></a>

你也可以使用 [Web GUI](../guides/use-web-gui.md)。无论使用哪种客户端，先确认当前选中的 Agent ID，以确保后续交互递送给同一个 Agent。

<a id="option-a-cli-mode-quick-start"></a>
<a id="1-one-shot-question"></a>

<a id="run-a-one-shot-question-instead"></a>

## 改为单次执行问答

对于不需要持久守护进程会话的有界请求，可以直接单次运行：

```bash
holon run "用三句话解释 Rust 的所有权机制"
```

单次运行可能包含多轮模型与工具交互才能最终退出。请不要将其用作需要等待 CI 或后续人工决策的跟踪手段；长生命周期工作请参阅[运行长生命周期任务](../guides/run-long-lived-task.md)。

<a id="stop-the-daemon"></a>

### 停止守护进程

所有工作结束后，可以通过 `holon daemon stop` 停止本地守护进程。不要单纯为了关闭某个客户端窗口而停止守护进程，因为其他 Agent 可能仍在后台推进任务。

<a id="next-steps"></a>

## 下一步

试试下面的协作练习，或[选择其他任务](./README.md#收到第一个-agent-的回复后)，按表中的方法验证结果。

### 让两个 Agent 合写一条 FAQ

把下面两条示例反馈发给第一个 Agent：

> 「任务还在跑，我能关掉网页吗？」「关掉服务器以后，Agent 还会继续工作吗？」请归纳大家都关心的问题，说明这两种情况有什么不同。

[创建第二个 Agent](../guides/create-agent.md)，让它负责写 FAQ。把两条原文和第一个 Agent 的分析一起贴到新对话中，再告诉它：

> 请写一条 FAQ。运行时部署在服务器上，关掉网页不影响它运行，关闭服务器则会让它停止。只写草稿，不要发布。

对照原文，看看草稿有没有讲清楚关网页和关服务器的区别，再决定是否采用。

如果经常整理反馈，可以[给两个 Agent 设定长期职责](../guides/organize-agent-skills-and-roles.md)。如果只想临时找人校对一次，可以[委派给子 Agent](../guides/delegate-work.md)。

### 和同事共用一个 Agent

如果多个人要给同一个 Agent 交办任务，可以[配置共享服务器和团队登录](../guides/share-with-your-team.md)。一个人管理多个 Agent 可以跳过这一步。

### 更多配置

<a id="use-a-template"></a>
- [使用模板创建 Agent](../guides/create-agent.md) 介绍在创建新 Agent 之前如何查找与准备角色模板。

<a id="3-switch-models"></a>
<a id="manual-setup-alternative"></a>
<a id="configuration-layers"></a>
<a id="set-provider-credentials"></a>
<a id="option-a-environment-variables-quick-start"></a>
<a id="option-b-credential-store-recommended-for-persistent-config"></a>
<a id="set-the-default-model"></a>
<a id="agent-level-model-override"></a>
<a id="verify-model-configuration"></a>
<a id="8-inspect-configuration"></a>
- [配置模型](../guides/configure-models.md) 涵盖手动配置凭据、按 Agent 指定模型、回退链机制以及配置诊断。

<a id="remote-tui-optional"></a>
- [在另一台电脑上用 CLI 连接](../guides/use-remote-cli.md)，或[从其他 Agent 调用 Holon](../guides/call-holon-from-agents.md)。
- [连接远程运行时](../guides/connect-remote-runtime.md) 介绍访问模式、身份认证以及远程客户端连接。

<a id="6-start-the-http-server"></a>
- [通过 HTTP 自动化 Holon](../guides/automate-over-http.md) 涵盖通过 API 提交工作与追踪进度。

<a id="9-run-a-multi-turn-task"></a>
<a id="10-create-an-agent-with-a-custom-workspace"></a>
- [在项目工作区或 worktree 中工作](../guides/work-with-workspaces.md) 介绍项目绑定与改动隔离。[运行长生命周期任务](../guides/run-long-lived-task.md) 介绍需要持久化进度与等待的目标管理。

<a id="see-also"></a>

<a id="troubleshooting"></a>

## 故障排查

<a id="daemon-wont-start"></a>

### 守护进程无法启动

执行 `holon daemon status` 与 `holon daemon logs` 检查日志。根据报告的启动报错进行针对性排查，不要随意删除运行时数据或反复重复启动。

<a id="tui-cant-connect"></a>

### TUI 无法连接

确认守护进程正在目标主机上正常运行。对于远程连接，请遵循前述远程指南进行配置，不要假设本地套接字可以跨机器通信。

<a id="model-errors"></a>

### 模型报错

运行 `holon config doctor` 检查模型与凭据状态。可结合前述模型配置指南进行核对。如果请求已被受理但执行报错或停滞不前，请参阅[排查 Holon 任务问题](../guides/troubleshooting.md)。
