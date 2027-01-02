---
title: 为不同角色规划与隔离 Agent Skills
summary: 避免技能杂乱与指令冲突：为不同长期 Agent 分配聚焦的技能集、角色边界与独立工作区根，保持上下文清晰。
order: 89
---

# 为不同角色规划与隔离 Agent Skills

本指南演示如何将不断增多的技能按职责分给多个长期运行的对等 Agent。你将在 Web GUI 中盘点并精简每个 Agent 的生效技能、把常驻职责边界写入 `AGENTS.md`、为不同角色配置独立工作区根，再通过明确的消息与委派完成跨 Agent 协作，减少提示词膨胀和工作流冲突。

- 想深入了解给单个 Agent 塞入过多技能为何会降低推理质量，请阅读[《为什么技能塞得越多，Agent 反而越笨？聊聊技能膨胀与隔离设计》](../blog/why-agents-need-skill-isolation.md)。
- 想厘清对等 Agent 发消息、等待首次回复与监督临时子 Agent 的区别，请阅读[多 Agent 协作](../concepts/multi-agent-collaboration.md)和[将复杂任务安全委派给子 Agent 并验收交付](./delegate-work.md)。
- 想了解共享技能库与命令行管理细节，请参见[发现、启用与验证 Agent 技能](./use-skills.md)和[技能与工具](../concepts/skills-and-tools.md)。

## 开始之前

- 本地已启动 Holon 并可访问 [Web GUI](./use-web-gui.md)（默认 `http://localhost:7878`），且已[配置可用模型](./configure-models.md)。
- 准备使用的官方模板（如 `software-developer`、`code-reviewer`、`docs-steward`）已安装或同步到本地模板库（参见[从模板创建 Agent](./create-agent.md)；文档中提到的模板不会默认预装在本地）。
- 认清两层边界：**Skill** 是可复用的 `SKILL.md` 工作流，不授予额外的运行时工具权限；`AGENTS.md` 定义常驻角色准则，也不是操作系统级沙箱。
- **无需配置团队登录或远程服务器**：在一台本地机器上，单人即可同时运行多个分工明确的 Agent。如果多名团队成员需要登录同一台共享服务器，请参见[与团队共享 AI 助手](./share-with-your-team.md)。

## 操作步骤

### 1. 明确角色分工，避免“全栈单体”

在创建 Agent 之前，先把日常重复工作拆成 2~3 个边界清晰的长期角色。在典型的代码工程中：

| 角色 / 官方模板 | 核心职责 | 官方模板声明的技能 | 常驻角色边界（`AGENTS.md`） |
| --- | --- | --- | --- |
| **开发助手（`software-developer`）** | 实现功能、修复 Bug、运行定向验证 | `ghx`、`sview`、`github-issue-solve`、`github-pr-fix`、`github-pr-inbox` | 在独立 Git worktree 中修改代码；未经授权不得合并 |
| **审查助手（`code-reviewer`）** | 审查 Diff、排查风险、跟踪 PR 生命周期 | `code-review`、`github-review`、`ghx`、`sview`、`github-pr-inbox` | 输出带证据的审查意见；未经明确授权不代改业务代码 |
| **文档管家（`docs-steward`）** | 检查代码与文档漂移、维护纯文档更新 | `ghx`、`sview`、`humanizer`、`Humanizer-zh`、`writing-clearly-and-concisely`、`mermaid-diagrams` | 仅限文档范围；默认不修改产品代码，也不合并 PR |

*（如果要用 `interlinked-markdown-wiki` 维护互联 Markdown 知识库，请选用 `knowledge-steward` 模板，而不是 `docs-steward`。）*

在 Web GUI 中打开 **Settings → Library → Agent Templates**（`/templates`），先同步或安装所需模板，再分别创建长期对等 Agent（如 `developer`、`reviewer`、`docs-steward`）。

### 2. 通过对话让 Agent 检查并精简自身技能

打开目标 Agent（例如 `reviewer`）的对话页面，直接用自然语言让它盘点当前生效的技能：

```text
请检查你当前启用了哪些技能以及各自的来源。确认你是否具备代码审查所需的技能，并列出可以停用的无关 agent-local 技能。
```

Agent 会检查自己的生效技能列表（区分 `agent`、`workspace` 与 `user` 来源）并给出清单。

如果要从共享技能库为该 Agent 启用某个技能，只需在对话中说明：

```text
请为自己启用 github-review 技能，用来检查 PR 并起草逐行审查意见；保持代码审查角色，不要修改仓库业务代码。
```

操作时注意两条运行时规则：
- **技能是工作流，不是工具开关**：启用或停用技能只会影响 Agent 目录里能发现哪些 `SKILL.md` 流程，不会增删内置的 Shell 或文件补丁工具。
- **单 Agent 停用仅作用于 `agent-local` 技能**：从共享项目工作区或全局用户库发现的技能，无法通过单个 Agent 的 `holon skills disable` 移除；需要在工作区/共享库层管理，或在单个 Agent 的 `AGENTS.md` 中约束不使用（详见[Skills 参考](../reference/skills.md)）。

### 3. 将职责边界固化至 `AGENTS.md`

为了让角色准则在后续会话中持续生效，让 Agent 将常驻边界写入自身的指导文件：

```text
请把以下常驻边界写入你的 AGENTS.md：
1. 你的职责是提供一手证据支撑的代码审查，未经明确授权不得修改被审业务文件。
2. 每次审查仅限当前提交或 PR 的改动范围。
3. 发现严重缺陷时标记为阻塞并交回开发者或操作者处理，不要越权直接代改。
```

Agent 会把规则写入 `agent_home/AGENTS.md`，Holon 会在后续对话中自动加载。需要清楚的是，`AGENTS.md` 属于行为契约而非操作系统级文件锁，详见[安全与执行边界](../concepts/security-and-execution-boundaries.md)。

### 4. 为不同 Agent 配置隔离的工作区

把角色边界和独立工作区检出配合起来，避免多个 Agent 互相覆盖工作副本：

1. **开发 Agent（`developer`）使用独立分支 Worktree**：
   ```text
   请挂载当前仓库，并在独立的 Git worktree 中开始 issue-102 的修改。
   ```
   Agent 会创建独立的 linked Git worktree 用于编码与测试。Worktree 用于避免工作副本冲突，但不是安全沙箱（参见[在项目工作区或 Git Worktree 中工作](./work-with-workspaces.md)）。

2. **审查 Agent（`reviewer`）使用独立的只读审阅检出**：
   让 `reviewer` 读取主仓库检出或指定提交/PR 差异，避免与 `developer` 共用正在写入的开发分支。

### 5. 跨 Agent 协作：通过工单与委派流转

由负责该目标的 Agent 在自己的 `WorkItem` 中维护长期目标，再按实际需要选择交接方式：

- **请现有对等 Agent 协作并等待首次回复（`InvokeAgent` 的 `existing_agent`）**：在 `developer` 对话框中指示：
  ```text
  保持这个功能在当前 WorkItem 中跟踪。调用 reviewer 对等 Agent 审查提交 abc1234 是否存在回归风险，并等待它的回复。
  ```
  运行时会把消息投递给 `reviewer`，并给 `developer` 一个在 `reviewer` 发回**第一条**后续消息时结算的等待句柄。`developer` 不会因此获得对 `reviewer` 的监督或清理权，且必须阅读回复内容（以防对方发回的是追问或进度说明，而非最终结论）。
- **只通知对等 Agent、不等待回复（`SendAgentMessage`）**：代码合入后，告诉 `developer`：
  ```text
  给 docs-steward 发一条消息附上合并后的 PR 链接，请它排查文档漂移；不用等它回复。
  ```
  运行时接纳消息后发送即成功，`developer` 无需阻塞等待 `docs-steward`。
- **一次性有界任务改用临时子 Agent（`InvokeAgent` 的 `new_subagent`）**：如果某项检查不需要长期维护独立角色，直接拉起受监督的临时子 Agent，验收任务结果后显式清理，参见[将复杂任务安全委派给子 Agent 并验收交付](./delegate-work.md)。

## 验证与自检

通过以下三步确认角色与技能隔离已经生效：

### 1. 检查 Agent 提示词负载
在 Web GUI 中给该 Agent 发一条简短消息（如“列出你的核心职责和当前生效的技能”）。确认该角色只挂载了职责所需的少量技能（及必要连接器绑定），使技能目录轻松落在提示词预算内（Holon 会把单条技能描述限制在 160 字符、整个技能目录限制在 4,800 字符以内，超出后降级为紧凑路径索引）。

### 2. 测试边界拦截
询问 `reviewer` 如何理解分工：
```text
谁应该修改并提交 src/main.rs？请说明你的职责，不要修改任何文件。
```
**预期结果**：`reviewer` 说明 `AGENTS.md` 只要求它做审查，并建议交由 `developer` 修改。这只能检查它对分工的理解，不能证明操作系统会阻止写入。

### 3. 查看共享技能库状态（可选 CLI 验证）
如果习惯用终端核对，可运行：

```bash
# 查看共享库中已注册的所有技能
holon skills catalog

# 查看特定 Agent 的生效技能及来源
holon skills list --agent reviewer
```

确认输出中只出现符合 `reviewer` 职责的技能。

## 常见问题与排障

### Q: 如果一个任务同时需要开发和文档，我该叫谁来做？
A: 主功能 `WorkItem` 留在 `developer` 手里；代码落地后，通过 `SendAgentMessage` 通知或 `InvokeAgent`（`existing_agent`）带上确切提交/PR 上下文交给 `docs-steward`，不要把文档工作流硬塞给 `developer`。

### Q: 为什么我不应该把所有技能都启用在全局环境？
A: 全局铺开会让每个 Agent 都挤占 4,800 字符的技能目录预算，把互相冲突的工作流塞进同一个上下文，增加选错流程的概率，同时并不会带来额外的运行时权限。

### Q: 这套技能隔离思路能否用在其他工具（如 Claude Code / Codex）中？
A: 可以。在 CLI Agent 中，同样可以为每个角色建独立目录（如 `~/.agents/code-reviewer`），放置专属的 `CLAUDE.md` / `AGENTS.md` 与局部 `.mcp.json`，再指向目标仓库。详见[《为什么技能塞得越多，Agent 反而越笨？》](../blog/why-agents-need-skill-isolation.md)。

### Q: 运行多个角色 Agent 需要多人登录或远程服务器吗？
A: 不需要。多名分工明确的角色 Agent 可以在单个本地 Holon 运行时里由一位操作者直接使用，无需 OIDC 或远程服务。团队登录与远程访问仅用于多名人类成员共享同一运行时，参见[与团队共享 AI 助手](./share-with-your-team.md)。

## 下一步

- 理解对等 Agent、回复等待与受监督子 Agent：[多 Agent 协作](../concepts/multi-agent-collaboration.md)。
- 委派有界任务并显式清理临时子 Agent：[将复杂任务安全委派给子 Agent 并验收交付](./delegate-work.md)。
- 搭建跟进 GitHub PR 与 CI 的持续审查 Agent：[搭建持续跟进 PR 的本地 Code Reviewer](./build-code-reviewer.md)。
- 编写私有业务工作流 Skill：[编写与验证 Skill](./write-skill.md)。
- 管理多仓库挂载与 Git Worktree：[在项目工作区或 Git Worktree 中工作](./work-with-workspaces.md)。
- 通过 OIDC 与团队成员共享运行时：[与团队共享 AI 助手](./share-with-your-team.md)。
