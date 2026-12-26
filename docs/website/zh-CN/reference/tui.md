---
title: TUI
summary: 终端 UI 参考：斜杠命令、快捷键、面板和连接控制。
order: 36
---

# TUI

Holon 的终端 UI（`holon tui`）是日常工作的主要交互界面。它运行在你的终端里，支持 Agent 切换、模型选择、事件查看和远程 daemon 连接。

## 启动 TUI

```bash
holon tui
```

为本次会话指定准确的 public Agent ID，本地与远端均支持：

```bash
holon tui --agent worker
holon tui --connect https://your-server:8787 --token-profile my-profile --agent worker
```

`--agent` 优先于记忆和默认选择；进入 raw mode 或备用屏幕之前先检查 public
roster 与 compact status。目标不可用或无权访问时明确失败，不静默切换到其他
Agent。查看未加载或已停止的 public Agent 不会启动它。首次状态 bootstrap 成功后，
启动约束解除，允许正常手动切换和运行期 fallback。整个显式会话（包括之后手动切换）
都不会更新共享的上次选择；不带此参数时，原有记忆行为不变。

禁用备用屏幕启动（终端渲染异常时有用）：

```bash
holon tui --no-alt-screen
```

用已保存的连接配置文件或直接参数连接远程 Holon daemon：

```bash
holon --profile lab tui
holon tui --connect https://your-server:8787 --token "your-token"
holon tui --connect https://your-server:8787 --token-file ~/.holon/token
holon tui --connect https://your-server:8787 --token-profile my-profile
```

| 选项 | 说明 |
|--------|-------------|
| `--profile <NAME>` | 根级标志（置于 `tui` 之前），从 `$HOLON_HOME/profiles.toml` 或 `local` 选择配置文件 |
| `--agent <AGENT_ID>` | 选择准确的 public Agent ID；本次会话所有选择变更均不写入共享记忆 |
| `--no-alt-screen` | 禁用备用屏幕缓冲区 |
| `--connect <URL>` | 直连远程 daemon（与 `--profile` 互斥） |
| `--token <TOKEN>` | 直连远程的 Bearer token |
| `--token-file <FILE>` | 从文件读取直连 token |
| `--token-profile <PROFILE>` | 使用已保存的 token profile 直连 |

## 基本导航

TUI 用键盘操作。在底部的提示词区域输入消息，按 `Enter` 发送。用 `Shift+Enter` 插入换行而不发送。

按键绑定：

| 按键 | 操作 |
|-----|--------|
| `Enter` | 发送消息 |
| `Shift+Enter` | 插入换行 |
| `↑` / `↓` | 浏览输入历史 |
| `Esc` | 关闭浮层或斜杠菜单 |
| `Ctrl+C` | 退出 |
| `/` | 打开斜杠命令菜单 |

## 斜杠命令

在提示词区域输入 `/` 打开斜杠命令菜单。用 `↑`/`↓` 选择，`Enter` 确认。按 `Esc` 关闭。

### Agent 命令

| 命令 | 说明 |
|---------|-------------|
| `/agents` | 打开 Agent 选择浮层 |
| `/templates` | 打开 Agent 模板目录浮层 |
| `/agent switch <id>` | 切换到其他 Agent |
| `/agent create <name>` | 创建新 Agent |
| `/agent start [id]` | 启动 Agent |
| `/agent stop [id]` | 停止 Agent |
| `/agent delete [id]` | 删除 Agent（可加 `--cascade-supervised-children`，兼容别名 `--cascade-private-children`） |
| `/model` | 为选中的 Agent 打开模型选择器 |
| `/state` | 打开 Agent 状态浮层 |
| `/abort` | 中止当前 Agent 运行 |

### 导航命令

| 命令 | 说明 |
|---------|-------------|
| `/help` | 显示斜杠命令帮助 |
| `/events` | 打开原始事件浮层 |
| `/transcript` | 打开对话记录浮层 |

### 运行时命令

| 命令 | 说明 |
|---------|-------------|
| `/tasks` | 打开任务浮层 |
| `/refresh` | 刷新选中的 Agent |
| `/clear-status` | 清除本地状态行 |
| `/onboard` | 通过 daemon 配置运行时默认模型 |
| `/vim` | 切换 vim 输入模式 |

### Skills 命令

在 TUI 中管理 skill：

| 命令 | 说明 |
|---------|-------------|
| `/skills` | 显示选中 Agent 已启用的 skill |
| `/skill-catalog` | 浏览 Skill Library 目录 |
| `/skill-add <source>` | 向库中添加 skill |
| `/skill-remove <name>` | 从库中移除 skill |
| `/skill-enable <name>` | 为 Agent 启用已知 skill |
| `/skill-disable <name>` | 为 Agent 禁用 skill |

> `/skill-install` 和 `/skill-uninstall` 不再是主要的斜杠命令。添加并
> 激活 skill 用 `/skill-add` 和 `/skill-enable`，移除并停用用
> `/skill-remove` 和 `/skill-disable`。

### 调试命令

| 命令 | 说明 |
|---------|-------------|
| `/debug-prompt` | 打开调试提示词对话框 |

## 事件日志

用 `/events` 打开原始事件日志浮层。它展示流经系统的底层运行时事件（Agent 消息、任务生命周期、控制平面操作）。浮层支持翻页浏览事件历史。

## 模型选择

用 `/model` 打开模型选择浮层。它列出可用模型，让你不离开 TUI 就能切换选中 Agent 的模型。模型变更在下次 Agent 运行时生效。

模型选择器会遵循你配置的提供商。用这些命令管理：

```bash
holon config providers list
holon config model-providers list
holon config models list
```

## 对话与详情

对话页按 turn 展示输入、执行详情与 Brief。执行中只有一个 Working 标题，
工具下方默认显示有界参数和结果详情。执行结束立即停止 Working，但先保留静态详情；
Brief 正文可读后才一次折叠，Brief 保留在折叠区外。提前到达的 Brief 不折叠仍在执行的 turn。
没有 Brief 的 turn 显示明确结果状态，不伪造回复；读取失败会独立重试。

按 `Ctrl+O`，再按 `D` 打开 turn/工具/任务结果详情。用 `↑`/`↓` 选择 turn，
`Enter` 展开、折叠或重试，`PgUp`/`PgDn` 滚动详情。手动展开不会被自动折叠覆盖。
历史详情按需加载，不重放所有历史事件。任务结果卡区分任务状态与“排队等待消费”，
并保留原始子 agent 回复入口。

阅读历史时，新活动、结果加载和折叠不会抢回贴底；`Ctrl+End` 恢复跟随。
窄屏底栏使用明确省略号，完整工作区和模型信息可在 `Ctrl+O S` 查看。
对话页不再使用 `/display` 或全局详细级别；原始事件仍通过 `/events` 单独查看。

## 远程连接

当 Holon 作为 daemon 运行在远程机器上时，用已保存的连接配置文件（见
[连接到远程 Holon 运行时](/zh-CN/guides/connect-remote-runtime.md#连接配置文件connection-profiles)）
或直接 `--connect` 参数连接：

```bash
holon daemon start --access tunnel   # 在远程机器上
holon --profile lab tui
# 或直接连接：
holon tui --connect https://your-server:8787 --token "your-token"
```

daemon 必须以接受远程连接的访问模式启动（`tunnel`、`lan` 或 `tailnet`）。本地 TUI 连接用 `--access local`。

绑定配置文件的 TUI 会话会隔离自身状态，并在认证失败时停止：

- **标志互斥：** 根级 `--profile <NAME>`（包括 `--profile local`）与
  `--connect`、`--token`、`--token-file`、`--token-profile` 互斥。
- **隔离的选择状态：** 记忆的 Agent 选择按 `(profile, origin)` 分开存储，
  不会与本地状态、直接 `--connect` 状态或指向同一 origin 的其他配置文件
  相互干扰。
- **会话吊销与认证错误：** 遇到 `401`/`403` 认证失败或本地会话被吊销
  （例如执行 `holon --profile <NAME> logout` 之后），TUI 立即停止活跃流
  与后台轮询，不会自动重连、打开浏览器、切换身份或回退到本地。瞬时的
  存储竞争（如 `503 runtime_db_busy`）仍可重试。

## Agent 模板

TUI 支持直接在终端里浏览、安装模板并从模板创建 Agent，常见的模板工作流不必再切到 Web GUI 或 CLI。

- **浏览模板** —— 运行 `/templates` 打开模板目录浮层。用 `↑`/`↓` 浏览已安装的模板，按 `Enter` 选中一个模板来创建 Agent。
- **从 URL 安装** —— 在模板浮层里按 `g` 输入 GitHub 模板 URL，将其安装到用户全局模板库。
- **移除** —— 按 `r` 移除选中的模板。
- **同步** —— 按 `s` 从配置的远程来源同步模板。
- **不用模板创建** —— 按 `n` 跳过模板选择，用默认配置创建 Agent。

## 浮层快捷键前缀

所有浮层快捷键现在都用统一的 `Ctrl+O` 前缀，取代了以前的单键绑定。这能避免正常打字时误开浮层。

按 `Ctrl+O` 后，状态行会显示简短提示。按对应按键打开相应浮层：

| 按键 | 浮层 |
|-----|---------|
| `H` | 帮助 |
| `A` | Agent 选择器 |
| `T` | 任务 |
| `D` | turn/工具详情与任务结果 |
| `S` | Agent 状态 |
| `C` | 对话记录 |
| `E` | 事件日志 |
| `M` | 模型选择器 |
| `K` | 选中 Agent 的 skill |

按 `Esc` 取消前缀，继续输入。

## 旧显示偏好

旧版保存在 `~/.holon/state/tui/` 的显示模式不再使用。详情可见性由 turn 生命周期
和本次会话的手动展开控制，而不是保存的全局显示级别。

## 故障排查

常见 TUI 问题（包括显示乱码和 daemon 连接问题）见[故障排查指南](/zh-CN/guides/troubleshooting#tui-issues)。
