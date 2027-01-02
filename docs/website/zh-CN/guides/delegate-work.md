---
title: "将复杂任务安全委派给子 Agent 并验收交付"
summary: 判断何时联系对等 Agent，何时启动子 Agent。核验并保存成果后，再清理临时实例。
order: 80
---

# 将复杂任务安全委派给子 Agent 并验收交付

审查需要了解项目背景时，可以请长期参与项目的 Agent 帮忙。只做一次检查时，可以让主 Agent 启动临时子 Agent，说明它能改哪些文件、如何验证结果。

父 Agent 始终承担最终核验与交付责任；其他 Agent 的输出只是证据，绝不是未经核实的指令。底层模型与权限边界详见[多 Agent 协作](../concepts/multi-agent-collaboration.md)。

## 前置条件

- 正在运行的 Holon 运行时与 [Web GUI](./use-web-gui.md)（默认地址 `http://localhost:7878`）或 CLI 环境。
- 处于活跃状态的主 Agent（例如 `main` 或 `developer`）。
- 目标代码仓库或工作区已挂载到 Agent（参见[在项目工作区或 Git Worktree 中工作](./work-with-workspaces.md)）。
- 可选：已在本地模板库安装或同步的官方模板（如 `code-reviewer`、`qa-engineer`、`software-developer`，参见[Agent 模板参考](../reference/agent-templates.md)与[从模板创建 Agent](./create-agent.md)）。文档中列出的模板**并非**默认预装在本地；如果不指定模板，也可以启动空白子 Agent 并通过提示词说明约束。
- 无需手写底层 JSON：直接在对话中下达自然语言指示即可，也可在 CLI 中使用 `holon agent send` / `holon agent invoke`。

> **区别于团队登录**：对等 Agent 通信和子 Agent 委派都在同一个本地运行时内完成，单个操作者即可使用，无需配置 OIDC 或远程访问。若需要多名团队成员共享同一台服务器，请参见[与团队共享 AI 助手](./share-with-your-team.md)。

## 操作步骤

### 1. 评估委派时机并明确隔离模式

先按任务需求选对协作机制：

| 协作需求 | 使用机制 | 具体例子 |
| --- | --- | --- |
| **通知现有对等 Agent（不等待）** | `SendAgentMessage`（`holon agent send`） | 告知长期运行的 `docs-steward`“PR #42 修改了 CLI 参数”；投递被接纳后主 Agent 立即继续。 |
| **向现有对等 Agent 提问并等待首次回复** | `InvokeAgent`（`existing_agent`）/ `holon agent invoke --agent` | 请已有的 `code-reviewer` 核查改动是否破坏契约；对方发回**第一条**后续消息（哪怕只是追问或进度说明）即结束等待，且不授予停止或清理权限。 |
| **监督临时子 Agent 获取任务结果并清理** | `InvokeAgent`（`new_subagent`）/ `holon agent invoke --new-subagent` | 启动一次性子 Agent 在独立 Git Worktree 中重构并跑测试，核验终态任务结果后显式清理。 |

有节制地使用临时子 Agent 委派：

- **适合委派给子 Agent 的场景**：
  - **边界清晰的代码审计**：审查未提交改动或指定提交的边界条件与回归风险，不污染主 Agent 当前编码上下文。
  - **耗时测试与检查**：执行集成测试、基准测试或完整构建，保持主对话清爽。
  - **探索性或高风险修改**：在独立 Git 分支上试验重构，确认可行后再决定是否合并。
- **不建议委派的场景**：
  - 改两行配置、快速查一个符号定义或简单问答。主 Agent 直接处理延迟更低，也省去额外轮次和协调开销。

使用 `new_subagent` 时，按是否需要修改文件选择工作区模式：

| 工作区模式 | 适用任务 | 实际能力与边界 |
| --- | --- | --- |
| **继承工作区（`inherit`，默认）** | 只读审查、检查本地未提交改动、静态文档核对 | 共享父 Agent 当前活动工作区与执行根。**并非运行时强制只读**：子 Agent 依然具备宿主机本地工具，必须在委派指令中写明只读约束，并避免与父 Agent 并发修改同一批文件。 |
| **独立 Worktree（`worktree`）** | 试验性重构、独立分支开发、编译与测试产物隔离 | 检出独立的 Git linked worktree 与分支（要求目标为 Git 仓库），将工作副本改动与父工作区分开。**不是安全沙箱**：进程仍在宿主机本地运行，可访问共享 `.git` 元数据、宿主机路径、凭据和网络。 |

完整边界说明见[工作区与工作目录](../concepts/workspaces.md)和[安全与执行边界](../concepts/security-and-execution-boundaries.md)。

### 2. 在对话中用自然语言下达委派指令

无需手写 `InvokeAgent` JSON 参数，直接在 Web GUI 或终端对话中交代协作方式（或已安装的模板）、范围、修改边界与验收证据格式。

<a id="场景-a只读代码审查继承只读工作区"></a>

#### 场景 A：只读代码审查（继承工作区，按指令只读）

> “启动一个受监督的子 Agent（若本地已安装 `code-reviewer` 模板就使用它，否则使用空白子 Agent），采用 `inherit` 工作区模式审查 `src/runtime/` 下最近的改动。
> **约束：** 仅按指令只读审查，禁止编辑、提交或推送任何文件；重点检查边界条件与并发回归；每项问题给出精确文件路径、行号、严重等级和依据。若未发现问题，列出实际审查过的文件清单。”

#### 场景 B：独立分支上的试验性重构与测试（Worktree 隔离）

> “委派一个受监督的子 Agent（若已安装则使用 `software-developer` 模板），在 `worktree` 模式下重构认证模块的过期令牌处理逻辑。
> **约束：** 运行对应单元测试并汇报实际命令与退出状态码；测试通过后提交到新的 worktree 分支并汇报 Diff 摘要；不要合并到 `main`，等待我审核。”

#### 场景 C：给对等 Agent 发消息 vs. 等待其首次回复

当工作需要长期上下文延续而不是一次性子 Agent 时，直接与已有对等 Agent 协作（角色规划参见[为不同角色规划与隔离 Agent Skills](./organize-agent-skills-and-roles.md)）：

- **只发消息、不等待回复（`SendAgentMessage`）**：
  > “给 `docs-steward` 发一条消息，说明提交 `abc1234` 调整了 CLI 参数，请它后续检查文档；不用等它回复。”
  发送成功仅表示运行时持久接纳了消息，不代表 `docs-steward` 已开始或完成更新。
- **等待对等 Agent 首次回复（`InvokeAgent` 的 `existing_agent`）**：
  > “调用已有的 `code-reviewer` 对等 Agent，确认提交 `abc1234` 是否破坏了公开 API 契约，并等待它的回复。”

  收到 `code-reviewer` 随后发来的第一条消息，或与本次请求对应的最终简报，等待就会结束。默认超时为 30 分钟。追问或“正在看”也算回复，主 Agent 仍需核实审查是否完成。

对于受监督的子 Agent（场景 A、B），主 Agent 收到指令后会执行：
1. 调用 `InvokeAgent`（`target.kind=new_subagent`），传入 `workspace_mode` 及可选的 `template`。
2. 调用 `WaitFor(wake=task_result, resource=<task_id>, delivery=...)` 暂停等待，避免主 Agent 反复轮询。注意：这只是省去父 Agent 自身的轮询轮次，**子 Agent 执行以及父 Agent 被唤醒后的汇总仍会消耗模型 Token 与计算资源**。

在 Web GUI 左侧栏展开父 Agent，即可打开子 Agent 的对话。

### 3. 多维度核验子 Agent 的交付物

子 Agent 完成后，运行时唤醒主 Agent。在采纳代码或汇报结论前，逐项核验对方提交的证据：

| 核验维度 | 验收标准与防范风险 |
| --- | --- |
| **目标版本对齐** | 确认子 Agent 审查或修改的是指定提交 SHA/分支，而不是旧的检出版本。 |
| **问题定位与证据** | 每条问题都应附带准确的文件路径、行号与逻辑因果，拒绝泛泛而谈。 |
| **阴性确认** | 若回报“未发现问题”，必须列出实际检查的文件范围与验证项，避免空跑过关。 |
| **测试真实性** | 代码类任务需核对实际执行的测试命令、退出状态码与输出摘要，而非轻信“测试通过”。 |
| **决策权边界** | 不要把子 Agent 的建议当作合并或发布的批准。 |

### 4. 汇总答复与安全清理临时实例

核验完成后，主 Agent 向你输出结构化简报（问题清单、Diff 摘要或验证凭据）。

`InvokeAgent`（`new_subagent`）在调用结束后默认保留子 Agent（`retain`），**不会自动删除**。任务闭环后请显式决定去向：

1. **继续复用或提升为长期 Agent**：保留在磁盘上的子 Agent 可直接承接追问：
   > “再次调用刚才的审查子 Agent，补充检查 worker 循环里的错误处理。”
   如果某个临时子 Agent 演变成了长期职责，可用 `holon agent promote <agent_id>` 将其显式提升为独立持久 Agent，而不是一直挂在临时监督下。
2. **显式安全清理**：确认产物已妥善保存且不再需要该子 Agent 后，让主 Agent 执行清理（或在 CLI 运行 `holon agent delete <agent_id>`）：
   > “审查已完成且摘要已保存，请先预检再安全删除刚才的临时子 Agent。”
   - **先做只读预检**：`DeleteAgent` 传 `dry_run=true`（或 `holon agent delete <agent_id> --dry-run`）可在不写入、不加栅栏、不唤醒目标的前提下检查清理资格与阻塞项。
   - **目标资格与安全检查**：显式安全清理仅适用于按精确 `(agent_id, incarnation)` 匹配的私有、临时、受监督子 Agent，绝不会误删独立对等方、默认 Agent 或重建后的新代数实例。具备 `AgentCreation` 能力的调用方（及操作者控制面）遵循同一套运行时规则：若仍存在活跃执行、未决等待/结算、下级子 Agent、不安全的 Agent Home 清理或非空用户产物目录（`work/`、`notes/`、`media/`、`apps/`），删除会被拦截。
   - **外部 Worktree 处理**：对于新的删除作业，外部 worktree 会在身份删除完成前移交，随后再单独执行 Git 清理。存在未提交改动或不安全的 worktree 会被保留并标记为待操作者处理（`operator_required`），不会被强行删除，必要时可通过 `holon agent deletions --resources` 查看。不要指望系统自动清理脏 worktree 或已保留的子 Agent。

## 最佳实践与注意事项

- **不要假设独立 Worktree 包含主工作区的未提交改动**：`worktree` 检出的是指定 Git 分支或引用，看不到父工作区里尚未提交的脏文件。请先提交改动、显式传递 Patch，或在需要审查未提交改动时使用 `inherit`（并写明只读指令约束）。
- **不要把工作区模式当成安全沙箱**：`inherit` 不是运行时强制只读，`worktree` 也不隔离宿主机文件、共享 `.git` 元数据、凭据或网络。
- **区分对等 Agent、临时子 Agent 与团队登录**：
  - **对等 Agent**：长期独立运行的职责角色（如 `docs-steward`、`code-health-steward`），通过 `SendAgentMessage` 或 `InvokeAgent`（`existing_agent`）协同。
  - **临时子 Agent**：为有界任务拉起的私有受监督子 Agent（不可嵌套再建子 Agent），验收后需显式清理。
  - **多人登录**：多名人类操作者认证访问共享服务器（参见[与团队共享 AI 助手](./share-with-your-team.md)），与多 Agent 委派正交。
- **避免多个写入方竞争同一目录**：并行修改代码请各自使用独立 Git Worktree，共享目录时必须明确互不重叠的修改范围。

## 常见问题排查

- **子 Agent 提示缺少工具或权限被拒绝**：
  - 私有子 Agent 使用更窄的 `PrivateChild` 权限档位，刻意移除了 `AgentCreation`（禁止嵌套创建子 Agent）与 `AuthorityExpanding`（`AttachWorkspace`、`DetachWorkspace`、`RemoveWorktree`）。
  - 模板中的 `AGENTS.md` 契约也可能约束子 Agent 拒绝改代码或执行外部写操作（这是角色契约约束，并非模板移除了内置文件工具）。
  - 若缺少某个工作流技能，请核对模板是否已正确安装，并通过 `holon skills list --agent <agent_id>` 检查生效技能。
- **启动子 Agent 时提示找不到模板**：
  `code-reviewer`、`software-developer` 等官方模板需先在本地同步或安装（见 Web GUI 的 **Settings → Library → Agent Templates** 或 `holon template catalog`）；也可以省略 `template`，直接用空白子 Agent 配合明确提示词执行。
- **主 Agent 迟迟没有汇报结论**：
  子 Agent 可能正在执行耗时测试或卡在某一步。可以直接在对话中询问主 Agent：“刚才委派的子 Agent 现在是什么状态？”（`TaskStatus` 与 `ListSubagents` 可只读查看状态，不会唤醒空闲子 Agent 或提前消费结果），或在 Web GUI 中直接点进子 Agent 对话查看。

---

## 另见

- [多 Agent 协作](../concepts/multi-agent-collaboration.md)
- [为不同角色规划与隔离 Agent Skills](./organize-agent-skills-and-roles.md)
- [在项目工作区或 Git Worktree 中工作](./work-with-workspaces.md)
- [安全与执行边界](../concepts/security-and-execution-boundaries.md)
- [实时观察、追踪与验收 Agent 工作进展](./observe-agent-work.md)
- [与团队共享 AI 助手](./share-with-your-team.md)
