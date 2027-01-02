---
title: "CLI：工作区与 Worktree"
summary: 查看和切换 Agent 工作区以及管理受管 Worktree 的 CLI 命令。
order: 10.3
---

# CLI：工作区与 Worktree

查看和切换 Agent 工作区以及管理受管 Worktree 的 CLI 命令。

返回 [CLI 参考](./cli.md) 查看命令树。

## Workspace 管理

```bash
holon workspace status --agent reviewer
holon workspace status --agent reviewer --include-removed --git-status
holon workspace switch --agent reviewer --workspace-id ws_1234567890
holon workspace switch --agent reviewer --execution-root-id git_worktree_root:ws_1:/repo/path
holon workspace switch --agent reviewer --path /home/user/src/project --cwd /home/user/src/project/crates
holon workspace worktree list --agent reviewer
holon workspace worktree create --agent reviewer --workspace-id ws_1234567890 --branch fix-issue --base-ref origin/main
holon workspace worktree create --agent reviewer --workspace-id ws_1234567890 --branch fix-issue --base-ref origin/main --no-activate --on-existing error
holon workspace worktree remove --agent reviewer --execution-root-id git_worktree_root:ws_1:/repo/path --return-to agent_home
holon workspace worktree remove --agent reviewer --path /home/user/worktrees/project/fix-issue --branch-policy delete-if-merged --merged-into origin/main
```

`holon workspace status` 通过 `GET /api/control/agents/{agent_id}/workspace/state`
读取目标 Agent 的工作区状态，并输出与内置工具 `GetWorkspaceState` 一致的
`WorkspaceStateResult` 载荷（已附加工作区、活动投影、执行根、占用情况）。
默认省略历史上已软删除（`removed`）的执行根 tombstone（但 Agent 可见的活动投影
tombstone 始终保留），并跳过对链接 Worktree 的实时 `git status` 检查。
`--include-removed` 会纳入这些历史 tombstone，`--git-status` 执行逐 Worktree
的实时检查，`--refresh` 则绕过宿主短生命周期的只读 Git 展示缓存。单独使用
`--refresh` 时只刷新 Worktree 清单与标记扫描，不运行 `git status`。
`holon workspace switch` 通过 `POST /api/control/agents/{agent_id}/workspace/switch`
激活已附加的 Workspace、已登记的执行根或其内部路径，并完整复用 `SwitchWorkspace`
工具的运行时校验：`--workspace-id`、`--execution-root-id`、`--path` 三者恰好
选一，可选 `--cwd`。相对 `--path` 按 CLI 工作目录解析，而不是 daemon 的
工作目录。这些命令不会移除内置工具。

`holon workspace worktree list` 读取只读摘要路由
`GET /api/agents/{agent_id}/worktree-summary`（`{agent_id, summary}`）；
它汇总的是 worktree 支撑的任务，而非已登记 worktree 清单。
`holon workspace worktree create` 通过 `POST /api/control/agents/{agent_id}/worktrees`
复刻 `CreateWorktree` 工具语义：`--workspace-id`、`--branch`、`--base-ref` 必填；
默认创建后立即激活（`--no-activate` 关闭）；`--on-existing reuse`（默认）安全
复用该分支唯一且明确的活动 Worktree 且不执行 reset，`--on-existing error` 则
对任何已存在 Worktree fail-closed。`holon workspace worktree remove` 通过
`POST /api/control/agents/{agent_id}/worktrees/remove` 复刻 `RemoveWorktree`
工具语义：`--execution-root-id` 与 `--path` 恰好选一，移除活动根时必须提供
`--return-to`，`--branch-policy keep`（默认）或 `delete-if-merged`（后者可配
`--merged-into`）。移除依旧拒绝脏、锁定、未登记、规范根或被占用的根，并保留
未合并分支。

五个命令均接受 `--agent <AGENT_ID>`（Agent 模式下省略时默认指向声明调用方
自身）与 `--output auto|json|text`（`auto` 在非 TTY 或 Agent 模式下选择 JSON，
否则输出人类可读文本）。它们属于 peer 控制面命令：声明调用方只是审计线索，
不是授权凭据，准入决策与声明无关；畸形 `HOLON_CALLER_*` 上下文会在发送任何
请求前 fail-closed。
