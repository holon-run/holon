# Runtime 核心契约测试

Core 要回答两个问题。新节点能否启动、接收输入并交付结果？遇到故障时，任务、权限和持久化状态能否保持正确？每个编译组选取与这两件事直接相关的契约。Full 继续执行整个组，包括协议变体、性能边界、历史兼容和故障组合。

## 启动与端到端验收

核心单元测试覆盖内部约束。进程和端到端测试保留在原有任务中，不受 runtime 单元测试筛选影响。

- `misc` 中的 `daemon_validate_startup_cli` 和 `daemon_listen_first_startup` 检查启动预检、真实监听器、健康探针和恢复中的状态。`daemon_provider_recovery` 使用隔离目录启动真实服务，通过本地模拟模型验证请求、回退和结果交付。
- `cli` 中的 `run_once` 验证单次执行、终止和交付错误。
- 触发 [Scheduler E2E Required](../../.github/workflows/ci.yml) 的 PR 仍需通过调度、生命周期和任务结果恢复的 Docker 验收。单元测试通过不能代替这些检查。

## 哪些测试每次必跑

[CORE_CONTRACTS](../../scripts/ci_test_shards.py) 使用模块路径或单个测试的完整名称。五个组定义测试归属。每个任务按层级选择编译目标，始终使用两个测试线程。

| 任务和组 | 契约 |
| --- | --- |
| lib-a · a | 引导、调度、消息分发、队列重放、唤醒、任务与等待、执行授权和工具权限 |
| lib-b · b | 数据库迁移首末边界、重开、身份、持久化队列、消息和任务恢复 |
| lib-a · c | 守护进程、模板、策略、认证、模型路由和工具协议 |
| lib-b · d | 配置、监听优先、启动隔离、默认 Agent、单次执行 |
| lib-a · e | 原子提交、回滚、启动重放、任务结算和停止凭据 |

同一任务有至少两个组只需跑核心契约时，合并编译一次。`core-a` 覆盖 a、c、e，`core-b` 覆盖 b、d。需要 full 或补跑变更模块的组仍单独编译，合并目标会排除这些组。只有一个组可合并时也沿用原目标。这样普通 PR 最少编译两个 runtime 测试目标，两个任务仍能并行。

编译后先用 libtest 枚举该目标的清单，核对归属、重复项和空组。模块按 `::` 边界匹配，包含子模块，跳过 `extended_tests`。CI 中任何契约路径没有匹配项都会失败，即使本次选择 full。Core 将解析后的名字通过 `--exact` 交给 libtest。Full 不传用例过滤器。原有 `#[ignore]` 规则不变。CI 产物 `lib-test-names-*.json` 和 `lib-test-selected-*.json` 分别记录该目标编译出的用例和实际选中清单。共享辅助代码可能带入额外测试，因此合并目标仍需精确筛选。

当 CI 在一个任务中运行所有所属组的 full 时，会额外编译并枚举对应的合并目标，逐项比对两边选出的核心测试名，不重复执行。新增契约时，同步在模块或函数的 cfg 中允许对应的合并目标，例如 `#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]`，并保留原来的 test 条件。

新增用例如果属于核心契约模块，会自动随该模块运行。其他用例进入 full。为新增的关键行为选择一个能观察失败的稳定契约模块或单个测试，在清单中明确归属。大规模变体应与核心用例共享断言并放在 `extended_tests` 子模块。

## PR 如何补充覆盖

[选择器](../../scripts/ci_rust_selection.py) 保留已有包、作业和编译组选择。对每个已选 runtime 组，以下规则取并集，full 优先。

- 普通 PR 运行核心契约，再加上变更模块的测试，包括该模块下的扩展用例。对 `runtime` 和 `runtime_db`，匹配下一层子模块及同名测试模块。例如修改 `runtime_db/task_snapshot/reads.rs` 会覆盖 `runtime_db::task_snapshot`、`runtime_db::task_snapshot_tests`、`runtime_db::tests::task_snapshot`。其余按顶层模块匹配。这是按路径补充覆盖，无法推断全部间接调用。
- 修改测试文件会让所属组跑 full。仅修改可精确归属的测试文件时保留原来的窄选择。涉及批量投递、任务结算、事件读取、索引、存储和工作区的路径按 `RUNTIME_FULL_GROUPS` 提升相关组。
- 不可用的 diff、共享构建输入、CI 工作流、共享测试支持、数据库迁移、`holon-storage`、删除 runtime 文件等情况保留 full。未提供核心组时默认 full，非法组名报错。
- push 沿用已有选择。每日定时和手动触发的 CI 运行全量。Beta Train 打新标签前要求 [Release E2E](../../.github/workflows/release-e2e.yml) 成功。两个 Beta runtime 任务检出候选镜像对应的 SHA，独立于 E2E 的 harness_ref，运行五组 full。

## 本地验证

直接调用 Cargo 不做层级筛选。`HOLON_TEST_TIER` 由分片脚本读取。macOS 上涉及路径安全的测试需要临时目录不含符号链接，可设置 `TMPDIR=/private/tmp`。

```sh
# 查看已提交变更的选择计划
python3 scripts/ci_rust_selection.py plan origin/main

# 枚举五个原目标和两个合并目标，比对核心契约名称
python3 scripts/ci_test_shards.py verify-tiers a b c d e

# 跑五组核心契约。改为 full 可跑全量
CI_RUNTIME_TESTS_ONLY=true HOLON_TEST_TIER=core make test-shard SHARD=lib-a
CI_RUNTIME_TESTS_ONLY=true HOLON_TEST_TIER=core make test-shard SHARD=lib-b

# 真实节点启动与本地模型交互
cargo test --locked --test daemon_listen_first_startup --test daemon_validate_startup_cli --test run_once -- --test-threads=1
cargo test --locked --test daemon_provider_recovery cooling_primary_uses_healthy_fallback_and_never_parks -- --exact
```
