---
title: "CLI：Agent"
summary: 创建、发现、运行、观测、消息通信与管理 Holon Agent 的 CLI 命令和关键参数。
order: 10.1
---

# CLI：Agent

创建、发现、运行、观测、消息通信与管理 Holon Agent 的 CLI 命令和关键参数。

返回 [CLI 参考](./cli.md) 查看命令树。

## 单次快速调用

```bash
holon run "Explain Rust ownership"
holon run --json "List files"                          # JSON 输出
holon run --authority-class external-evidence "User query"  # 设置权限类别
```

## 创建并使用 Agent

```bash
holon agent create reviewer --template code-reviewer
holon agent create reviewer-acp --driver acp --harness-profile antigravity --acp-model <MODEL>
holon agent repair reviewer
holon run --agent reviewer "Review src/runtime/turn.rs"
```

## 模板目录

```bash
holon template catalog
holon template show user_global:code-reviewer
```

`holon template catalog` 与 `GET /templates/catalog` 同口径：用户全局模板库
加上已同步的远程源，并排除隐藏内置的 `holon-default`。
`holon template show <catalog_id>` 从 `GET /templates/catalog/{catalog_id}`
返回单个模板的详情。两个命令都只读，不触发同步、安装、删除或创建 Agent。

## Agent 查询：关系过滤与血缘树

Holon 提供两个互补的 Agent 查询命令，分别对应规范血缘（lineage）与直接监督（supervision）关系轴：

```bash
# 默认热名册（所有独立 Agent + 当前活跃/待关注的受监督子 Agent）
holon agent list

# 在既有授权范围内包含仍存活且可见的非 hot 条目（排除 deleted/retired）
holon agent list --all

# 仅按规范血缘父节点过滤（与 `agent tree` 同源，不返回仅监督关系的子项）
holon agent list --parent reviewer
holon agent list --parent self --all

# 仅查询直接监督子 Agent（非递归；默认包含存活的空闲/非 hot 子项）
holon agent list --supervisor reviewer
holon agent list --supervisor self --output text

# 规范 Operator 血缘树（仅 operator 模式，默认递归展示）
holon agent tree
holon agent tree --output text
```

- `holon agent list [--parent <AGENT_ID>] [--supervisor <AGENT_ID>] [--all] [--output auto|json|text]` 通过显式 `lineage_parent`、`supervisor_id` 与 `all` 参数调用 `GET /api/agents/list`：
  - `--parent <AGENT_ID>`（agent 模式下支持 `self`）**仅按规范血缘父节点过滤**（`lineage_parent`），与 `holon agent tree` 同源，不返回仅具监督关系的子项。
  - `--supervisor <AGENT_ID>`（agent 模式下支持 `self`）**仅查询直接监督子 Agent**（`supervisor_id`），默认非递归（即使目标是根 Agent 也不会隐式展开孙子节点），且不会因默认热名册过滤漏掉存活的空闲子项。
  - `--all` 在调用者既有读权限范围内包含存活且可见的非 hot 条目，不返回已删除/退役身份，也不扩大授权范围。
  - 人类文本输出（`--output text` 或交互式 TTY）与 JSON 输出（`--json`、`--output json` 或非 TTY 默认）使用同一组关系字段（`attachment`、`lineage_parent`、`supervisor`、`folded_subagents`）与计数。
- `holon agent tree [--output auto|json|text]` 同源消费 `GET /api/control/agents/tree`，在 JSON 模式输出递归 `AgentTreeProjection`（`{ "roots": [...] }`），在文本模式输出缩进树；仅限 operator 模式，在 agent 模式下会明确拒绝。
- observer 侧的折叠名册分页视图仍由 `GET /api/agents/{agent_id}/subagents`（`filter=folded|active|all`）承担；CLI 不新增独立的 `holon agent subagents` 公共命令。

## Agent 生命周期

```bash
holon agent start reviewer
holon agent stop reviewer
holon agent abort reviewer
holon agent delete reviewer --yes
```

> **已废弃：** `holon control` 命令已被 `holon agent start`、`holon agent stop`
> 和 `holon agent abort` 取代。旧的 `control` 命令仅为向后兼容而保留；兼容性
> 和移除标准见
> [CLI 稳定性策略](/zh-CN/reference/cli-stability-policy.md#deprecated-holon-control)。

`holon agent delete` 会永久删除一个 Agent 及其关联数据。传入
`--dry-run` 可执行只读预览，不会写入、围栏化或唤醒目标（默认是安全清理预检，加
`--force` 时是强制删除影响预览，配合 `--resolve migrate-handoff-policy` 时是策略迁移
预检；不能与 `--wait` 或 `--timeout` 组合使用）。传入
`--cascade-supervised-children`（兼容别名 `--cascade-private-children`）可一并删除其受监督依附的子 Agent（匹配 `Active` / `CleanupRequired` 监督关系与 `SupervisionAttached` 生命周期，不会误删保留血缘但已独立的 Agent），传入 `--archive` 可在
清理前导出私有历史与 AgentHome，传入 `--wait` 会阻塞直到删除任务完成。非交互
模式下需要 `--yes`（`--dry-run` 时不需要）。

传入 `--force` 可通过控制面准入强制删除任意非默认 Agent；配置的默认 Agent 及
默认类型目标仍被禁止。在终止任何活跃轮次之前，运行时会校验目标资格、级联要求、
已有作业的策略冲突、确认范围以及不可中止的活跃阻塞项，因此被拒绝的请求不会停止工作。
强制删除会取消未到期的 sleep、定时器、已排队的唤醒或输入以及打开的等待，默认归档
用户交付物（`--no-archive` 可跳过；不能与 `--archive` 同用），并写入一条可通过
`holon agent deletions --deletion-id <JOB>` 查询的持久化
`agent_force_delete_requested` 审计记录。先用
`holon agent delete <AGENT_ID> --force --dry-run` 预览影响并获取绑定范围的
`confirmation_token`，再以
`--force --expected-incarnation <N> --yes --reason <REASON>` 及可选的
`--confirmation-token <TOKEN>` 执行（交互式运行会自动预览并绑定确认；子 Agent 范围扩大
或待处理影响变化会使令牌失效，需重新预览）。非交互的 `--force --yes` 必须提供
`--expected-incarnation <N>`。

强制删除作业如果已到逻辑终态但无法证明物理清理完成（例如保留残留或某个阶段被阻塞），会
停入 `quarantined`，而不是自动重新调度。与 `needs_attention`（删除已停止，等待操作者
做出归属或清理决策后继续）不同，`quarantined` 作业在逻辑上已经终结：身份不再被准入，
并从常规名册中隐藏，但阻塞证据会持久保留，供操作者恢复使用。对已停止或卡住的删除
作业（`needs_attention`、`quarantined`、`retryable_failed`），以及孤立的
`Deleting`/`Deleted` 状态，`--force` 会在原 `deletion_id` 上原地接管已有作业，并记录
`force_delete_takeover` 审计条目。它仍会拒绝策略不同的运行中作业、已停止且启用归档的
`Archive` 作业，以及针对启用归档作业的 `--no-archive`。冲突的 Workspace 根注册会被
隔离为保留资源；包含已关联 Git 检出目录的 AgentHome 会被保留而非删除；若释放 ID 重建
时该保留目录仍存在，运行时会先把它移入 Agent 隔离目录再引导新 incarnation。

如果删除作业停在 `needs_attention` 或 `quarantined`，用
`--resolve <DECISION>` 显式解决：

- `abandon`：放弃本次删除，将身份恢复为 `Active`。仅能在不可逆清理边界之前使用。一旦清理已越过 `index`（进入 `home` 或 `finalize`），或运行时在作业仍处于 `index` 时已观察到私有历史清除证明，`abandon` 会被以 `409 Conflict`（`irreversible_cleanup_started`）拒绝，身份也永远不能恢复为 `Active`。越过该边界后，请查看 `required_input`：遇到 `retry_quarantined` 时执行 `--resolve retry-quarantined`，遇到 `repair_reconcile` 时执行 `holon agent deletion-repair`。
- `quarantine-worktree`（需要 `--execution-root-id <ID>`）：保留文件与分支，在旧作业或
  删除完成后的残留上解决某个确切的阻塞注册。
- `resume-workspace`（需要 `--expected-incarnation <N>`、`--deletion-id <JOB>` 与
  `--execution-root-id <ID>`）：保留未归属的注册，并在确认磁盘与 Git 中均不存在后继续
  已核验的一次 Workspace 停止。
- `retain-conflicting-root`（需要 `--expected-incarnation <N>`、`--deletion-id <JOB>` 与
  `--execution-root-id <ID>`）：将冲突的根注册隔离为保留资源，不改动 Git 或磁盘，只释放
  已证实属于已停止目标的引用，使原作业可以继续。
- `reverify-workspace`（需要 `--expected-incarnation <N>` 与 `--deletion-id <JOB>`）：对原
  作业重新核验已停止的 Workspace 占用冲突，或旧版占用时间戳误报，不跳过阶段，也不重置
  重试预算。
- `migrate-handoff-policy`（需要 `--expected-incarnation <N>` 与 `--deletion-id <JOB>`）：
  将因可识别的移交策略版本而暂停的旧版移交前 Workspace 删除作业迁移到更新版本，不跳过
  Workspace（`--from-policy-version` 默认 `1`；`--target-policy-version` 默认 `2`）。先
  用 `--resolve migrate-handoff-policy --expected-incarnation <N> --deletion-id <JOB> --dry-run`
  运行只读预检获取基于证据的 `confirmation_token`，再提交带
  `--reason <REASON> --confirmation-token <TOKEN>` 的迁移。
- `retry-archive`（需要 `--expected-incarnation <N>` 与 `--deletion-id <JOB>`）：重试原作业
  中失败的归档阶段，不改变归档目标。
- `retry-quarantined`（需要 `--expected-incarnation <N>` 与 `--deletion-id <JOB>`）：显式
  重试停在 `quarantined` 的强制删除作业。

新作业受理不代表已删除。`--wait` 只等身份删除，不等 Git。身份删除完成后即可
同名重建。运行时对外部工作树逐一尝试回收一次，保留分支；不安全的树即使后来
变干净也不会自动重试。原父方只能在有权获取的回执中查看汇总。

通过认证的操作员可列出停住的 `needs_attention` 作业（默认）或 `quarantined` 强制删除
作业（`--status quarantined`；只接受 `needs-attention` 与 `quarantined`），通过
`--deletion-id <JOB>` 读取某条持久化删除记录（含强制删除审计与策略迁移元数据），
列出未结资源，按原作业和代次查看详情（包括同名重建后），或指定当前版本重试单个可重试
的根：

```bash
holon agent deletions --json
holon agent deletions --status quarantined --json
holon agent deletions --deletion-id <JOB> --json
holon agent deletions --resources --json
holon agent deletions --resources --include-incomplete --json
holon agent deletions --resources --execution-root-id <ROOT> --json
holon agent deletions --resources --deletion-id <JOB> --incarnation <N>
holon agent deletions --resources --deletion-id <JOB> --incarnation <N> --retry-root <ROOT> --expected-version <VERSION>
```

默认的 `--resources` 查询只在身份删除完成后列出未结资源。传入
`--resources --include-incomplete` 可把身份删除尚未完成的已移交资源也纳入只读视图；
该视图严格只读，身份删除完成前禁止资源处置或重试。传入
`--resources --execution-root-id <ROOT>` 可将视图过滤到某个执行根。请先核对 `reason`、
`retryable` 和 `next_step`。重试受理不等于已回收，版本过期会被拒绝，不支持强制删除。
任务保留的工作树仍由原任务处置。

对旧作业，若要**继续**因工作树归属不明而停下的删除，或处置删除完成后的残留，请先用
`holon workspace reconcile <WORKSPACE_ID>` 查明注册，再由操作员执行
`holon agent delete <AGENT_ID> --resolve quarantine-worktree --execution-root-id <ID>`。
这不会删除目录或分支。归属不明或检出身份不一致的注册会被归档；若身份匹配且
仅有孤立占用，则只释放占用，保留正常移除检查。审计事件
`agent_deletion_worktree_resolved` 记录操作者、作业、注册、时间、原因及检出差异。
多个阻塞项逐一处置。隔离要求持久关联：该 Agent 是注册人、获授权，或本代在
注册后至作业创建时取得匹配占用，仍持有或在作业创建后才释放。

若仅剩一个因**注册前取得、作业创建后释放的占用**而入选的关联工作树，先查删除
状态确认原作业，再由操作员执行
`holon agent delete <AGENT_ID> --resolve resume-workspace --expected-incarnation <N> --deletion-id <JOB> --execution-root-id <ID>`。
此操作保留未归属登记，要求执行已停止并结算、作业停在 Workspace 归属阻塞，
无活动引用或移除意图，目录与新鲜 Git 清单均确认缺失。冲突时只读核对各 ID、
占用时序、登记路径及 `git worktree list --porcelain`。相同请求重放仅返回原决定；
消费前证据变化会再次停住。请查删除状态确认是否完成。
若 `workspace_resume.invalidated_at` 有值，则决定已失效，重放不能恢复本作业。
在不可逆清理边界之前，如需重新发起删除，先用 `--resolve abandon` 放弃已停住的作业，
将身份恢复为 `Active`；越过该边界后，请改用 `holon agent deletion-repair <AGENT_ID>`
检查。

`holon agent deletion-repair <AGENT_ID>` 用于检查或修复历史删除悬置，例如不可逆清理
边界之后仍停留在 `Active` 的身份，或可修复的已停止删除作业。不加 `--apply` 时，命令
执行只读检查，并打印包含证据字段的诊断快照；在可安全修复时还会给出确认令牌：

```bash
# 1. 只读检查（打印当前证据与确认令牌）
holon agent deletion-repair planner

# 2. 使用检查返回的精确证据执行修复
holon agent deletion-repair planner \
  --apply \
  --expected-incarnation 3 \
  --deletion-id del_123 \
  --observed-phase index \
  --identity-revision 7 \
  --job-revision 4 \
  --evidence-revision 9 \
  --evidence-hash sha256:... \
  --confirmation-token repair_...
```

`--all-stopped` 会一次性检查所有已停止的删除作业（`needs_attention` 与
`quarantined`），而不是只检查单个 Agent。可选的 `--reason-filter <SUBSTR>` 会对作业
的最近错误、阶段或所需输入做大小写不敏感的子串过滤。只读输出会分类列出可修复、被阻塞
和已漂移的条目，并打印绑定快照的 `batch_deletion_repair:<count>:<sha256>` 令牌：

```bash
holon agent deletion-repair --all-stopped --reason-filter repair_reconcile
holon agent deletion-repair --all-stopped --apply \
  --reason-filter repair_reconcile \
  --confirmation-token batch_deletion_repair:<count>:<sha256>
```

应用批量修复需要来自匹配快照的令牌，并使用与只读检查相同的 `--reason-filter`（过滤
器本身会计入令牌），每个可修复条目会在各自独立的短事务中执行。快照过期会
fail-closed；被阻塞的条目只报告而不应用。`--all-stopped` 不能与 Agent ID 或单
Agent 证据字段组合。

`--observed-phase` 接受 `fence`、`quiesce`、`ingress`、`scheduler`、`workspace`、`archive`、`index`、`home` 或 `finalize`。应用修复会将身份设为 `Deleting`，并把删除作业以当前阶段回到 `pending`，不会让阶段后退。修复永远不会恢复 `Active`，也不会绕过 Workspace 移交。证据发生变化（`stale_repair_evidence`）或仍有阻塞项（`deletion_repair_blocked`，例如存在活跃运行时、未结算的 Workspace 移交、残留任务或队列条目）时，修复会 fail-closed。在运行时存在状态不变的前提下，使用相同证据和令牌重复 `--apply` 是幂等的（`idempotent: true`）。

传入 `--expected-incarnation <N>` 会走共享的 incarnation 围栏安全清理路径，其入口、
持久化删除作业和幂等语义与 `DeleteAgent` 工具一致。若目标当前的 incarnation 与 `N`
不符（例如 Agent 已被删除并以新的 incarnation 重建），删除会被拒绝，避免误删新的
incarnation。未加 `--force` 时，`--expected-incarnation` 不能与 `--cascade-supervised-children` 或 `--archive`
同时使用，组合时 CLI 会在发出任何控制平面请求之前报错。该共享路径只适用于父监管
子 Agent，对独立 Agent 或其他不符合条件的 Agent 传入 `--expected-incarnation` 会
返回 `agent_delete_forbidden`（“safe cleanup only applies to parent-supervised child agents”）。
同时省略这三个参数时，CLI 会自动识别父监管子 Agent，并按其当前 incarnation 走共享
路径；其他 Agent 仍走原有的 operator 删除路径。共享路径的失败会直接作为错误返回，不会
静默回退到 operator 删除路径。

`holon agent repair <AGENT_ID>` 会重试创建时未完成的模板、运行时、工作区、
模型和初始消息步骤。它不会重建 Agent，也不会覆盖冲突的用户管理状态。

`holon agent rename [AGENT_ID] --name <NAME>` 会更新活跃 Agent（包括子 Agent）
的显示名，并回显更新后的详情。在 Agent Shell 中，省略 `AGENT_ID` 或传入
`self` 即可重命名当前 Agent；在 Agent Shell 之外须指定目标 ID。
显示名可以重复，也可以包含 `/`、`\` 和 `:`；改名不会改变 Agent ID。

`holon agent promote <AGENT_ID> [--name <NAME>]` 在一次原子操作中将受监督的
Subagent 原地提升为独立常驻 Agent（`SelfOwned + Persistent + Independent`），
同时关闭当前监督边、解除原监督者的清理责任与派生授权。提升保留原 `agent_id`、
`incarnation`、创建血缘（lineage）、`AgentHome`、对话历史、记忆、WorkItem、
工作区绑定以及原有能力策略（不扩大工具权限），且不影响目标自身正在监督的下级
Subagent。

```bash
# 省略 --name，保留原显示名称
holon agent promote subagent_abc123

# 指定 --name，仅修改显示名称，不改变 agent_id 与 incarnation
holon agent promote subagent_abc123 --name "发布审查员"

# 若目标正在执行、存在在途调用或结果尚未结算，命令会返回 `agent_promote_blocked`
# 并说明阻塞原因；不会强制取消、代为结算或排队自动提升。
# 等待阻塞解除后显式重试：
holon agent status subagent_abc123
holon agent promote subagent_abc123 --name "发布审查员"
```

对同一已完成提升的重复请求会无副作用地返回 `already_promoted: true`（不会重复
关闭监督边，也不会覆盖后续改名）。对普通独立 Agent 或已重建/关系不匹配的身份
发起提升会返回 `agent_promote_forbidden`。与其他控制面命令一致，`<AGENT_ID>`
以显式参数为准，caller 声明（`HOLON_CALLER_AGENT_ID`）仅供审计追踪而不作授权
凭据，畸形声明会直接报错拒绝。

## Agent 间消息、调用与内部入队

```bash
holon agent send reviewer "Please check PR #42" --from coordinator
holon agent invoke --agent reviewer "Audit the latest diff" --from coordinator --reply-timeout-ms 60000
holon agent invoke --new-subagent "Run targeted tests" --from coordinator --driver acp --workspace-mode worktree
holon agent enqueue "Verify follow-up checks" --priority next
```

- `holon agent send <TARGET_AGENT_ID> [<MESSAGE>] [--stdin] [--from <AGENT_ID>] [--forward] [--reply-context-id <ID>] [--correlation-id <ID>] [--idempotency-key <KEY>] [--output auto|json|text]` 通过 `POST /api/control/agents/{agent_id}/send-message` 发送 Agent 间直接消息（对齐 `SendAgentMessage`），保留发送方 Agent 身份与继承权限，不伪装为 Operator 提示词。
- `holon agent invoke` 通过 `POST /api/control/agents/{agent_id}/invoke` 发起受监管调用（对齐 `InvokeAgent`），在 `--agent <TARGET_AGENT_ID>`（可选 `--reply-timeout-ms <MS>`）与 `--new-subagent`（可选 `--template` / `--name` / `--workspace-mode inherit|worktree` / `--model` / `--driver native|acp` / `--acp-profile` / `--acp-role` / `--acp-model`）间二选一，返回含 `task_handle.task_id` 的 `AgentInvocationReceipt`，可通过 `holon task status` 观测。
- `holon agent enqueue [<TEXT>] [--stdin] [--agent <AGENT_ID>] [--priority interject|next|normal|background] [--output auto|json|text]` 通过 `POST /api/control/agents/{agent_id}/enqueue` 入队内部 `InternalFollowup` 续办（对齐 `Enqueue`，默认优先级 `next`），遵循 `for_self_enqueue()` 权限上限、挂接当前活跃 `work_item_id` 并记录控制面入队溯源。`holon agent enqueue` 仅用于排入内部续办（在 Agent 模式下省略 `--agent` 即投递给自身），跨 Agent 消息请使用 `SendAgentMessage` / `holon agent send`。
- 在 Agent 模式（包括无 `HOLON_CALLER_SOURCE_*` 的 ACP 环境）下，`holon agent send` / `holon agent invoke` 默认将 `--from` 指向 `HOLON_CALLER_AGENT_ID`，`holon agent enqueue` 默认将 `--agent` 指向 `HOLON_CALLER_AGENT_ID`。在非 Agent 模式下，`holon agent send` 与 `holon agent invoke` **必须**显式传入 `--from <AGENT_ID>`（不再回退到默认 Agent，缺省直接以退出码 `2` 报错；若要从终端发送人类操作员指令，请改用 `holon prompt [--agent <target>]`）；使用非本地 profile 向既有 Agent 发送时可省略 `--from`，以已认证主体执行。`holon agent enqueue` 省略 `--agent` 时保持默认 Agent 解析不变。以上命令对畸形 `HOLON_CALLER_*` 均 fail-closed，且不允许通过参数或请求头提权。
- 在非本地 `--profile` 下，不带 `--from` 的 `holon agent send <TARGET> <TEXT>` 与 `holon agent invoke --agent <TARGET> <TEXT>` 以已认证 operator 主体执行，返回投递回执或可轮询的 `invocation_id`；可用 `holon agent invocation <INVOCATION_ID> [--wait-ms <MS>]` 查询回复。本地调用方声明只作为溯源元数据，显式 `--from` 仍走 Agent 间路径。

```bash
holon inbox webhook --agent reviewer list
holon inbox webhook --agent reviewer url --name default
holon inbox webhook --agent reviewer rotate --name default
holon inbox webhook --agent reviewer revoke --name default
```

请使用 `holon inbox webhook`（`list`、`url`、`rotate`、`revoke`）查看、创建、
轮换或吊销 Event Inbox Webhook URL（`--agent <ID>` 位于子命令之前，在 Agent
模式下省略即操作自身；`--name` 默认为 `default`）。旧版 `holon agent trigger`
（`status`/`url`/`rotate`/`revoke`）与 `holon agent reset-callback` 仍作为
已废弃的兼容别名保留。

## Agent 输出观测

`holon tail --agent <id> --limit 20` 保持默认的 JSON brief 快照。
可显式选择持久化的 assistant 文本进度与有界观测：

```bash
holon tail --agent child --include-progress
holon tail --agent child --include-progress --follow --timeout-ms 5000 \
  --max-events 100 --max-bytes 65536
holon tail --agent child --include-progress --follow --cursor '<checkpoint>'
```

可选观测输出 NDJSON，最后的 `end` 回执包含 cursor、停止原因、记录数和带时间戳的
运行时状态。follow 的整次操作期限默认 5 秒、最多 30 秒；记录预算默认 100、
最多 1000（不含最终回执）；序列化字节预算默认 64 KiB、最多 1 MiB（含回执）。
单独 `--follow` 只跟随 brief；`--cursor` 从对话流检查点恢复，不重放初始文本快照。
遇到 reset/gap 应重新获取快照。

`holon tail` 接受顶层全局 `--json`，该标志可以写在子命令之前或之后。无论是否传入，
brief 快照都是 JSON 数组，显式观测都是 NDJSON，不会被额外的外层结构包裹。当 `end`
回执报告 `stop_reason: reset_required` 时，进程以退出码 `1` 结束，因此既可以通过回执，
也可以仅凭退出码发现 reset。

输出按 Agent 而非任务归属，可能混合多个任务；不包含原始 transcript、reasoning
或工具 trace，但不构成隔离或脱敏保证。读取不唤醒、提示或停止生产者，不消费任务
结果。EOF、`end` 或 Agent 空闲不等于任务完成。生命周期查
`holon task status <TASK_ID>`（模型用 `TaskStatus`），完成重入用
`WaitFor(wake=task_result, resource=<task_id>, delivery=...)`。
可选观测要求运行时声明 `agents.conversation-read.v1`；默认 brief 快照不受此要求影响。

## `holon run` 参数

| 参数 | 说明 |
|--------|-------------|
| `--agent <AGENT>` | 指定目标 Agent |
| `--create-agent` | Agent 不存在时创建 |
| `--template <TEMPLATE>` | 新 Agent 使用的 Agent 模板 |
| `--authority-class <CLASS>` | 权限类别：`operator-instruction`、`runtime-instruction`、`integration-signal`、`external-evidence`（别名：`--trust`） |
| `--json` | 机器可读的 JSON 输出 |
| `--max-turns <N>` | 限制 Agent 轮次 |
| `--no-wait-for-tasks` | 不阻塞等待后台任务 |
| `--workspace-root <PATH>` | 工作区根目录 |
| `--cwd <PATH>` | 工作目录 |
| `--home <PATH>` | Holon home 目录 |

## `holon agent create` 参数

| 参数 | 说明 |
|--------|-------------|
| `--template <TEMPLATE>` | 内置模板或路径模板 |
| `--driver <native\|acp>` | 覆盖模板 `[execution]` 段的执行驱动（默认：`native`） |
| `--harness-profile <PROFILE>` | ACP harness profile（需要 `--driver acp`） |
| `--acp-role <ROLE>` | ACP harness 的角色文本（需要 `--driver acp`） |
| `--acp-model <MODEL>` | ACP harness 使用的模型（需要 `--driver acp`；保存为 Agent 级 ACP 模型请求） |

当 `holon agent create` 未提供显式初始消息时，CLI 会根据调用方终端的 locale
（依次检查 `LC_ALL`、`LC_MESSAGES`、`LANG`）推导一次性的回复语言提示，让新 Agent
的首次默认引导回复匹配终端语言。该提示仅作用于首次回复，不会持久化为 Agent 偏好；
缺失或无法映射的 locale 会直接忽略。

## `holon solve` 参数

| 标志 | 类型 | 默认值 | 说明 |
|------|------|---------|-------------|
| `REF`（位置参数） | string | （必填） | GitHub URL、`owner/repo#NN` 或 `#NN` |
| `--repo` | string | — | 数字引用的仓库 |
| `--base` | string | `main` | 修复分支的基础分支 |
| `--goal` | string | — | 覆盖 Agent 对目标的解读 |
| `--role` | string | — | 传给 Agent 的额外角色上下文 |
| `--agent` | string | `github-solve` | 要使用或创建的 Agent ID |
| `--template` | string | `github-solver` | Agent 使用的模板 |
| `--model` | string | — | 覆盖配置的模型 |
| `--max-turns` | integer | — | 强制停止前的最大 Agent 轮次数 |
| `--authority-class`（别名 `--trust`） | string | `operator-instruction` | 本次运行的信任级别 |
| `--json` | flag | false | 以 JSON 而非文本打印输出 |
| `--home` | path | `~/.holon` | Holon home 目录 |
| `--workspace` | path | — | Agent 的工作目录 |
| `--cwd` | path | — | Agent 的当前工作目录 |
| `--input` | path | — | 输入上下文目录 |
| `--output` | path | — | 输出产物目录 |
