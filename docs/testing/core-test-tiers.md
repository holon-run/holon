# Rust 核心测试分层

五个编译组控制 `holon-runtime` 的编译内存。每组的 core 包含所有常规测试，full 额外编译大规模用例。两个层级都用 Cargo 和 libtest，每组两个测试线程。新测试默认进 core。独立 crate、应用、集成测试和 E2E 保留各自的选择规则。

## PR 如何选择

[选择器](../../scripts/ci_rust_selection.py) 先根据变更和依赖确定包、任务和编译组。PR 默认对选中的 runtime 组跑 core。以下规则只会把已选组提升到 full，多个变更取并集。每组只编译和执行一个层级。Detect changes 摘要列出计划，Rust Test 日志记录实际层级和用例数。

- 仅修改可精确归属的测试文件时，沿用已有窄选择，所属组跑 full。混合改动中，修改测试文件也会让相应组跑 full。
- 批量投递、任务结算、事件读取、记忆索引、存储和工作区等路径按 `RUNTIME_FULL_GROUPS` 提升对应组。该表记录大规模测试的直接依赖，不能替代跨模块回归验证。
- 无法取得变更、共享构建输入、CI 工作流、共享测试支持、数据库迁移、`holon-storage`、删除 runtime 文件等情况保留 full。输出缺失时默认 full，非法组名直接报错。
- push 沿用已有选择。每日定时和手动触发的 [CI](../../.github/workflows/ci.yml) 运行全量。Beta Train 打新标签前要求 [Release E2E](../../.github/workflows/release-e2e.yml) 成功。两个 Beta runtime 任务在同一次工作流中检出候选镜像对应的 SHA，独立于 E2E 的 harness_ref，运行五组 full。

## 测试归属

| 任务和组 | core 保留的检查 | full 追加的检查 |
| --- | --- | --- |
| lib-a · a | 命令、子任务和回复等待的 1、2、8、9 条边界，跨批次身份、恢复、共享回复、失败和取消 | 恢复与直接投递 64 条，16、17 条预积压及共享回复，17 条 provider 回退 |
| lib-b · b | 1,000 条事件的过滤、排序、解码和 SQLite 指令数。迁移对照 v80、功能边界前后与末版，覆盖所有旧分支的首末版本，检查重开和历史 | 10,000 和 50,000 条历史，所有中间迁移前缀分别与 v80 比对 |
| lib-a · c | 索引排空前后各 8 次工作区激活，走完目录、工作树、回退和退出的完整周期 | 排空前后各 16 次，重复验证水位不变 |
| lib-b · d | 4 个并发写入者各写 2 条 16 KiB 任务，检查全部落库 | 8 个写入者各写 40 条 |
| lib-a · e | 4 个独立命令和子任务结果共享元数据，验证未物化全部记录 | 同一断言覆盖 64 个任务 |

只有具备相同风险代表用例的扩展矩阵才放入 `#[cfg(not(holon_core_tests_only))] mod extended_tests`，保留原分片条件。共享断言放在父模块。保留唯一保护某项风险的回归测试，即使它运行很慢。不要用 `#[ignore]` 模拟分层。已有显式忽略项仍需按各自说明运行。

## 本地验证

在仓库根目录执行。直接调用 Cargo 默认 full。macOS 上涉及路径安全或工作树的测试需要临时目录不含符号链接，可设置 `TMPDIR=/private/tmp`。

```sh
# 比较已提交变更，查看各组计划
python3 scripts/ci_rust_selection.py plan origin/main

# 分别跑 a 组核心和全量
HOLON_TEST_TIER=core HOLON_LIB_TEST_SHARD=a cargo test --locked --manifest-path crates/holon-runtime/Cargo.toml --lib -- --test-threads=2
HOLON_LIB_TEST_SHARD=a cargo test --locked --manifest-path crates/holon-runtime/Cargo.toml --lib -- --test-threads=2

# 跑五组 full，不重复执行应用测试
CI_RUNTIME_TESTS_ONLY=true HOLON_TEST_TIER=full make test-shard SHARD=lib-a
CI_RUNTIME_TESTS_ONLY=true HOLON_TEST_TIER=full make test-shard SHARD=lib-b

# 逐组编译并对照真实清单，不执行测试
python3 scripts/ci_test_shards.py verify-tiers a b c d e
```

[分片脚本](../../scripts/ci_test_shards.py) 在枚举和执行时使用同一层级。核对时 core 必须非空且恰好等于 full 去掉 `extended_tests` 中的测试。该检查无法识别两边同时丢失的测试，分层时还需对照变更前的清单、重命名和忽略状态。
