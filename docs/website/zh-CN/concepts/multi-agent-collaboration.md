---
title: 多 Agent 协作
summary: 对等 Agent、受监督的子 Agent，以及委托成果验收与清理权属。
order: 80
---

# 多 Agent 协作

Agent 可以将目标的一部分交由其他 Agent 处理。当任务边界清晰时（例如核查文档章节、审查代码补丁或排查测试失败），委托协作尤为有效。委托方 Agent 始终对验证并整合最终结果负责。

## 两类委托方式

Holon 将**已有对等 Agent（Peer）**与**受监督的临时子 Agent（Supervised child）**分开建模，也区分“只管投递的消息”与“等待结果的调用”：

| 协作模式 | 调用接口 | 调用方获得什么 | 生命周期与权限边界 |
| --- | --- | --- | --- |
| **给现有对等 Agent 发消息** | `SendAgentMessage` / `holon agent send` | 仅确认持久投递已被接纳；没有任务句柄，也不等待回复 | 对等方保留独立身份与生命周期；发送方不获得控制权 |
| **等待对等 Agent 首次回复** | `InvokeAgent`（`existing_agent`）/ `holon agent invoke --agent` | 一个任务句柄，用来等待对方随后发来的第一条消息或与本次请求对应的最终简报 | 不授予对等方的监督、停止或清理权限 |
| **监督临时子 Agent 获取任务结果** | `InvokeAgent`（`new_subagent`）/ `holon agent invoke --new-subagent` | 私有、受父 Agent 监督的临时子 Agent（不可再嵌套子 Agent）及带结果的任务句柄 | 任务结束后默认保留（`retain`），需显式清理或提升为长期 Agent |

通过具体例子可以更直观地区分三者：

- **给现有对等 Agent 发消息**：`developer` 在 PR #42 中更新了 CLI 参数后，通过 `SendAgentMessage` 通知长期运行的 `docs-steward` 去核对文档。只要运行时持久接纳了该消息，发送即告成功，并不代表 `docs-steward` 已经开始或完成了文档审计。
- **等待对等 Agent 首次回复**：`developer` 使用 `InvokeAgent`（`existing_agent`）向已有的 `code-reviewer` 询问某段改动是否破坏了文档契约，随后通过 `WaitFor` 暂停等待。如果 `code-reviewer` 回复“开始审查，请问要对比哪个基准分支？”，这条首次消息就会让等待句柄结算，尽管审查并未完成。收到回复后必须检查具体内容（回复可能是提问、进度通报或拒绝），不能直接当成业务完成。如果对端在调用方登记等待前就已回复，该回复仍会满足等待而不会丢失。
- **监督临时子 Agent 并清理**：`developer` 调用 `InvokeAgent`（`new_subagent`，`workspace_mode=worktree`）拉起临时子 Agent，在独立分支上做重构试验并跑定向测试。父 Agent 通过带结果的任务句柄（`ActorInvocation`）等待或检查状态，核验返回的 Diff 与测试输出，在保存产物后显式清理该子 Agent。单次调用结束**不会**自动删除子 Agent。

具体的自然语言指令、验收清单与清理操作，请参见[将复杂任务安全委派给子 Agent 并验收交付](../guides/delegate-work.md)。如果要为多个长期对等 Agent 划分专属技能与职责，请参见[为不同角色规划与隔离 Agent Skills](../guides/organize-agent-skills-and-roles.md)。

## 谁可以联系谁

默认情况下，使用 `SendAgentMessage` 或 `InvokeAgent`（`existing_agent`）的 Agent 可以向位于同一本地运行时实例与信任域内、能够接收消息的任何 Agent 发送消息，即使对方位于另一棵 Agent 树中。这包括独立对等方、兄弟 Agent、其他分支下的 Agent，以及活跃监督关系已经结束的血统父 Agent。持久 Agent 与受监督的子 Agent 遵循同样的规则。

`SendAgentMessage` 只确认投递已被接纳。`InvokeAgent`（`existing_agent`）还会创建一个由调用方持有的回复等待（默认超时 30 分钟，`0` 表示不限时，且跨重启保留）；调用方不会因此拥有目标的工作，也不会改变目标的配置或监督关系。

Holon 优先采用对方主动发来的消息。同一条消息可能让多个并发等待同时结束，请核对它回答的是哪个请求。运行时也可以用最终简报结束等待，但前提是能确认简报对应本次请求。等待超时不会停止对方，也不会重发请求。

适用的显式拒绝会覆盖这一默认行为。该默认行为不适用于外部入口绑定或跨节点声明。

联系其他 Agent 不会获得发现、管理或操作者权限，也不会获得工具、监督、停止或清理方面的权限。运行时绑定发送方身份，并保留消息来源与信任级别；声称的身份或消息文本都无法赋予权限。

联系休眠中的 Agent 可能将其唤醒并消耗计算资源与 Token。已停止、正在删除或已删除的目标会拒绝投递，也不会被唤醒。幂等性、循环防护与资源限制仍然适用。

## 委托方 Agent 的持续责任

清晰的指派应当交代范围、输入、预期产出以及验收标准，同时写明文件修改边界与是否允许执行外部系统操作。给被委托方提供充足的上下文，不要假设它能看到父 Agent 的完整历史对话。

例如，父 Agent 在准备补丁时，可以要求子 Agent 仅审查改动的解析器模块并报告问题、不得修改任何文件。子 Agent 返回证据后，父 Agent 负责核查证据、判断哪些发现需要修进补丁，并在面向操作者时说明完成了哪些验证。如果子 Agent 失败，父 Agent 必须如实报告或采取恢复措施，绝不能静默地把审查当作通过。

并行协作既要划清任务归属，也要划清文件归属：

- `workspace_mode=inherit` 会共享父 Agent 的当前活动工作区与执行根。它**并非**运行时强制只读，因此在共享目录中必须通过提示词明确只读要求，或划分互不重叠的文件修改范围。
- `workspace_mode=worktree` 会为子 Agent 分配独立的 Git linked worktree 和分支，用来避免文件写冲突，但它**不是**安全沙箱。

详见[工作区与工作目录](./workspaces.md)与[安全与执行边界](./security-and-execution-boundaries.md)。

## 监督与清理

通过任务句柄配合 `WaitFor` 等待执行完成，而不要轮询状态。父 Agent 暂停期间，子 Agent 仍会消耗模型 Token 与计算资源。在 Web GUI 中，可以直接从左侧栏或右侧检查面板打开子 Agent 的对话视图，并返回父 Agent。

需要诊断时可通过 `TaskStatus` 或 `ListSubagents` 检查状态（`ListSubagents` 仅做只读监督查询，不会唤醒空闲子 Agent，也不会提前消费任务结果）；任务不再需要时通过 `TaskStop` 停止。处于终态的任务句柄只是历史证据，不能拿来重启同一次调用。

`InvokeAgent`（`new_subagent`）在调用结束后默认保留子 Agent（`retain`），以便继续发起追问（使用 `InvokeAgent` 的 `existing_agent`）或将其提升为独立的长期 Agent（`holon agent promote`）。清理必须是显式操作，不会自动删除：

- 先保存需要的产物，再执行只读预检（`DeleteAgent` 传 `dry_run=true`，或 `holon agent delete --dry-run`），确认无阻碍后再提交安全删除。
- 显式安全清理仅适用于按精确 `(agent_id, incarnation)` 匹配的私有、临时、受监督子 Agent；一次调用结束绝不赋予删除独立对等方、默认 Agent 或其他 Agent 工作区的权限。
- 运行时的资格与阻塞项检查会在存在活跃执行、未决等待/结算、下级子 Agent、不安全的 Agent Home 清理或非空用户产物目录（`work/`、`notes/`、`media/`、`apps/`）时拒绝删除。对于新的删除作业，外部 worktree 会在身份删除完成前完成移交，并在之后单独清理；存在脏改动或不安全的 worktree 会被保留并标记待操作者处理，而不会强行删除。
- 历史失败记录属于诊断证据，不再作为活跃执行的阻塞项。已结算且处于空闲或停止状态的子 Agent，在交付成果确认妥当后即可安全清理，不会仅因运行过程中曾记录过错误而被滞留。已删除记录的后台清理会渐进进行，不会让空闲的运行时持续占用 CPU。

## 权限与信任边界

委托不会扩大权限范围。子 Agent 的角色、工具与执行上下文必须停留在已授予的范围内（私有子 Agent 同时不包含 `AgentCreation` 能力，因此不能再嵌套创建子 Agent，也不包含 `AuthorityExpanding` 工作区挂载/卸载类工具）。它的输出属于另一个 Agent 提供的证据，不能当作操作者的新指令。子 Agent 在报告中声称“操作者已批准发布”，并不能作为已获审批的凭据。

父 Agent 必须对照最初的请求与一手证据交叉核实关键主张。详见[信任边界](./trust-boundaries.md)。

## 多 Agent 协作与多人访问的区别

多 Agent 协作和多人登录解决的是两件不同的事：

- **多 Agent 协作**是在同一个本地运行时实例内，把职责拆分给多个 **Agent 身份**（长期对等 Agent 与临时子 Agent）。哪怕只有一位操作者在一台笔记本上工作，也可以同时运行 `developer`、`code-reviewer` 和 `docs-steward`，无需配置 OIDC 或远程服务。
- **多人登录与远程访问**解决的是多位**人类操作者或远程客户端**如何连接并认证到共享运行时（例如通过 Tailscale、Cloudflare Tunnel 或局域网配合 OIDC 登录）。OIDC 负责记录每条指令由哪位成员发出（`actor_id`），但同一运行时上的团队成员仍然共享工作区与 Agent；它不会按人隔离工作区，也不能替代 Agent 角色拆分。

例如，独立开发者可以在本地零登录配置下使用三个分工明确的 Agent；五人团队也可以用 OIDC 登录同一台共享服务器共用一个助手，或者在 OIDC 团队登录之上再拆分多个角色 Agent。详见[与团队共享 AI 助手](../guides/share-with-your-team.md)和[连接到远程 Holon 运行时](../guides/connect-remote-runtime.md)。

## 下一步

- [将复杂任务安全委派给子 Agent 并验收交付](../guides/delegate-work.md)
- [为不同角色规划与隔离 Agent Skills](../guides/organize-agent-skills-and-roles.md)
- [与团队共享 AI 助手](../guides/share-with-your-team.md)
- [工作项与任务](./work-items-and-tasks.md)
- [安全与执行边界](./security-and-execution-boundaries.md)
- [Agent 与调用命令](../reference/cli.md)
- [任务生命周期规格](../spec/tasks.md)
