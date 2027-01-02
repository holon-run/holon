---
title: CLI 参考
summary: 按任务查找 CLI 命令、参数和示例。命令树基于 v0.61.0。
order: 10
---
<!-- maintenance: regenerate from `holon --help` output when commands change. Last regenerated against v0.61.0. -->

# CLI 参考

运行 `holon --help` 查看已安装版本的命令和全局选项。要查子命令的参数，运行 `holon <COMMAND> --help`。

| 任务 | 参考页 |
|---|---|
| 创建、运行 Agent，发送消息或查看输出 | [Agent](./cli-agents.md) |
| 查看队列、跟踪后台任务或设置定时器 | [任务、队列与定时器](./cli-tasks.md) |
| 切换工作区或创建工作树 | [工作区与工作树](./cli-workspace.md) |
| 绑定连接器、调用工具或订阅事件 | [连接器、事件与收件箱](./cli-connectors.md) |
| 连接远程运行时、管理 daemon 或启动 HTTP 服务 | [运行时、daemon 与连接配置](./cli-runtime.md) |
| 切换模型、配置凭据或检索记忆 | [模型、配置与记忆](./cli-models.md) |

脚本编写指导、稳定性级别和支持策略见
[CLI 稳定性策略](/zh-CN/reference/cli-stability-policy.md)和
[CLI 契约清单](/zh-CN/reference/cli-contract-inventory.md)。
## 命令树

```text
holon (v0.61.0)
├── context      显示本次 CLI 调用的声明式调用方上下文
├── commands     显示机器可读的 CLI 命令元数据
├── profile      管理命名远程连接配置文件
│   ├── add      添加一个命名远程连接配置文件
│   ├── list     离线列出内置 `local` 与已配置的连接配置文件
│   ├── show     离线查看单个连接配置文件的元数据
│   ├── check    探测目标连通性、认证与能力
│   ├── remove   删除连接配置文件并清除其本地会话
│   └── pair     通过隐藏输入的配对链接配置新连接文件
├── login        为远程 OIDC 配置文件认证（回环或 `--device`）
├── whoami       查询所选配置文件对应的服务器真实身份
├── logout       吊销所选配置文件的 Holon Session 并清除本地副本
├── docs         离线阅读随二进制嵌入的版本化 Holon 操作手册
├── serve        启动 HTTP 控制平面服务
├── onboard      交互式配置向导或对密钥安全的诊断
├── daemon       后台 daemon 生命周期
│   ├── start    启动 daemon
│   ├── prepare-update 停止 daemon 且不改变期望的自启状态
│   ├── stop     停止 daemon
│   ├── status   查看 daemon 状态
│   ├── quarantine 离线读取最近记录的启动隔离报告
│   ├── validate-startup 离线校验启动兼容性
│   ├── restart  重启 daemon
│   └── logs     查看 daemon 日志
├── config       运行时配置
│   ├── get      读取配置键
│   ├── set      写入配置键
│   ├── unset    删除配置键
│   ├── providers 提供商管理
│   │   ├── headers 在不覆盖其他设置的情况下管理非敏感静态请求头
│   │   │   ├── set   设置提供商或端点的静态请求头
│   │   │   └── unset 移除提供商或端点的静态请求头
│   │   ├── set    添加/更新提供商
│   │   ├── get    显示提供商
│   │   ├── list   列出所有提供商
│   │   ├── remove 删除提供商
│   │   └── doctor 提供商凭据检查
│   ├── credentials 凭据存储
│   │   ├── set    存储凭据
│   │   ├── list   列出已存储的凭据
│   │   ├── remove 删除凭据
│   │   ├── import 从外部 CLI 导入凭据
│   │   └── oauth  OAuth 凭据流程
│   │       ├── login    完成认证并存储 OAuth 凭据 profile
│   │       ├── start    启动无头 PKCE OAuth 登录会话
│   │       ├── complete 完成无头 PKCE OAuth 登录会话
│   │       ├── refresh  刷新 OAuth 凭据 profile
│   │       └── logout   删除本地 OAuth profile 与待完成的登录会话
│   ├── connector  管理连接器实例与绑定（别名：mcp）
│   │   ├── add            注册或替换连接器实例
│   │   ├── sync           物化公开的工具与事件 schema
│   │   ├── list           列出已配置的连接器实例
│   │   ├── show           显示连接器实例及其绑定
│   │   ├── enable         启用连接器实例
│   │   ├── disable        停用连接器实例
│   │   ├── approve-launch 批准或撤销启动 MCP stdio 包命令
│   │   ├── remove         删除连接器实例、其绑定与 schema 缓存
│   │   ├── bind           授予 Agent 整个连接器的访问权限
│   │   ├── unbind         撤销 Agent 对整个连接器的访问权限
│   │   ├── catalog        列出目录中发布的连接器包
│   │   ├── install        下载并校验目录包到本地包仓库
│   │   ├── import         将自定义 OpenAPI 3 文档导入自定义包仓库
│   │   ├── export         导出已安装包的无密定义文件
│   │   ├── installed      列出本地已安装的连接器包
│   │   ├── uninstall      在无实例引用后删除已安装的包
│   │   ├── upgrade        显示包实例的升级差异；用 --confirm 提交
│   │   └── rollback       将包实例切回已安装的旧版本
│   ├── models  模型目录与发现
│   │   ├── list    列出可用模型
│   │   └── refresh 刷新某提供商已发现的模型
│   ├── migrate-model-routes  查看/改写旧的模型选择
│   ├── list     列出当前全部配置
│   ├── schema   显示所有配置键的类型和默认值
│   └── doctor   完整系统健康检查
├── prompt       向 Agent 发送提示词（轻量）
├── tail         读取最近的 brief 或有界 Agent 进度
├── transcript   显示对话记录
├── events       读取稳定的运行时事件信封
│   ├── tail     拉取一页有界的事件信封
│   └── stream   以换行分隔 JSON 流式输出事件信封
├── queue        检查并管理待处理的 Agent 队列条目与处置记录
│   ├── messages     按派发顺序列出待处理队列条目（仅元数据）
│   ├── inspect      检查一条待处理队列消息并附带诊断信息
│   ├── promote      把待处理消息提升到 `next` 优先级类的队首
│   ├── inject       请求在当前打开的回合安全点注入
│   ├── discard      丢弃一条待处理消息（operator 输入需要 `--confirm`）
│   ├── dispositions 列出已结算的降级或死信队列处置记录
│   └── dead-letter  管理死信队列条目
│       └── ack      确认一条死信队列条目
├── task         把命令作为后台任务运行
│   ├── list     列出任务
│   ├── run      把命令作为受管后台任务运行
│   ├── status   显示任务生命周期状态
│   ├── input    向任务发送文本输入
│   └── stop     停止任务
├── work-item    查看和管理 WorkItem
│   ├── list     列出 WorkItem
│   ├── get      显示 WorkItem
│   ├── create   创建 WorkItem
│   ├── pick     把 WorkItem 选为当前焦点
│   ├── update   更新 WorkItem
│   └── complete 完成 WorkItem
├── timer        创建、列出、暂停、恢复、编辑或取消定时器
│   ├── create   创建延时或周期性定时器
│   ├── list     列出活跃定时器
│   ├── get      按 id 显示单个定时器
│   ├── pause    暂停定时器
│   ├── resume   恢复已暂停的定时器
│   ├── edit     编辑定时器标题或触发指令
│   └── cancel   取消活跃定时器
├── control      [已废弃] 请改用 `holon agent start|stop|abort`
├── agent        Agent 管理
│   ├── list     列出所有 Agent
│   ├── get      显示规范 Agent 详情
│   ├── status   显示 Agent 状态
│   ├── create   创建新 Agent
│   ├── rename   重命名公开自属 Agent
│   ├── repair   重试创建后未完成的引导步骤
│   ├── start    启动 Agent
│   ├── stop     停止 Agent
│   ├── delete   永久删除 Agent 及其数据
│   ├── deletion-repair 检查或显式修复历史删除悬置
│   ├── deletions 列出已停止的身份删除任务，或查看/重试保留的删除资源
│   ├── abort    中止当前运行
│   ├── reset-callback [兼容] 轮换 Agent 的外部触发器回调
│   ├── trigger  管理 Agent 的外部触发器入口（url/status/rotate/revoke）
│   │   ├── url     获取或按需创建默认外部触发器的唤醒 URL
│   │   ├── status  输出脱敏后的外部触发器状态
│   │   ├── rotate  轮换默认外部触发器
│   │   └── revoke  吊销默认或指定的外部触发器
│   ├── model    按 Agent 的模型配置
│   │   ├── get  获取 Agent 模型覆盖
│   │   ├── set  设置 Agent 模型覆盖
│   │   └── clear 清除 Agent 模型覆盖
│   ├── acp-model 查看或配置 ACP Agent 的 harness 模型与思考级别
│   │   ├── get     查看 ACP Agent 的当前模型、思考级别与可选值
│   │   ├── set     为 Agent 设置 ACP harness 模型和/或思考级别覆盖
│   │   ├── clear   清除 Agent 的 ACP 模型和/或思考级别覆盖
│   │   └── refresh 探测 Agent 的 ACP harness profile 以刷新缓存的模型与思考级别可选值
│   ├── send     以调用方 Agent 身份向另一个 Agent 发送直接消息
│   ├── invoke   调用现有 Agent，或创建并调用受监管子 Agent
│   └── enqueue  为 Agent 入队一条内部后续消息
├── inbox        读取并确认 Agent 的收件箱条目
│   ├── status   显示收件箱水位线、未读总量与绑定健康状态
│   ├── read     读取单条收件箱条目或分页浏览条目
│   ├── context  读取同一已记录会话中某个位置前后的条目
│   ├── lookup   按单个精确业务键查找已保留的投递（只读）
│   ├── ack      按条目 ID 或位置上限确认条目
│   ├── webhook  管理专用收件箱 Webhook 能力绑定
│   │   ├── url     输出 Webhook 能力 URL（幂等确保存在）
│   │   ├── list    列出脱敏后的 Webhook 绑定（不含 token）
│   │   ├── rotate  轮换 Webhook token 并输出新 URL
│   │   └── revoke  吊销 Webhook 绑定
│   ├── sub      管理向该 Agent 收件箱投递事件的 MCP 事件订阅
│   │   ├── add     开启或幂等恢复一条 MCP 事件订阅
│   │   ├── list    列出该 Agent 的 MCP 事件订阅
│   │   ├── status  显示单条 MCP 事件订阅的状态与健康信息
│   │   ├── doctor  只读诊断 MCP 事件订阅的健康状况
│   │   └── remove  移除一条 MCP 事件订阅
│   ├── subscribe 开启或幂等恢复一条 MCP 事件订阅（`sub add` 的快捷写法）
│   ├── follow    列出连接器的 follow 模板或将其展开为 inbox 订阅
│   └── follow-pr 创建或恢复单 PR 窄订阅以跟进 GitHub pull request（需要 connector access）
├── connector    发现并调用由宿主托管的连接器工具（别名：mcp）
│   ├── list     列出绑定到 Agent 的连接器实例
│   ├── tools    列出已绑定连接器上暴露的工具
│   ├── call     通过 runtime 宿主调用已暴露的工具
│   ├── sessions 列出连接器当前活跃的池化 MCP 会话
│   ├── session  管理单个连接器 MCP 会话
│   │   └── kill 按会话键终止一个活跃的池化 MCP 会话
│   └── restart-sessions 驱逐池化 MCP 会话并重启该连接器的活跃订阅 worker
├── skills         管理 skill
│   ├── catalog    列出 Skill Library 目录
│   ├── add        向库中添加 skill
│   ├── remove     从库中删除 skill
│   ├── check      检查库一致性
│   ├── reconcile  按 lock 文件对齐库
│   ├── list       列出 Agent 已启用的 skill
│   ├── enable     为 Agent 启用 skill
│   ├── disable    为 Agent 禁用 skill
│   ├── update     从远程源拉取并更新 skill
│   ├── refresh    重新扫描本地根目录
│   ├── install    [已废弃] 兼容别名
│   └── uninstall  [已废弃] 兼容别名
├── template       只读查询 Agent 模板目录
│   ├── catalog    列出可见模板目录
│   └── show       显示单个模板的完整详情
├── run          单次 Agent 交互
├── solve        处理 GitHub issue 或类似目标
├── workspace    工作区管理（status、switch、list、repair、attach、exit、detach、worktree）
│   ├── list     列出绑定或可见的 daemon 工作区登记
│   ├── repair   修复一条未被引用的旧工作区登记
│   ├── attach   附加到已有工作区
│   ├── exit     退出当前工作区
│   ├── detach   从工作区分离
│   ├── status   查看目标 Agent 的工作区状态
│   ├── switch   切换目标 Agent 的活动工作区投影
│   └── worktree 受管 Worktree 操作
│       ├── list     查看受管 Worktree 摘要
│       ├── create   创建或安全复用受管 Worktree
│       └── remove   移除一条已登记的 Worktree
├── tui          启动交互式终端 UI
├── memory       搜索运行时记忆来源并按引用读取内容
│   ├── search   搜索运行时记忆来源
│   └── get      按 source_ref 读取有界记忆内容
├── memory-index 记忆索引管理
│   └── rebuild  重建记忆搜索索引
├── models-dev   models.dev 快照刷新、校验与审计
│   ├── refresh  拉取快照并重新生成产物
│   ├── validate 校验检入的快照和产物
│   └── audit    按快照审计提供商映射
├── debug        调试工具
│   ├── prompt   调试模式提示词
│   ├── latency  显示延迟指标
│   ├── performance  显示性能指标
│   ├── trace    按 id 或搜索查看端到端 trace
│   ├── runtime-db   运行时数据库审计、保留与维护
│   │   ├── agent-relations 报告或回填规范 Agent 关系记录
│   │   ├── audit    审计运行时数据库不变式
│   │   ├── retention 对历史数据库记录执行保留清理
│   │   ├── compact  压缩运行时数据库
│   │   ├── wait-final-brief-publication 准备或应用 WaitFor final 简报关联修复
│   │   ├── turn-settlement 审计或应用针对历史终端 Turn 结算的指纹隔离修复
│   │   └── conversation-input-assignment-rollback 预检或回滚 v66 修复标记
│   ├── scheduler-recovery  查看/应用调度器恢复
│   └── scheduler-fixture 生成调度器夹具数据
└── help         打印帮助
```

> **注意：** 本参考基于仓库中检入的 CLI 快照维护。如果你运行的是从 `main`
> 构建的源码版本，部分命令或参数可能不同。请始终用 `holon --help` 和
> `holon <COMMAND> --help` 查看你所安装版本的实时命令参考。

## 常见工作流

- <a id="agent-输出观测"></a>[Agent 输出观测](./cli-agents.md#agent-输出观测)

- <a id="连接配置文件与远程-cli"></a>[连接配置文件与远程 CLI](./cli-runtime.md#连接配置文件与远程-cli)
- <a id="单次快速调用"></a>[单次快速调用](./cli-agents.md#单次快速调用)
- <a id="创建并使用-agent"></a>[创建并使用 Agent](./cli-agents.md#创建并使用-agent)
- <a id="模板目录"></a>[模板目录](./cli-agents.md#模板目录)
- <a id="agent-查询关系过滤与血缘树"></a>[Agent 查询：关系过滤与血缘树](./cli-agents.md#agent-查询关系过滤与血缘树)
- <a id="agent-生命周期"></a>[Agent 生命周期](./cli-agents.md#agent-生命周期)
- <a id="agent-间消息调用与内部入队"></a>[Agent 间消息、调用与内部入队](./cli-agents.md#agent-间消息调用与内部入队)
- <a id="模型选择"></a>[模型选择](./cli-models.md#模型选择)
- <a id="modelsdev-提供商映射"></a>[models.dev 提供商映射](./cli-models.md#modelsdev-提供商映射)
- <a id="记忆检索与来源读取"></a>[记忆检索与来源读取](./cli-models.md#记忆检索与来源读取)
- <a id="记忆索引管理"></a>[记忆索引管理](./cli-models.md#记忆索引管理)
- <a id="调试与运维工具"></a>[调试与运维工具](./cli-runtime.md#调试与运维工具)
- <a id="daemon-管理"></a>[Daemon 管理](./cli-runtime.md#daemon-管理)
  - <a id="机器可读输出"></a>[机器可读输出](./cli-runtime.md#机器可读输出)
- <a id="初始化配置"></a>[初始化配置](./cli-models.md#初始化配置)
- <a id="配置查看"></a>[配置查看](./cli-models.md#配置查看)
- <a id="离线内置手册"></a>[离线内置手册](./cli-models.md#离线内置手册)
- <a id="凭据设置"></a>[凭据设置](./cli-models.md#凭据设置)
- <a id="连接器配置"></a>[连接器配置](./cli-connectors.md#连接器配置)
- <a id="连接器包"></a>[连接器包](./cli-connectors.md#连接器包)
- <a id="自定义提供商"></a>[自定义提供商](./cli-models.md#自定义提供商)
- <a id="http-服务端"></a>[HTTP 服务端](./cli-runtime.md#http-服务端)
- <a id="队列管理"></a>[队列管理](./cli-tasks.md#队列管理)
- <a id="后台任务"></a>[后台任务](./cli-tasks.md#后台任务)
- <a id="workitem"></a>[WorkItem](./cli-tasks.md#workitem)
- <a id="定时器"></a>[定时器](./cli-tasks.md#定时器)
- <a id="workspace-管理"></a>[Workspace 管理](./cli-workspace.md#workspace-管理)
- <a id="事件"></a>[事件](./cli-connectors.md#事件)
- <a id="agent-收件箱"></a>[Agent 收件箱](./cli-connectors.md#agent-收件箱)
- <a id="连接器工具"></a>[连接器工具](./cli-connectors.md#连接器工具)
- <a id="终端-ui"></a>[终端 UI](./cli-runtime.md#终端-ui)
- <a id="多轮任务"></a>[多轮任务](./cli-tasks.md#多轮任务)

## 关键参数参考

- <a id="holon-run-参数"></a>[`holon run` 参数](./cli-agents.md#holon-run-参数)
- <a id="holon-serve-参数"></a>[`holon serve` 参数](./cli-runtime.md#holon-serve-参数)
- <a id="holon-daemon-start-参数"></a>[`holon daemon start` 参数](./cli-runtime.md#holon-daemon-start-参数)
- <a id="holon-agent-create-参数"></a>[`holon agent create` 参数](./cli-agents.md#holon-agent-create-参数)
- <a id="holon-solve-参数"></a>[`holon solve` 参数](./cli-agents.md#holon-solve-参数)

## 另见

- [配置参考](/zh-CN/reference/configuration.md) — 配置键与凭据管理
- [HTTP 控制平面](/zh-CN/reference/http-control-plane.md) — HTTP API 设计理念
- [入门指南](/zh-CN/getting-started/first-agent.md) — 配置教程
- [指南](/zh-CN/guides/) — 面向任务的工作流与验证步骤
