---
title: Full status 弃用
summary: detail=full agent status 读取的弃用与迁移说明（#5336）。
order: 26
---
<!-- maintenance: hand-written; update when the removal version is scheduled or a dedicated query replaces a listed gap. Introduced with #5336. -->

# Full status 弃用

full agent status 读模型已弃用（#5336）。在历史队列规模大的 agent 上，full 投影是无界构建：
单次读取实测耗时 75–92 秒，产出的 payload 超出客户端 10 秒 idle timeout 的承载能力。默认与显式
`compact` detail 级别是受支持的路径；`full` 仅为弃用窗口保留。

## 弃用范围

- HTTP：`GET /agents/{agent_id}/status`、`GET /agents/{agent_id}` 与默认代理别名
  `GET /status` 上的 `detail=full`。
- CLI：`holon agent status` 与 `holon agent get` 的 `--detail full`。
- 客户端 SDK：全量方法（Rust local client 的 `agent_status`、`get_agent`）已加
  `#[deprecated]` 标记；请改用 `agent_status_compact` / `get_agent_compact` 加下方专用查询。

## 保持不变

- 默认（不带 `detail` 参数）与显式 `detail=compact` 响应继续返回轻量 `SlimAgentDto` 投影。
  无论 agent 已加载还是未加载，都不经过 full 构造或编码。
- 受影响路由的权限、不唤醒行为、错误映射与代际语义均不变。

## 弃用期契约

弃用期内 `full` 仍按原契约返回完整 `AgentSummary` ——字段与 JSON 结构不变。仅新增信号，
不改变 payload：

- CLI 在使用 `--detail full` 时向 **stderr** 输出迁移警告；stdout 保持脚本可解析的 JSON。
- 服务端为每次 `detail=full` 请求记录 `holon::http` warning 日志，便于定位剩余调用方。
- OpenAPI 描述与接口清单将 `detail=full` 标记为弃用。

## 替代查询

| 需求（full 字段） | 替代 |
|---|---|
| `identity` | compact `identity` |
| `agent.status`、`agent.pending`、`agent.current_run_id` | compact `agent.*` ——运行、待办、空闲判断等价 |
| `scheduling_posture`、`lifecycle`、`active_task_count` | compact 同名字段 |
| `model` | `GET /agents/{id}/model`（与 full 的 model 对象一致；CLI：`holon agent model get`） |
| 活动任务 | `GET /agents/{id}/tasks` |
| 工作项 | `GET /agents/{id}/work-items` |
| 定时器 | `GET /agents/{id}/timers` |
| `recent_brief_count`、最近 brief | `GET /agents/{id}/briefs?limit=N`（有界） |
| transcript | `GET /agents/{id}/transcript` |
| `skills` | `GET /agents/{id}/skills` |
| `active_wait_conditions` | `GET /agents/{id}/state` → `waits`（精简子集：无 `waiting_for`、完整 `wake_sources` 派生与 continuation 载荷） |
| `active_external_triggers` | `GET /agents/{id}/state` → `external_triggers` |
| `execution` 工作区数据 | `GET /agents/{id}/state` → `workspace`（精简工作区列表） |
| `active_children` | `GET /agents/list?supervisor_id=<id>`（control-plane 直接监督子项；observer 名册折叠抽屉为 `GET /agents/{id}/subagents`）；CLI：`holon agent list --supervisor <id\|self>` 查询直接受监督子 Agent（含空闲子项）、`holon agent list --parent <id\|self>` 按规范血缘父节点过滤、`holon agent list --all` 包含存活的非 hot 可见条目，或用 `holon agent tree`（仅 operator 模式）查询规范血缘树（compact 的 `active_children` 恒为空） |
| `closure` | compact `closure`（子集：无 `work_signal` / `evidence` 细节） |
| `provider_cooldown_wait` | compact `agent.provider_cooldown_wait` |
| summary 构建背后的队列处置数据 | `GET /control/agents/{id}/queue/dispositions`（分页，control 权限） |
| `recent_operator_notifications` | `GET /notifications/recent`（收件人 inbox；control 权限） |
| `recent_event_count` | `GET /agents/{id}/events` 分页（有界；无精确总数） |

## 尚无专用替代的字段

- `token_usage`——累计输入/输出 token、模型轮次与最近一轮用量。弃用时尚无专用查询。
- `active_workspace_occupancy`——占用记录（`holder_agent_id`、`access_mode`、`acquired_at` 等）
  在弃用时点没有专用查询；state 路由的 `workspace` 块只提供精简工作区列表。
- `loaded_agents_md`——AGENTS.md 来源视图。请改为检查 agent 工作区文件（及
  `template-provenance.json`）。
- 精确的 `recent_brief_count` / `recent_event_count` 总数——替代列表与分页是有界窗口，不是计数器。

仍需要这些字段的调用方应在弃用窗口内继续使用 `detail=full`，并提 issue 以便在移除前补充专用查询。

## 移除条件

`detail=full` 只会在明确允许破坏 HTTP/CLI 兼容性的版本中移除。移除时：

- 显式 `detail=full` / `--detail full` 请求以类型化错误失败，并指明替代查询——绝不静默返回 compact；
- 省略 `detail` 的含义保持为 `compact`，与现在完全一致。

## 仓内消费方状态

仓库自身的生产消费方已完成迁移：tail 命令与 TUI 使用 compact 投影，web GUI 读取专用路由。
测试套件中的就绪观察者与 startup-readiness 基准均轮询 compact status。仓内仍使用
`detail=full` 的读取均为有意保留：弃用契约测试需要验证 full 窗口行为，
`tests/daemon_provider_recovery.rs` 断言 full 独有的 `agent.model_override` 字段，
model-override 测试组（`tests/support/http_control.rs`、
`crates/holon-http-api/src/http/agent_model_tests.rs`）同样断言 full 独有的
`agent.model_override` / `model` 字段。CLI 的 `--detail full` 路径本身作为
弃用窗口入口保留。
