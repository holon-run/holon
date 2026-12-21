---
title: 工具
summary: 当前面向模型的工具家族、权限边界、输入/结果契约和已废弃接口。
order: 60
---

# 工具

本页定义 Holon 面向模型的工具接口的当前契约：工具家族、权限分类、
schema/分发对齐，以及结果信封约定。

内置面向模型工具的机器可读清单是
[`model-tool-schema-inventory.json`](/reference/model-tool-schema-inventory.json)；
它的版本策略和刷新流程记录在
[模型工具 schema 清册参考](/zh-CN/reference/model-tool-schema-inventory.md)。

> **Last verified:** 2026-05-27 against `crates/holon-runtime/src/types.rs`
> `ToolCapabilityFamily`, `crates/holon-tools/src/tool/tools/mod.rs` `builtin_tool_definitions()`,
> `crates/holon-tools/src/tool/spec.rs`, `crates/holon-runtime/src/tool/dispatch.rs`.

## 源 RFC

- [工具接口分层](https://github.com/holon-run/holon/blob/main/docs/rfcs/tool-surface-layering.md)
- [工具契约一致性](https://github.com/holon-run/holon/blob/main/docs/rfcs/tool-contract-consistency.md)
- [工具结果信封](https://github.com/holon-run/holon/blob/main/docs/rfcs/tool-result-envelope.md)
- [任务接口收窄](https://github.com/holon-run/holon/blob/main/docs/rfcs/task-surface-narrowing.md)
- [命令工具家族](https://github.com/holon-run/holon/blob/main/docs/rfcs/command-tool-family.md)
- [Apply Patch 统一 Diff 契约](https://github.com/holon-run/holon/blob/main/docs/rfcs/apply-patch-unified-diff-contract.md)
- [Exec Command Batch](https://github.com/holon-run/holon/blob/main/docs/rfcs/exec-command-batch.md)

## 工具家族（`ToolCapabilityFamily`）

工具按能力家族分组，用于权限门控：

| 家族 | 工具 | 权限 |
|--------|-------|-----------|
| `CoreAgent` | `WaitFor`、`GetAgent`、`SendAgentMessage`、`Enqueue`、`CreateTimer`、`ListTimers`、`GetTimer`、`CancelTimer`、`ListTasks`、`TaskStatus`、`TaskInput`、`TaskStop`、工作项工具、`MemorySearch`、`MemoryGet` | 所有 Agent profile |
| `LocalEnvironment` | `ExecCommand`、`ExecCommandBatch`、`ApplyPatch`、`ViewImage`、`GenerateImage`、`GetWorkspaceState`、`SwitchWorkspace`、`CreateWorktree` | 所有 profile |
| `AuthorityExpanding` | `AttachWorkspace`、`DetachWorkspace`、`RemoveWorktree` | 公有具名 Agent |
| `Web` | `WebFetch`、`WebSearch`、`XSearch` | 所有 profile |
| `AgentCreation` | `CreateAgent`、`InvokeAgent`、`DeleteAgent`、`ListSubagents` | 公有具名 Agent |
| `ExternalTrigger` | _（无面向模型工具；用于 Event Inbox Webhook 与旧触发器路由的能力门控）_ | 所有 profile |

操作者通知记录、投递回调和 UI 渲染仍是运行时拥有的能力。它们不属于面向模型的
工具清单；`NotifyOperator` 有意不出现在内置工具注册表和机器可读 schema 清单中。
旧版 `CreateExternalTrigger` 与 `CancelExternalTrigger` 工具已退役，统一改由
Event Inbox Webhook（`holon inbox webhook`）与 MCP 事件订阅（`holon inbox sub`）管理。

### 启用 shell 时的工具面

当 Agent profile 允许 shell 访问（`ToolCapabilityFamily::LocalEnvironment`）时，模型可见的
工具面会省略 22 个由 CLI 支撑的管理工具，改用等价的 `holon` CLI 命令：

| 领域 | 隐藏的工具 | 等价的 `holon` CLI 命令 |
|--------|--------------|---------------------------------|
| 定时器 | `CreateTimer`、`ListTimers`、`GetTimer`、`EditTimerContent`、`CancelTimer` | `holon timer create`、`list`、`get`、`edit`、`cancel` |
| 工作区与工作树 | `GetWorkspaceState`、`AttachWorkspace`、`DetachWorkspace`、`SwitchWorkspace`、`CreateWorktree`、`RemoveWorktree` | `holon workspace status`、`attach`、`detach`、`switch`；`holon workspace worktree create`、`remove` |
| Agent 检查与身份 | `GetAgent`、`ListSubagents`、`CreateAgent`、`DeleteAgent` | `holon agent get`、`list --parent self`、`create`、`delete` |
| 任务与自我后续输入 | `ListTasks`、`TaskStatus`、`TaskInput`、`TaskStop`、`Enqueue` | `holon task list`、`status`、`input`、`stop`；`holon agent enqueue` |
| WorkItem（只读） | `ListWorkItems`、`GetWorkItem` | `holon work-item list`、`get` |

没有 shell 访问的 profile 会保留其能力策略允许的原生工具。这 22 个工具仍在运行时中注册并
可执行，以保持重放兼容；分发时仍会执行 Agent 的能力策略。

## 完整工具列表

### 工作项平面

| 工具 | 用途 |
|------|---------|
| `CreateWorkItem` | 创建一个新的 open 工作项 |
| `UpdateWorkItem` | 修改 objective、plan_status、todo_list |
| `PickWorkItem` | 设置当前焦点 |
| `GetWorkItem` | 读取单个工作项，带计划预览 |
| `ListWorkItems` | 按过滤器查询 |
| `CompleteWorkItem` | 按 ID 完成一个自己拥有的目标；把同轮次的 assistant 文本提升为其规范完成报告 |
| `WaitFor` | 记录任务、外部或操作者等待状态并让出 |

### 任务控制平面

| 工具 | 用途 |
|------|---------|
| `ExecCommand` | 启动 shell 命令 |
| `ExecCommandBatch` | 运行有界的顺序命令批次 |
| `ListTasks` | 紧凑的活跃任务摘要，输出有界 |
| `TaskStatus` | 单任务生命周期快照 |
| `TaskInput` | 向交互式任务发送输入 |
| `TaskStop` | 停止正在运行的任务 |

原模型工具 `TaskOutput` 和 CLI `holon task output` 已退役，包括其
`block`/`timeout_ms` 轮内短等。用 `TaskStatus` 查生命周期，从运行时确认的命令
文件路径有界读取输出，用有界的 `holon tail --agent <id> --include-progress`
观测 Agent 进度。tail 不消费结果、不唤醒生产者、不保证任务独占输出；EOF 不等于
完成。任务完成与重入用 `WaitFor(wake=task_result, resource=<task_id>, delivery=...)`。
底层 HTTP 输出路由和运行时 result/capture 服务保留，见[任务](tasks.md)。

### Agent 平面

| 工具 | 用途 |
|------|---------|
| `GetAgent` | 读取单个 Agent 的轻量状态 |
| `ListSubagents` | 分页列举直接监督的子 Agent、轻量状态与 task 引用；清理诊断按需展开 |
| `WaitFor` | 记录显式等待状态后发出轮次结束信号 |
| `Enqueue` | 安排自我后续消息 |
| `CreateAgent` | 创建一个长期、可寻址的 Agent |
| `SendAgentMessage` | 向获授权 Agent 持久发送异步消息 |
| `InvokeAgent` | 向常驻 Agent 发送并等待消息，或创建返回结果的受监督子 Agent |

### 定时器平面

| 工具 | 用途 |
|------|---------|
| `CreateTimer` | 创建一个独立或重复的定时器 |
| `ListTimers` | 列出该 Agent 最近的定时器 |
| `GetTimer` | 按 id 读取一个定时器 |
| `CancelTimer` | 取消一个活跃定时器 |

### 模型路由与查询

模型与提供商目录查询（`ListModelProviders`、`ListProviderModels`）以及网络提供商列举（`ListWebSearchProviders`、`ListWebFetchProviders`）仅保留用于兼容性分发与重放，不再默认暴露在面向模型的 `tools[]` 中；常规模型轮次在显式路由覆盖失败时直接从结构化 `ToolError` 的 `details` 获取候选路由，在具备命令行权限时也可通过 `holon config providers list`、`holon config model-providers list`、`holon config models list` 与 `holon config web-providers` 查询。

### 图像平面

| 工具 | 用途 |
|------|---------|
| `GenerateImage` | 根据文本提示生成一张图像 |
| `ViewImage` | 校验本地图像并记录其元数据 |

### 工作区平面

| 工具 | 用途 |
|------|---------|
| `GetWorkspaceState` | 读取绑定、活跃投影、worktree 和占用情况 |
| `AttachWorkspace` | 附加工作区绑定但不切换 |
| `DetachWorkspace` | 解除绑定；活跃目标回退到 agent home |
| `SwitchWorkspace` | 激活已有的工作区或 execution root |
| `CreateWorktree` | 创建或安全复用链接的 worktree |
| `RemoveWorktree` | 安全移除已注册的干净 worktree |
| `ApplyPatch` | 对文件应用统一 diff 补丁 |

### 记忆平面

| 工具 | 用途 |
|------|---------|
| `MemorySearch` | 搜索 Agent 记忆来源 |
| `MemoryGet` | 按 source_ref 获取精确记忆内容 |

### Web 平面

| 工具 | 用途 |
|------|---------|
| `WebFetch` | 抓取 HTTP/HTTPS URL |
| `WebSearch` | 网络搜索 |
| `XSearch` | 搜索公开的 X 帖子 |

## 工具定义契约

每个工具由一个 `BuiltinToolDefinition` 定义：

```text
BuiltinToolDefinition {
    family: ToolCapabilityFamily,
    spec: ToolSpec { name, description, input_schema, freeform_grammar },
}
```

**关键契约：**

- 工具 schema 必须与用于解析参数的运行时类型一致。
- 工具参数结构体强制启用 `serde(deny_unknown_fields)`。
- `ToolSpec` 中的 `description` 字段是模型可见的指引文本。
- 提示层级的工具指引（在 AGENTS.md 或系统提示中）不得与工具自身的描述冲突。

## 输入与结果分离

Holon 严格区分工具的**启动输入**与**结果元数据**：

- 启动输入：`cmd`、`workdir`、`shell`、`login`、`tty`、`duplicate_policy`、
  `accepts_input`、`yield_time_ms`、`max_output_tokens`。
- 结果元数据（在启动输入中无效）：`status`、`task_handle`、`disposition`、
  `exit_status`、`output_preview`。

**关键契约：**

- 把结果字段当作启动输入传入是错误。
- 模型不得混淆两个接口。提示指引通过有效/无效启动示例明确记录这一区别。

## 结果信封

工具执行返回一个 `ToolResult`，可序列化为 JSON，或渲染为人类可读回执：

- **规范结果：** 结构化 JSON，包含 `content`（text/tool_use 块数组）和可选的
  `artifacts`。
- **人类可读回执：** 展示给模型的渲染文本；可以省略内部字段，但必须保留语义上
  重要的内容。

`ExecCommand` 结果带有额外字段：`disposition`、`exit_status`、
`initial_output_preview`，以及 `task_handle`（在提升为 `command_task` 时）。对于已完成的
命令，最多 1,024 字符的 stdout 与 stderr 流内联保留在 `stdout_preview` 与
`stderr_preview`；更大的流会把采集到的原始 UTF-8 输出写入
`tool-artifacts/exec-command-{stdout|stderr}-<uuid>.log`。当前轮次的模型视图根据内存采集
在输出 token 预算（默认 2,500 token）内渲染，采用随退出码调整的头/尾切分（退出状态 `0`
为 70/30，非零为 25/75），并按完整行边界对齐，带有 `lines A-B of Total` 标题（超长单行
回退为部分行字符区间）。当输出超出保留预算时，模型视图回退为头部预览，并附精确总计与
artifact 指针。持久化信封会把溢出的预览字段裁剪到 512 字符，并记录总行数与字符数
（`stdout_total_lines`、`stdout_total_chars`、`stderr_total_lines`、
`stderr_total_chars`）。

## WaitFor 交付模式与等待所有权

`WaitFor` 记录显式等待状态并让出当前轮次。每次调用必须显式指定交付模式：

- **`delivery=final`**：当前轮次在进入等待前必须发布非空的面向操作者最终简报。运行时提交等待条件并等待模型生成最终文本，模型在该轮只能回复最终文本，不能再调用工具。
- **`delivery=silent`**：无需操作者可见简报；运行时直接结算等待状态，不再启动额外的模型轮次。

**核心契约：**

- **参数**：`delivery`（`final` 或 `silent`）必填；`wake`（`task_result`、`operator_input`、`external`、`timer` 或 `system`）和 `reason` 可选。
- **唤醒解析**：显式 `wake` 优先；但如果显式传入 `task_result` 或 `timer`，却配上另一类保留前缀的 ID，会直接拒绝。省略 `wake` 时，Holon 从 `resource` 推断：
  - 属于该 Agent 的已存在任务解析为 `task_result`；
  - 属于该 Agent 的已存在定时器解析为 `timer`；
  - 属于该 Agent 的已存在外部触发器解析为 `external`；
  - 省略 `resource` 时默认为 `external`；
  - 带 `task_`、`timer_` 或 `trigger_` 前缀、或属于该 Agent 但实际不存在的实体，返回 not-found 错误；
  - `resource` 同时匹配多种属于该 Agent 的实体类型时返回 `ambiguous_resource`（需显式传 `wake` 消除歧义）。
- **原因解析**：省略 `reason` 时，Holon 会根据解析后的等待目标生成：`waiting for task <id>`、`waiting for timer <id>`、`waiting for external signal: <locator>`、`waiting for external signal`、`waiting for operator input` 或 `waiting for system tick`。
- **回执字段**：`WaitFor` 回执会报告解析后的 `wake`、`wake_resolution`（`explicit`、`inferred_from_resource` 或 `default_external`）、`reason_resolution`（`explicit` 或 `generated`）以及 `wait_reason`。
- **原子结算**：运行时将交付模式、等待注册、工具证据、轮次终态与队列终态合并在同一个原子事务中提交。陈旧的任务、执行绑定、WorkItem 版本、唤醒或插话无法发布过期的等待报告。
- **任务结果等待所有权**：对于 `wake=task_result`，等待的所有权严格解析自任务创建时捕获的所有者。切换 WorkItem 焦点（通过 `PickWorkItem` 或 `CreateWorkItem`）绝不会迁移后台任务或绕过其捕获的所有权边界。

## 已知缺口

- 工具描述文本在 Rust 源码中手工维护；没有自动化校验时，描述与实际行为可能漂移。
- `ExecCommandBatch` 和单次 `ExecCommand` 调用共享字段，但有效字段子集不同；
  类型层面没有结构化的 schema 阻止把仅属于批次的字段传给单次 `ExecCommand`。
