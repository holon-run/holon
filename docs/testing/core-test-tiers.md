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

普通 PR 的两个任务并行编译。`core-a` 覆盖 a、c、e，`core-b` 覆盖 b、d。直接修改测试函数时，该组使用原目标，保证能枚举 Full 中的用例。其余组仍共用合并目标。只选一个组时沿用原目标。

编译后先用 libtest 枚举该目标的清单，核对归属、重复项和空组。模块按 `::` 边界匹配，包含子模块，跳过 `extended_tests`。CI 中任何契约路径没有匹配项都会失败，即使本次选择 full。Core 将解析后的名字通过 `--exact` 交给 libtest。Full 不传用例过滤器。原有 `#[ignore]` 规则不变。CI 产物 `lib-test-names-*.json` 和 `lib-test-selected-*.json` 分别记录该目标编译出的用例和实际选中清单。共享辅助代码可能带入额外测试，因此合并目标仍需精确筛选。

当 CI 在一个任务中运行所有所属组的 full 时，会额外编译并枚举对应的合并目标，逐项比对两边选出的核心测试名，不重复执行。新增契约时，同步在模块或函数的 cfg 中允许对应的合并目标，例如 `#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]`，并保留原来的 test 条件。

新增用例如果属于核心契约模块，会自动随该模块运行。其他用例进入 full。为新增的关键行为选择一个能观察失败的稳定契约模块或单个测试，在清单中明确归属。大规模变体应与核心用例共享断言并放在 `extended_tests` 子模块。

## PR 的选择边界

[选择器](../../scripts/ci_rust_selection.py) 先按依赖和路径选择任务，再对已选 runtime 组应用以下规则。

- 普通代码修改只执行 Core。修改存储、迁移或共享夹具不会自动扩大到整个模块或 Full。独立 crate 和进程级测试仍由各自的任务执行。只改根 `tests/support/**/*.rs` 时，测试任务覆盖 control、cli、misc 和 concurrent，不选 runtime 单测和独立 crate。
- 选择器从 Git 差异识别常规 `#[test]` 和 `#[tokio::test]` 函数。普通 PR 在 Core 上补跑新增和修改的函数。只改能精确归组的独立测试文件时，若找到所有目标，就只跑这些用例。按所属组和函数名匹配编译清单，重名时保留所有匹配项。未匹配时发出警告并保留 Core。
- 宏展开、条件编译、共享辅助函数和间接影响无法仅靠文本差异完整推断。需要扩大覆盖时给 PR 添加 `ci:full` 标签，在 CI 路径过滤范围内触发完整 Rust 测试。移除标签后下一次提交恢复默认选择。差异不可用时保守回退 Full。
- 每天 UTC 02:40 和手动触发保留全平台全量。UTC 08:40、14:40、20:40 检查同一提交最近的定时 Rust 测试结果。六个分片和并发测试全部成功才跳过，失败或无法确认时重跑。查看 CI Timing 的 Rust Full 摘要及失败任务日志。
- main push 对根程序执行 `cargo check --locked --bins`，独立 crate 范围的提交执行所选 crate 检查。保留镜像发布和 Beta 的 main 状态门禁。Beta Train 打标签前仍要求 [Release E2E](../../.github/workflows/release-e2e.yml) 在候选版本上完成两个 runtime 任务的五组 Full。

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
