# Rust 核心测试分层提案

基线为 `f170aaf4c`。PR 只展示计划，实际 CI 仍在所选组运行全量测试。核心层可在本地显式启用，发布门禁保持不变。继续使用 Cargo 和 libtest。[nextest 试点结论](https://github.com/holon-run/holon/issues/4273#issuecomment-7667060050) 留待分层后复评。

## 查看预览

涉及 Rust 的 PR 在 Detect changes 的步骤摘要里展示已选 runtime 组、建议层级和原因。建议只写入日志和摘要，不传给执行任务。本地用 `python3 scripts/ci_rust_selection.py plan origin/main` 比较已提交的 HEAD 和基线。标准输出仍是现有的 CI 选择结果，建议写入标准错误。

- 当前只为三个生产文件预览缩减。修改 `runtime/agent_summary_read.rs` 或 `host/agent_list_read.rs` 时，a 与 d 组全量，以覆盖 runtime 和 host 两端的读取。修改 `x_search.rs` 时，a、c、d 组全量，包含运行时调度、工具和配置。路径均相对 `crates/holon-runtime/src`。
- 根包 CLI、control 分片直接拥有的集成测试入口变动时，这些独立测试目标仍正常执行。只改此类入口时可预览全部 runtime 组为核心。共享夹具和未识别改动仍建议全量。
- 可在本地运行 `HOLON_TEST_TIER=core HOLON_LIB_TEST_SHARD=a cargo test --locked --manifest-path crates/holon-runtime/Cargo.toml --lib -- --list`。去掉 `-- --list` 可执行该组核心测试。去掉 `HOLON_TEST_TIER=core` 可对照默认全量模式。

## 先试 holon-runtime

[最近一次全量 Rust 分片记录](https://github.com/holon-run/holon/actions/runs/49061921863) 中，Linux runtime 的五份清单共 5,380 个唯一测试名，含忽略项。编译组决定内存边界，测试层级决定每组编译哪些测试。保留现有两个并行 job 和五组归属。

| Job | 编译组 | 清单条目 | 测试执行秒数 |
| --- | --- | ---: | ---: |
| lib-a | a，runtime | 2,374 | 1,317 |
| lib-a | c，工具等 | 255 | 61 |
| lib-a | e，事务与结算 | 451 | 391 |
| lib-b | b，其他 runtime_db | 1,435 | 1,348 |
| lib-b | d，host 等 | 865 | 631 |

a 和 b 占上述执行时间之和约 71%。首次试点选择该次 CI 中超过 60 秒且可独立验证较小规模的两组场景。跨版本迁移回归继续留在核心层。只有显式选择 core 时才跳过以下扩展用例。

| 组 | 核心层保留的行为 | 全量额外覆盖 |
| --- | --- | --- |
| a，`input_consumption_p1::recovery_batching` | 命令任务与子任务的 1、2、8、9 条恢复投递，直接投递 9 条跨批次，忙碌时退避和精确等待者。验证每个结果身份、队列清空和结算 | 直接投递、恢复投递分别跑到 64 条扫描边界 |
| b，`current_read_writes_tests::event_page` | 1,000 条事件下检查不筛选、稀疏匹配、无匹配，保留顺序、解码行数、排序次数和 SQLite 指令数对照 | 同一断言覆盖 10,000 和 50,000 条历史 |

修改批量投递、恢复、事件读取、索引或上述测试时，继续按现有规则全量验证相关组。
本地用 `python3 scripts/ci_test_shards.py verify-tiers a b` 依次编译每组的 full 和 core 并比较真实清单。核心清单必须非空且恰好等于全量清单去掉 `extended_tests` 子模块。该检查不运行测试，也不能发现两边同时丢失的测试。分层时仍应对照改动前的全量清单，明确拆分和重命名关系，核对忽略状态。

## 标记规则

- 新测试默认核心。明确保留入队与去重、唤醒与中断恢复、Task 结算、权限隔离、提交与回滚、兼容性及数据完整性的关键回归。唯一保护某项风险的用例即使很慢也留在核心。
- 只把有同一风险代表用例的扩展矩阵、长历史及规模变体移入独立测试子模块。评审时给出保留的核心测试名、额外覆盖、强制全跑的变更范围和耗时证据。共享 fixture 留在两种模式都能访问的位置。宿主依赖和执行时长均不能单独决定层级。
- 根包和 runtime 的共享构建脚本支持 `HOLON_TEST_TIER=core|full`。未设置时为 full，非法值报错。已注册 check-cfg 和 rerun-if-env-changed。后续只对审核过的 runtime 测试模块使用下列条件，保留父模块的分片条件。生产代码、依赖 feature、线程数和重试策略不变。

```rust
#[cfg(all(test, not(holon_core_tests_only)))]
mod extended_tests;
```

不用 `#[ignore]` 标记扩展测试。普通本地测试、定时和手动全量默认包含它们。保留原有显式 opt-in 与 doctest 入口。

## 每个编译组只选择一次

先用 [现有依赖选择器](../../scripts/ci_rust_selection.py) 确定受影响的包及任务，再为已选择的 runtime 组指定层级。首期仅对已验证归属的路径启用缩减。对同一组取所有变更要求的最高层级，full 已包含 core。[分片脚本](../../scripts/ci_test_shards.py) 的枚举和执行必须使用相同环境。

| 变更或事件 | 目标行为 |
| --- | --- |
| 只改能精确归属的测试文件，包括扩展测试 | 保留现有窄选择，所属组 full，确保新回归实际执行 |
| 已审核的 runtime 生产路径 | 直接及间接受影响的组 full，其余已选组 core。初期没有证据时按全量处理 |
| 只改独立 crate 的内部测试，或只改 CLI | 沿用现有专用路径，不额外启动 runtime 全套 |
| 共享夹具、跨组边界不明、持久化格式、授权、Cargo 依赖、CI 选择器变动或 diff 缺失 | 保守选择全量。选择器损坏且无法构造全量计划时阻断 |
| main push | 保留现有按路径构建和特定测试文件例外 |
| 定时、手动全量及 Beta 候选验证 | 显式 full，忽略 PR 的缩减选择 |

不能从测试属于 b 组推断修改数据库只影响 b 组。评审小范围路径到受影响组的映射，避免逐用例白名单。生成计划应解释每组选择原因。独立 crate、集成测试、Docker 及现有必需 E2E 暂时不改。

## 验收和发布

1. **先记录计划，保持全量执行。** 用真实 PR 回放分类，测试纯测试变更、共享夹具、未知路径、多组取并集、非法参数和漏选。明确哪些 PR 实际会省时间。
2. **小范围对照。** 同一 SHA、平台和 feature 下逐组比较 libtest 清单。核心必须非空且为全量子集，差集只能来自审核过的扩展模块。核对迁移前后名称映射、忽略状态、组间重复与失败传播。分别注入核心错误和扩展错误，确认普通 PR 与相关变更的选择正确。无需在受限 runner 上链接一个无分片大二进制。
3. **先补 Beta 验证再减少 PR 覆盖。** 现有 [Beta 预检](../../.github/workflows/beta-train.yml) 保留。新增检查须核对受信工作流、候选 SHA、full 模式、必需任务成功和清单完整性。相同 SHA 的定时或手动全量可复用。缺失时固定候选提交补跑，不能随 main 漂移。失败、取消、缺组或证据不匹配均不打标签。文档变更继承的 push 结果只满足原有构建检查。继续要求 Release E2E。
4. **再切 PR 默认。** 比较冷暖构建、各组编译和测试时间、峰值 RSS、整条 PR 关键路径及 runner 总时长。同步检查 Rust build 的全目标编译成本。若缺测、资源超限或关键路径没有实质改善，恢复 full。单独评估是否减少编译组。
