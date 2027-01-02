---
title: "HTTP：工作区、工作树与桌面集成"
summary: 管理 Agent 工作区、受管 Git 工作树、文件引用解析与桌面集成的 HTTP 端点。
order: 20.6
---

# HTTP：工作区、工作树与桌面集成

查看、附加、切换、退出或分离 Agent 工作区，创建与移除受管 Git 工作树，解析文件引用，以及通过桌面集成在文件管理器中定位文件。

返回 [HTTP 控制平面](./http-control-plane.md) 查看认证方式、入口信任边界与发现端点。

## 工作区

**`POST /api/control/agents/:id/workspace/attach`** — 附加 workspace

```json
{ "path": "/path/to/workspace" }
```

**`POST /api/control/agents/:id/workspace/exit`** — 退出当前 workspace

返回 agent home workspace。接受一个可选请求体：

```json
{ "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/workspace/detach`** — 分离 workspace

移除一个 workspace 注册而不切换。请求体：

```json
{ "workspace_id": "ws-abc123", "authority_class": "operator_instruction" }
```

**`GET /api/control/agents/:id/workspace/state`** — workspace 状态

读取目标 Agent 的活动 Workspace、执行根、cwd、已附加 Workspace、已登记
Worktree 与占用情况。返回与内置工具 `GetWorkspaceState` 一致的
`WorkspaceStateResult` 载荷；该工具不会被移除。
可选查询参数控制 tombstone、实时 Git 检查与缓存刷新：
`include_removed=true` 纳入历史上已软删除（`removed`）的执行根 tombstone
（Agent 可见的活动投影 tombstone 始终保留）；`include_git_status=true` 对可用
的链接 Worktree 执行逐 Worktree 的实时 `git status` 检查，而不是只返回持久化
的历史 `last_cleanup` 证据；`refresh=true` 绕过宿主短生命周期的只读 Git 展示
缓存。单独使用 `refresh=true` 时只刷新 Worktree 清单与标记扫描，不运行
`git status`。

**`POST /api/control/agents/:id/workspace/switch`** — 切换 workspace

以 `SwitchWorkspace` 工具的运行时校验激活已附加 Workspace、已登记执行根或
其内部路径。要求恰好一个选择器：

```json
{ "workspace_id": "ws-abc123" }
```

选择器也可换为 `execution_root_id` 或 `path`；可选 `cwd` 收窄工作目录。

## Git 工作树

**`GET /api/agents/:id/worktree-summary`** — Worktree 摘要

返回该 agent workspace 的受管 worktree 条目。

**`POST /api/control/agents/:id/worktrees`** — 创建 worktree

复刻 `CreateWorktree` 内置工具：

```json
{
  "workspace_id": "ws-abc123",
  "branch": "fix-issue",
  "base_ref": "origin/main",
  "label": "可选标签",
  "path": "/绝对/可选/路径",
  "activate": true,
  "on_existing": "reuse"
}
```

`activate` 默认为 `true`；`on_existing` 为 `reuse`（默认）或 `error`。

**`POST /api/control/agents/:id/worktrees/remove`** — 移除 worktree

复刻 `RemoveWorktree` 内置工具。`execution_root_id` 与 `path` 恰好提供
一个：

```json
{ "execution_root_id": "git_worktree_root:ws-abc123:/repo/path" }
```

可选 `return_to`（移除活动根时必填）、`branch_policy`（默认 `keep`，或
`delete_if_merged`）与 `merged_into`。登记校验、占用检查与未合并分支保护
保持不变。

工作区控制面的客户端错误按域分类：未知的 workspace 或执行根选择器返回 404
（`workspace_not_found`、`execution_root_not_found`）；未附加 workspace 等状态
不匹配返回 409（`workspace_not_attached`）；无法解析的 `base_ref` 等非法参数
返回 400。仅非预期内部错误才返回 500 `runtime_error`。

## 工作区与桌面集成

**`POST /api/file-references/resolve`** — 批量解析文件引用

批量将最多 64 个文件引用（`workspace_uri`、`absolute_path` 或相对于已知基准文件的 `relative_path`）解析为规范的工作区文件定位与元数据。需远程访问授权。

请求体示例：

```json
{
  "references": [
    {
      "type": "workspace_uri",
      "workspace_uri": "workspace://ws_f375c191f64f3dd/src/main.rs"
    },
    {
      "type": "absolute_path",
      "absolute_path": "/home/user/project/README.md"
    }
  ]
}
```

响应体示例：

```json
{
  "results": [
    {
      "status": "resolved",
      "location": {
        "workspace_id": "ws_f375c191f64f3dd",
        "execution_root_id": "root_c8010df5",
        "path": "src/main.rs",
        "absolute_path": "/home/user/project/src/main.rs",
        "kind": "file",
        "root_kind": "canonical"
      }
    },
    {
      "status": "unresolved",
      "reason": "unknown_workspace",
      "message": "workspace not found"
    }
  ]
}
```

**`GET /api/desktop/capabilities`** — 桌面集成能力查询

返回 daemon 主机是否支持桌面集成（如 macOS Finder 定位展示）。需服务端显式开启 `--desktop-integration` 且运行在 macOS 上，与 LAN/Serve 或调用者是否同机无关。Web 仅在 localhost/loopback 入口显示操作，这是 UX 策略，不是 API 权限边界。

```json
{
  "reveal_in_finder": true
}
```

**`POST /api/desktop/reveal`** — 在桌面文件管理器中展示文件

在 **daemon 主机** 的 macOS Finder 中高亮选定文件或目录，不操作调用者设备。启用桌面集成后，已授权远程调用也可执行，但必须通过 desktop Origin/跨站校验，且目标路径严格受限于注册的工作区执行根内。

```json
{
  "workspace_id": "ws_f375c191f64f3dd",
  "execution_root_id": "root_c8010df5",
  "path": "src/main.rs"
}
```
