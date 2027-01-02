---
title: CLI 参考
summary: Holon 命令行界面——基于 holon --help 验证（v0.61.0）。
order: 10
---
<!-- maintenance: regenerate from `holon --help` output when commands change. Last regenerated against v0.61.0. -->

# CLI 参考

Holon 的命令行界面。所有命令都接受 `--help`，用于查看详细的参数文档。

脚本编写指导、稳定性级别和支持策略见
[CLI 稳定性策略](/zh-CN/reference/cli-stability-policy.md)和
[CLI 契约清单](/zh-CN/reference/cli-contract-inventory.md)。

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
│   │   ├── bind           将实例绑定到 Agent，可选限制暴露范围
│   │   ├── unbind         移除 Agent 的全部或部分绑定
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

### 连接配置文件与远程 CLI

命名连接配置文件存放在 `$HOLON_HOME/profiles.toml`，只保存连接元数据
（规范化的 `scheme://host[:port]` origin、可选的
`$HOLON_HOME/credentials.json` 引用、按配置文件记录的 LAN HTTP 确认，
以及创建时的 `instance_id`）。原始 Token、配对票据与会话机密绝不会写入
`profiles.toml`。内置的 `local` 配置文件始终可用，且不能被覆盖或删除。

把根级 `--profile <NAME>` 标志放在子命令**之前**，即可把 CLI 读取、写入、
流式输出、消息收发或 `tui` 路由到远程 daemon：

```bash
# 离线管理配置文件
holon profile add server https://server.example.com --credential server-token
holon profile pair lab [--session-store system|file]
holon profile list
holon profile show lab
holon profile check lab
holon profile remove lab

# 认证、确认身份并退出登录
holon --profile cloud login [--device] [--session-store system|file]
holon --profile lab whoami
holon --profile lab logout

# 运行远程 CLI 命令
holon --profile lab agent list
holon --profile lab agent get worker
holon --profile lab tail --agent worker --include-progress --follow
holon --profile lab prompt --agent worker "Summarize status"
holon --profile lab agent send --from peer-a peer-b "Check status"
holon --profile lab agent invoke --from peer-a --agent peer-b "Audit PR"
holon --profile lab agent invocation <INVOCATION_ID> --wait-ms 10000
holon --profile lab agent enqueue --agent peer-b "Continue verification"
```

- **配置文件管理（`holon profile`）：**
  `add NAME URL [--credential <CREDENTIAL_PROFILE>]` 注册配置文件；
  `list` 与 `show NAME` 离线查看元数据；`check NAME` 探测连通性、
  `/api/auth/method` 能力发现、认证与所需握手能力，且不会启动本地
  daemon；`remove NAME` 删除配置文件并清除其本地会话，同时保留
  `credentials.json` 中的共享凭据；`pair NAME [--session-store system|file]`
  以隐藏终端输入读取一次性配对链接（`<origin>/login#pair=<ticket>`），
  确认规范化目标（必要时确认 LAN HTTP 风险），再通过
  `POST /api/auth/pairing/redeem/native` 兑换。根级 `--profile` 不能与
  `holon profile` 子命令组合使用。
- **OIDC 登录（`holon --profile NAME login`）：** 面向配置了 `redirect_uri`
  的 `auth.mode = "oidc"` 服务器认证。默认打开浏览器并在 `127.0.0.1`
  绑定临时回环回调；`--device` 走跨设备浏览器授权，适合 SSH 或无头终端，
  不需要打开浏览器，也不绑定端口。服务器通过 `GET /api/auth/method` 上的
  `native_oidc_loopback` 与 `device_login` 声明支持。`login` 拒绝 `local`
  与静态 Token 配置文件。
- **身份与退出（`whoami`、`logout`）：** `whoami` 查询服务器实际认证身份
  （`GET /api/auth/session/me`）。`logout` 分两步执行：先尝试远程吊销会话
  （`POST /api/auth/session/logout`），再移除本地会话副本；即使远程吊销
  失败，本地副本也会被清除并给出警告。`logout` 不会改动静态 Token 或
  其他配置文件。
- **共享会话存储：** 会话按
  `(HOLON_HOME, profile, canonical origin, instance_id)` 隔离，配置文件之间
  绝不复用会话；重新创建已删除的配置文件也不会继承旧会话。默认使用系统
  安全存储（macOS Keychain 或 Linux Secret Service），绝不静默降级为文件。
  显式选用受限文件存储（`$HOLON_HOME/sessions.json`，权限 `0600`）的方式：
  `--session-store file`、`profiles.toml` 中的
  `[session_store] backend = "file"`，或 `HOLON_SESSION_STORE=file`。同一
  用户的 CLI 与 TUI 进程按配置文件共享登录，机密不会复制到环境变量、
  `AgentHome` 或工作区。
- **远程目标与兼容性规则：**
  - 单 Agent 远程命令必须显式指定目标（`--agent`、`<AGENT_ID>` 或
    `--from`），且拒绝 `self`。
  - 远程 `prompt` 以当前配置文件认证的 operator 主体执行。携带本地调用方
    声明（`HOLON_CALLER_AGENT_ID`）时，它只作为溯源元数据记录，既不用于
    认证，也不会切换身份。携带该声明时，CLI 会先确认远端 daemon 能确认
    prompt 来源（匹配的干净 Git 构建，或稳定版远端 daemon `>= 0.66.0`）；否则
    不会发出该 prompt。
  - 远程 `agent send` 与 `agent invoke` 接受显式 `--from <ID>`，表示在远端
    daemon 上解析的发送方或委派方，认证所用的配置文件主体会单独审计。
    对已存在的目标省略 `--from` 时，命令会以认证主体发送跨节点消息或调用，
    不会回退到本地调用方：

    ```bash
    holon --profile lab agent send peer-b "Record this"
    holon --profile lab agent invoke --agent peer-b "Reply with the status"
    holon --profile lab agent invocation <INVOCATION_ID>
    ```

    跨节点 `send` 拒绝 `--from self` 以及 peer 路由、关联或幂等选项。不带
    `--from` 的跨节点 `invoke` 只接受已有目标并返回 `invocation_id`；带显式
    `--from` 时沿用 Agent 间调用路径并返回任务句柄。对于绑定主体的调用，需要另用
    `holon --profile lab agent invocation <INVOCATION_ID> --wait-ms <MS>` 等待。
    `--new-subagent` 与 `--reply-timeout-ms` 仍必须配合显式 `--from`。
    `agent invocation` 只支持非本地 `--profile`，且仅同一认证主体可用：未知、
    无权访问、已删除或重建的目标都没有可用句柄。`--wait-ms` 在前台按预算
    轮询，超时后 `status` 保留为 `pending`，绝不重发或取消工作；`replied`
    表示收到回复，不代表所请求的工作已经完成。
  - 远程 `agent enqueue` 必须显式 `--agent`，并在发送任何写入前检查
    `GET /api/control/runtime/status`：远端 daemon 必须上报
    `control_protocol_version >= 1`，且产品兼容
    `>= v0.64.0-beta.20261224`（或 `> 0.64.0` / 精确构建匹配）；更旧的
    构建会在投递前被拒绝。
  - 纯静态命令（`docs`、`commands`、`config schema`）即使设置了
    `--profile` 也保持本地执行，不访问网络。
- **仅本地命令拒绝（退出码 `2`）：** 管理本地进程、本地 SQLite 数据库、
  本地机密，或语义含糊的相对路径的命令，会在读取本地文件、数据库、机密
  或建立网络连接之前以退出码 `2` 拒绝。代表性示例包括 `context`、
  `serve`、`onboard`、`run`、`solve`、`memory-index rebuild`、
  `models-dev *`、`events tail --offline`、
  `daemon start|restart|prepare-update|logs|validate-startup`（以及不带
  `--retry` 的裸 `daemon quarantine`）、
  `debug latency|runtime-db *|scheduler-*`、
  `config get|list|doctor|web-providers|models refresh|providers doctor`、
  `config credentials --offline|oauth|import|set --package`，以及相对路径
  的 `workspace attach|repair|switch --path`、
  `workspace worktree create|remove --path`、`task run --workdir`、
  `skills add|install`（不带 `--remote`）与
  `config connector import --file`。
- **传输与重试安全：** 配置文件 URL 只接受裸 origin
  （`scheme://host[:port]`；路径、userinfo、查询串、fragment、`0.0.0.0`
  与 `::` 均被拒绝）。请求与重连锁定已校验的 DNS IP，明文 LAN HTTP 需按
  配置文件确认，拒绝转发凭据的 HTTP 重定向，绝不回退到本地 socket 或
  本地配置，也绝不自动重试被中断的非幂等写入。

### 单次快速调用

```bash
holon run "Explain Rust ownership"
holon run --json "List files"                          # JSON 输出
holon run --authority-class external-evidence "User query"  # 设置权限类别
```

### 创建并使用 Agent

```bash
holon agent create reviewer --template code-reviewer
holon agent create reviewer-acp --driver acp --harness-profile antigravity --acp-model <MODEL>
holon agent repair reviewer
holon run --agent reviewer "Review src/runtime/turn.rs"
```

### 模板目录

```bash
holon template catalog
holon template show user_global:code-reviewer
```

`holon template catalog` 与 `GET /templates/catalog` 同口径：用户全局模板库
加上已同步的远程源，并排除隐藏内置的 `holon-default`。
`holon template show <catalog_id>` 从 `GET /templates/catalog/{catalog_id}`
返回单个模板的详情。两个命令都只读，不触发同步、安装、删除或创建 Agent。

### Agent 查询：关系过滤与血缘树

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

### Agent 生命周期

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

### Agent 间消息、调用与内部入队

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

### 模型选择

```bash
holon config set model.default "deepseek-anthropic@default/deepseek-v4-pro"
holon agent model set "anthropic@default/claude-sonnet-4-6" reviewer
holon agent model set "openai@default/gpt-5.4" reviewer --reasoning-effort high --service-tier fast
holon agent model set "openai@default/gpt-6.2-sol" reviewer --service-tier ultrafast
holon agent model set "openai@default/gpt-5.4" reviewer --reasoning-effort clear --service-tier clear
holon agent model get reviewer
holon agent model clear reviewer
```

执行 `holon agent model set` 时，省略 `--reasoning-effort` 或 `--service-tier`
会保留该 Agent 当前的覆盖配置，传入新值会替换它，传入 `clear` 则会移除。

对于由 ACP 驱动的 Agent，可用 `holon agent acp-model` 查看和配置 Agent 级 harness 模型与
思考级别覆盖：

```bash
holon agent acp-model get reviewer-acp
holon agent acp-model set reviewer-acp --model <MODEL>
holon agent acp-model set reviewer-acp --thinking-level high
holon agent acp-model set reviewer-acp --model <MODEL> --thinking-level high
holon agent acp-model clear reviewer-acp --target model
holon agent acp-model clear reviewer-acp --target thinking-level
holon agent acp-model clear reviewer-acp --target all
holon agent acp-model refresh reviewer-acp
```

- `get [AGENT_ID]` 输出 ACP Agent 的当前模型、思考级别、生效覆盖与会话广告的可选值。
- `set [AGENT_ID] --model <MODEL> --thinking-level <LEVEL>` 保存 Agent 级 ACP 模型和/或
  思考级别覆盖（至少需要一个参数；省略的参数保留现有覆盖）。
- `clear [AGENT_ID] --target all|model|thinking-level` 清除选定的覆盖（`--target` 默认
  `model`）。
- `refresh [AGENT_ID]` 在隔离的只读进程中探测该 Agent 配置的 ACP harness profile，刷新
  缓存的模型与思考级别可选值，不激活该 Agent。

`[AGENT_ID]` 在 Agent 模式下默认为 `HOLON_CALLER_AGENT_ID`，在操作员模式下默认为配置的
默认 Agent。`holon agent acp-model` 管理的覆盖与 `--acp-model`（用于 `holon agent create`
和 `holon agent invoke --new-subagent`）、Web GUI 输入栏控件以及
`POST /api/control/agents/:id/acp-model` 相同：Agent 级覆盖优先于 harness profile 的
`model` 或 `thinking_level` 设置，清除后回退到 profile 值或 harness 默认值。

可执行的模型选择使用规范的 `provider@endpoint/model` 路由引用。旧的
`provider/model` 输入仍然接受。用以下命令查看或改写已持久化的旧值：

```bash
holon config migrate-model-routes          # 预演
holon config migrate-model-routes --write  # 经校验的规范化改写
```

### models.dev 提供商映射

Holon 附带一份检入仓库的 [models.dev](https://models.dev) 快照，以及一份带版本
的提供商映射清单，用来把上游模型元数据与 Holon 的提供商/路由标识对齐。
`holon models-dev` 的各子命令负责审计、校验和刷新这份快照：

```bash
holon models-dev validate        # 校验检入的快照和产物
holon models-dev audit           # 按快照审计提供商映射
holon models-dev audit --json    # 机器可读的映射审计报告
holon models-dev refresh         # 拉取上游并重新生成产物
holon models-dev validate --json # 输出单个结果对象，而不是文本摘要
holon --json models-dev refresh  # 全局标志可以写在子命令之前
```

`validate` 和 `refresh` 接受顶层全局 `--json`。此时它们向 stdout 输出单个结果对象，
拉取提示等进度信息改写到 stderr。结果对象包含 `valid: true`、模型与提供商映射计数，
以及 `warnings` 数组：Holon 仍在映射、但快照中已不存在的 models.dev ID 会以
`code: stale_mapping` 出现在该数组中，不会导致生成或校验失败。拉取、解析或校验真正
失败时，命令以非零退出码结束，且不输出结果对象。

`refresh` 和 `validate` 面向仓库中检入的 `models.dev/` 文件，供 Holon 开发和
发布自动化使用。运行时模型目录见[支持的模型](/zh-CN/reference/models.md)。

### 记忆检索与来源读取

以只读方式检索运行时记忆索引，并按 `source_ref` 读取有界内容：

```bash
holon memory search "goroutine" --limit 10
holon memory search "goroutine" --agent agent-a --agent agent-b --type message
holon memory search "goroutine" --include-all-workspaces
holon memory get message:msg-123 --agent agent-a --max-chars 4000
```

`holon memory search` 调用与 HTTP API 相同的只读 `POST /api/search` 路由，并输出
相同的 JSON 结构（`query`、`limit`、`results`、`index_status`，以及在存在时的
`index_status_by_agent`）。不提供 all-agents 标志：`/api/search` 没有全量 Agent
范围。Agent 模式下未传 `--agent` 时仅检索声明的调用方；`--agent` 可重复指定，
仅检索列出的 Agent 且不会隐式追加调用方。Operator 模式未传 `--agent` 时省略
`agent_ids`，保持 `/api/search` 仅默认 Agent 的默认范围。工作区过滤遵循 HTTP
现状：未传 `--include-all-workspaces` 时使用默认 Agent 的活跃工作区，传入时跨工作区
检索。`--type` 映射到 `types` 过滤条件。
`holon memory get <SOURCE_REF> [--agent <AGENT_ID>]` 调用 `POST /api/memory/get`
并输出相同的 `MemoryGetResult` JSON 结构。Agent 模式下未传 `--agent` 时目标为声明
的调用方；Operator 模式未传时保持默认 Agent 目标；显式 `--agent` 按目标 Agent 的
只读存储读取并保持 self-agent 归属范围，因此未知目标会报错，属于其他 Agent 的来源
会按不存在处理。`--max-chars` 取值范围为 `1..=50000`。两个命令都支持
`--output auto|json|text`（`auto` 在非 TTY 或 Agent 模式下选择紧凑 JSON，否则输出
人类可读文本），不会冷激活休眠 Agent 或写入记忆状态，并在 `HOLON_CALLER_*` 上下文
畸形时 fail-closed。来源不存在时在 JSON 模式下以退出码 `1` 输出结构化 `not_found`
错误。`holon memory-index rebuild` 继续用于索引维护。

### 记忆索引管理

管理面向 Agent 和工作区的本地向量与全文检索记忆索引：

```bash
holon memory-index rebuild                      # 向后台索引器提交全量重建任务
holon memory-index rebuild --agent <AGENT>      # 重建指定 Agent 的记忆索引
holon memory-index rebuild --workspace <WS>     # 重建指定工作区的记忆索引
holon memory-index rebuild --offline            # 离线直接执行，无需提交至 daemon
```

### 调试与运维工具

Holon 在 `holon debug` 下提供一系列用于检查运行时指标、Trace 追踪与数据库健康状态的运维子命令：

```bash
# 性能、延迟与 Trace 诊断
holon debug latency
holon debug performance
holon debug trace <trace_id>

# 运行时数据库审计、压缩与修复
holon debug runtime-db audit
holon debug runtime-db compact
holon debug runtime-db retention
holon debug runtime-db agent-relations
holon debug runtime-db wait-final-brief-publication --dry-run
holon debug runtime-db turn-settlement

# 调度器状态诊断与恢复
holon debug scheduler-recovery
holon debug scheduler-fixture
```

### Daemon 管理

```bash
holon daemon start
holon daemon start --port 8787 --access tunnel
holon daemon status
holon daemon logs
holon daemon restart
holon daemon stop
```

#### 机器可读输出

每个 daemon 子命令都共用 daemon 级的 `--json` 参数，该参数可写在子命令之前或之后：

```bash
holon daemon --json status
holon daemon logs --json --tail 40
```

JSON 模式会在 stdout 上只输出一个 `{ schema_version, command, status, data, error }`
信封，其中 `status` 为 `ok`、`failed` 或 `blocked`。不加 `--json` 时，同一结果
会渲染为有界且脱敏的人类可读文本。两种模式共用 daemon 退出码 `0`、`1`、`20`、
`21` 以及保留的 `22`；详情请参阅[CLI 退出码](./cli-exit-codes.md)与
[Agent 故障排查指南](../guides/troubleshooting.md)。此前未包裹的 daemon JSON
输出已不再保留兼容模式：脚本须改用 `--json` 并读取 `data`。

`daemon logs` 在人类可读输出和 JSON 输出中都会给出 `log_source`，说明后面的日志来自哪里：`managed`（运行中的 daemon 写入规范的 `run/daemon.log`）、`unmanaged`（daemon 继承 stdout/stderr，应改读启动方的输出流，例如 `docker logs` 或 `journalctl`）、`stale`（规范日志早于当前 daemon，因此不显示旧日志）、`unknown`（无法确认日志来源或 daemon 状态，因此不显示日志）、`history`（检查时没有 daemon 在运行，显示的日志与日志健康信息属于历史）。

生命周期命令的 JSON 包含 `process_created`：仅当本次命令创建了返回的 daemon
进程时为 true。幂等 Start 复用已有 daemon 时为 false；成功返回不代表取得进程管理权。
在停止流程中，stop 路径会在短暂延迟后复核进程存活状态，并将僵尸进程（状态 Z 或 X）正确视作
已退出而非仍在运行的守护进程，避免因操作系统进程回收延迟引发多余的 TERM+KILL 失败报警。
`holon daemon status` 通过有界的诊断检查报告就绪状态，并避免等待繁忙的运行时数据库。
daemon 会在启动恢复完成前先行绑定监听端口，因此 `holon daemon status` 会立即返回结构化的 `startup` 阶段进度，而不是拒绝连接。

`last_failure` 是跨重启持久化的 daemon 本地摘要，只覆盖 daemon 自行记录的启动、关闭与运行时轮次失败；该字段为空并不保证没有公开 Agent 失败过。摘要可能来自更早一代 daemon：在外部 supervisor 下重启会保留该摘要，人类可读输出会追加 `(previous run)`，JSON 输出则报告 `last_failure_from_previous_run`。`holon daemon start` 成功启动新运行时后，会在新 daemon 就绪时清除保留的摘要；`holon daemon stop` 在停止运行中的 daemon 时，会连同其他 run 状态一并移除该摘要。

`holon daemon quarantine` 直接从磁盘读取最近记录的启动隔离报告，无需连接运行中的
daemon，即使 daemon 已离线也能查看被隔离的 Agent 启动故障。

```bash
holon daemon quarantine
```

如果某个 Agent 因当前 provider recovery 证据无法验证而在构造阶段被隔离，
operator 可运行 `holon daemon quarantine --retry AGENT`，让运行中的 daemon
重新执行正常构造和启动校验。该命令不修复证据；如果校验仍失败，Agent 会继续处于隔离状态。

`holon daemon validate-startup` 在不启动 daemon 的前提下，检查当前二进制是否
可以基于现有运行时目录启动。默认以只读方式运行（只读打开数据库，遇到需要迁移
时以退出码 `22` 报告 `migration_required`）；当 daemon 已停止时，传入 `--migrate`
可在执行同一套校验前先完成待处理的 schema 迁移与回填。
其他只读的离线 CLI 查询命令遵循同一规则，不会隐式执行数据库 schema 迁移。

```bash
holon daemon validate-startup
holon daemon validate-startup --migrate
```

### 初始化配置

`holon onboard` 是首次配置 Holon，或修复损坏的提供商/模型配置的最快方式。
它有两种模式：

- **交互式 TUI**（在终端中默认启用）：引导你依次完成提供商选择、模型选择、搜索
  设置和凭据输入，并且不会把密钥内容回显到屏幕上。
- **JSON 诊断**（`--json` 或非 TTY）：打印一份对密钥安全的诊断报告，并给出可执行
  的后续步骤，适合脚本和 CI。

```bash
holon onboard                    # 交互式配置向导（TTY）
holon onboard --json             # 对密钥安全的诊断报告（JSON）
```

TUI 流程会依次引导你完成：

1. **Provider** — 从内置和自定义提供商中选择
2. **Credential** — 对 OpenAI Codex：用浏览器完成 OAuth 登录；对其他提供商：
   输入你的 API key（输入内容不会被回显，也不写入日志）
3. **Model** — 为所选提供商选择默认模型，或输入自定义模型 id
4. **Search** — 启用托管搜索（免 key 回退链）、模型原生搜索，或关闭搜索
5. **Apply** — 写入配置、存储凭据并打印摘要

JSON 报告包含 `status`、`sections`（home、agent、model_provider、search、
credentials）和 `next_actions`。它在设计上对密钥安全：报告中不会出现任何凭据
内容。

### 配置查看

```bash
holon config list                # 当前全部配置
holon config schema              # 所有配置键及其类型和默认值
holon config doctor              # 完整健康检查
holon config providers list      # 所有已注册的提供商（配置平面）
holon config model-providers list # 已解析的提供商及其可用性与媒体能力
holon config models list         # 默认仅已就绪可选模型（--all 显示全量）
holon config credentials list    # 已存储的凭据配置
holon config connector list      # 已配置的连接器实例
```

目前稳定的、面向脚本的 JSON 契约覆盖 `holon config schema`、
`holon config providers remove` 和 `holon config credentials set/list/remove`。
其他配置命令也会输出 JSON，包括 `holon config connector`（`list` 返回
`{instances}`，`show` 返回 `{instance, bindings}`，`remove` 报告
`removed_bindings`），但在其提供商/runtime DTO 归属完全稳定之前仍属实验性。
`config connector` 的 JSON 统一使用 `connector_id` 表示连接器标识。例如，
`holon config connector bind --agent demo-agent --connector demo-connector`
返回 `{"agent_id":"demo-agent","connector_id":"demo-connector","bound":true}`。
人类可读的帮助和文本输出与这些 JSON 契约相互独立。

切换 `auth.mode`（例如从 `local` 切到 `oidc`）时，连续执行单键 `holon config set auth.*`
会被 fail-closed 拒绝，避免中间状态破坏配置加载。请用 `--file` 一次性原子替换整段 `auth` 配置：

```bash
holon config set auth --file auth-section.json
```

### 离线内置手册

```bash
holon docs                       # 列出嵌入的操作手册主题
holon docs models                # 离线阅读指定主题（cli、skills、apps、agents、workspace、agent-home、models）
holon docs models --json         # 输出结构化 JSON（亦可使用 --output json）
```

### 凭据设置

`holon config credentials set/import/list/remove` 默认要求可访问的本地 daemon、
有效的控制权限和相同的 home 与配置路径。请使用 Unix socket 或 `127.0.0.1`
等回环 IP 字面量，不要使用主机名。写入后 CLI 等待运行时重载；若提示已提交
但未生效，重试前请先核对存储中的 profile 和重载状态。任何错误都不会触发离线回退。

本地维护时先停止 daemon，再显式指定离线模式，例如
`holon config credentials --offline list`。此模式要求独占维护锁，不触发重载。
OAuth 仍为本地工作流（不按 caller 拒绝，支持无头环境使用 `oauth start` /
`oauth complete`，服务商授权仍在服务商侧完成），不接受 `--offline`。

对于已安装的 HTTP 包，请将凭据值以 JSON 从受信任的密码管理器通过管道传入
`holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`。
Holon 会按已安装的包校验这些值，并且只保存值本身，不进行终端确认提示。请求目标
与请求头映射由已校验的包声明决定，多个实例可以跨不同 HTTP 包目标复用同一个
profile ID。

对于手动 OpenAPI 或 JSON-RPC 自定义 `headers` 绑定，将 JSON 通过管道传入
`holon config credentials --offline set billing-local --kind api_key --fields-json-stdin`，
其中包含 `http_binding.target`（仅供参考的 HTTPS 或回环 HTTP 基址）、
`http_binding.auth`（完整的 `headers` 声明）和 `fields`（各具名字段的值）。
不要额外指定 `headers`、`material`，也不要将敏感值放进命令参数。可在控制终端
核对显示的目标与模板后输入 `yes` 确认，或在非交互运行中附加 `--confirm-binding`；
未指定且无可用控制终端时退出 1，不写入并输出脱敏的重试命令。保存的目标不会限制该
profile 跨 HTTP 目标复用，而 `http_binding` profile 仍与模型提供商、OAuth 刷新和
MCP 连接器等非 HTTP 消费方不兼容。在实例上选择 profile 和向 Agent 授权是两个独立步骤。

```bash
holon config credentials set --kind api_key --stdin deepseek
# 粘贴密钥，按 Enter，然后按 Ctrl+D
holon config credentials remove deepseek

# 把现有 GitHub CLI token 导入为 bearer_token profile
holon config credentials import github --from gh
holon config credentials import github-ent --from gh --hostname github.example.com

# OAuth 登录（默认在 127.0.0.1 上打开临时回环回调）
holon config credentials oauth login team-mcp --endpoint https://mcp.example.com/mcp

# 无头 PKCE OAuth 登录（15 分钟一次性会话）
holon config credentials oauth start team-mcp \
  --endpoint https://mcp.example.com/mcp \
  --redirect-uri https://app.example.com/callback
holon config credentials oauth complete team-mcp --session-id <SESSION_ID>

# 通过动态客户端注册完成 Device Code 登录
holon config credentials oauth login team-mcp \
  --endpoint https://mcp.example.com/mcp \
  --flow device_code \
  --scope mcp \
  --registration-redirect-uri http://127.0.0.1:8765/callback

# 刷新或删除本地 OAuth 状态
holon config credentials oauth refresh team-mcp
holon config credentials oauth logout team-mcp
```

`import --from gh` 会针对指定主机运行 `gh auth token` 并显式存储 token；`gh` 必须已完成认证。`oauth login` 还支持 `--redirect-uri`（改为提示粘贴回调 URL，而不是监听回环）、`--flow device_code` 和 `--flow client_credentials`，以及 `--scope`、`--client-id`、`--client-secret-stdin` 和 `--registration-redirect-uri`。省略 `--scope` 时，`oauth login`（`authorization_code`、`device_code`、`client_credentials`）和 `oauth start` 会默认请求 protected-resource metadata 声明的 `scopes_supported`，未声明时回退到授权服务器元数据的 `scopes_supported`，两处都未声明时不发送 `scope` 参数；显式传入 `--scope` 时仅请求指定的 scope，不与元数据 scope 合并。共享授权服务器可能声明超出目标资源所需的权限，尤其是无交互式确认的 `--flow client_credentials`，建议按需显式指定 `--scope`。省略 `--authorization-response` 时，`oauth complete` 会从标准输入读取回调 URL 或 code（优先使用完整回调 URL，以便执行 `state` 与 issuer 校验）。`oauth refresh` 需要 refresh token；`oauth logout` 只删除本地 profile 与登录会话状态，不会在提供方撤销授权。

使用 `--flow device_code` 且未提供 `--client-id` 时，`oauth login` 会动态注册客户端。对于拒绝不带该字段的注册请求的服务商，`--registration-redirect-uri` 会补充一条仅用于注册的 `redirect_uris`；当提供了有效的 `--registration-redirect-uri` 且发现到的 `response_types_supported` 明确包含 `"code"` 时，动态注册会发送 `response_types: ["code"]`（其余情况保持 `[]`），并保留公开客户端与 `device_code` + `refresh_token` grant，不会启动回调监听，也不会转为授权码流程。省略该参数时，设备码注册请求不带 `redirect_uris` 且保持 `response_types: []`。

### 连接器配置

```bash
holon config connector add team-events \
  --http https://mcp.example.com/mcp \
  --credential team-mcp \
  --description "团队事件源"
holon config connector sync team-events
holon config connector bind --agent main --connector team-events \
  --tool lookup_item \
  --event example.events \
  --allow-arg repo=example/project
holon config connector show team-events
holon config connector disable team-events
holon config connector enable team-events
holon config connector unbind --agent main --connector team-events --tool lookup_item
holon config connector remove team-events
```

所有 `config connector` 命令（别名 `config mcp`）都通过运行中的 daemon。daemon 不可达时，写命令直接失败，不会改写本机配置，也不会排队补写。准入规则见[控制平面参考](./http-control-plane.md)。执行 `add` 时需选择一种传输方式：

- `--stdio <PROGRAM>` 或 `--http <URL>`（用于 MCP）
- `--openapi <BASE_URL>`（可选 `--schema-url` 和 `--header KEY=VALUE`）
- `--graphql <URL>`
- `--jsonrpc <URL>`（通常配合 `--schema-url <OPENRPC_DOC>` 使用）

只有 MCP 传输支持事件。`--arg` 和 `--env KEY=TEMPLATE` 仅适用于 `--stdio`，会话池化参数（`--idle-ttl-secs`、`--session-scope`、`--exclusive-key`）仅适用于 MCP 传输。对于已启用的手动 `--stdio` 连接器，`add` 和 `enable` 在提交配置前会校验 `<PROGRAM>` 是否存在且为可执行文件（带路径直接检查可执行文件，裸命令按 daemon 当前 `PATH` 查找）；不可用时返回 `connector_command_unavailable` 且不会写入或修改 `enabled` 状态。如需先保存待安装命令的配置，可在 `add` 时传入 `--disabled`，待命令就绪后再 `enable`。`add` 以事务方式写入配置，且仅为已启用的 MCP 实例尝试向 `$HOLON_HOME/connectors/<connector-id>/` 执行一次 schema 同步（同步失败只会警告，不会回滚写入）；重复执行 `add` 会替换存储的定义，同时保留 `enabled` 标志和既有绑定。`sync` 会将公开 schema 物化到 `$HOLON_HOME/connectors/<connector-id>/`（不带 ID 时同步所有已启用实例），输出完整的每连接器 JSON 结果行——`synced: false` 的条目必带脱敏的 `error: { code, message }`——且存在任意失败行时进程非零退出，批量同步仍保留成功项的目录（无已启用目标时退出码仍为 `0`）。`remove` 会删除连接器实例、其绑定与 schema 缓存（包括旧版 `$HOLON_HOME/mcp/` 缓存）。完整工作流与配置细节见[接入 MCP 事件源与工具](/zh-CN/guides/connect-mcp-event-sources.md)和[连接器](/zh-CN/reference/configuration.md#connectors)。

### 连接器包

官方连接器目录发布在 `https://holon.run/connectors/`，包含版本化索引与可搜索的目录页。
它发布 OpenAPI 包（例如 `billing`）以及六个官方 MCP stdio 包：
`agentinbox-github-mcp`、`agentinbox-telegram-mcp` 与 `agentinbox-feishu-mcp`
版本为 `0.3.0`（`0.2.0` 仍保留发布），`agentinbox-email-mcp` 版本为 `0.2.0`，
`agentinbox-wecom-mcp` 与 `agentinbox-gitea-mcp` 版本为 `0.1.0`。
`holon config connector catalog` 会从该目录源拉取索引，不会安装或启动任何内容。

```bash
# 发现目录中发布的连接器包
holon config connector catalog
holon config connector catalog --id billing

# 下载并校验一个精确版本到本地包仓库
holon config connector install billing --version 1.0.0
holon config connector install agentinbox-github-mcp --version 0.3.0

# 从文件、粘贴或 URL 导入自定义 OpenAPI 3 文档
holon config connector import billing-custom --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer \
  --file ./billing-openapi.yaml
cat ./billing-openapi.yaml | holon config connector import billing-custom \
  --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer --stdin
holon config connector import billing-custom --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer \
  --url 'https://partner.example.com/openapi.yaml'

# 导出无密定义文件用于贡献
holon config connector export billing-custom --version 1.0.0 --out ./contrib

# 列出已安装的包（只读本地仓库，不访问网络）
holon config connector installed

# 基于已安装的 HTTP 包注册实例，然后显式绑定 Agent
holon config connector add billing-api \
  --package billing@1.0.0 \
  --credential billing-prod
holon config connector bind --agent main --connector billing-api --tool listInvoices

# 基于 MCP stdio 包注册实例、审阅、批准启动、同步并绑定
holon config connector add github \
  --package agentinbox-github-mcp@0.3.0 \
  --credential github-token
holon config connector show github
holon config connector approve-launch github
holon config connector sync github
holon config connector bind --agent main --connector github --tool <TOOL_NAME>

# 基于导入的自定义包注册实例
holon config connector add billing-partner \
  --package billing-custom@1.0.0 --source custom \
  --credential billing-partner

# 先查看升级差异，再确认提交
holon config connector upgrade billing-api --to 2.0.0
holon config connector upgrade billing-api --to 2.0.0 \
  --confirm \
  --allow-operation createInvoice

# 回退到已安装的旧版本
holon config connector rollback billing-api --to 1.0.0 --confirm

# 没有实例引用后删除已安装版本
holon config connector uninstall billing --version 1.0.0
```

连接器包安装在 `$HOLON_HOME/connector-packages/<source>/<id>/<version>/`，
并有本地 `package-lock.json` 固定来源、精确版本与逐文件摘要。安装包不授予
任何权限，也不启动任何程序：注册实例、配置凭据 Profile、绑定 Agent 是三个独立步骤。
不带 `--confirm` 的 `upgrade` 只暂存目标版本并返回差异与所需确认项。对于 HTTP 包，
仅目标 URL 或请求头映射变化不会要求额外确认，也不要求替换凭据 Profile
（`--confirm-target` 与 `--confirm-auth` 仍可作为可选的断言传入）；既有绑定会覆盖的
每个新增操作（含通配授权）仍需通过 `--allow-operation` 确认，仅当目标版本需要认证
且实例没有兼容 profile 时才需要传入 `--credential <PROFILE>`。被拒绝或失败的切换保留
旧版本继续生效，旧包也会保留在仓库中以便 `rollback` 回退。只要仍有实例引用该版本，
`uninstall` 就会被拒绝，并且不会删除凭据 Profile。对于 HTTP 包凭据，`bearer` 包需要
仅含 token 的 `bearer_token` profile，`none` 包不能引用 profile，`basic` 或 `headers`
包接受兼容的 `api_key` profile（可通过
`holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`
离线创建，它会按包校验并且只保存值本身）。同一个 profile ID 可以跨不同的 HTTP 包目标
复用；请求目标与请求头映射由已校验的包声明决定。复用本地包或切换版本前，Holon 会按
记录的摘要重新校验已安装文件，副本损坏时失败；重新安装该版本即可恢复。

对于 MCP stdio 包，`add <connector_id> --package <id>@<ver> [--config KEY=VALUE] [--credential <profile>]`
以关闭启动审批的状态（`allow_launch` 初始为 `false`）注册实例，绝不启动命令，并拒绝
`--env` 以及绑定 HTTP 目标的凭据 profile 或 OAuth 凭据 profile（请使用保存在 Holon
凭据存储中的非 HTTP 绑定 profile，例如单凭据槽位的 `bearer_token` 或多槽位的命名多字段
profile）。对已存在的 MCP 包实例重新执行 `add` 会把启动审批重置为关闭，并驱逐活跃
会话与订阅 worker，直到重新审批启动。`show <connector_id>` 打印不含密钥的启动预览
（来源、精确命令、逐项参数、config 与凭据的 `env` 映射、权限以及本地执行警告）。
`approve-launch <connector_id>` 校验已安装包、命令/参数、必需的带类型配置和兼容的
凭据 profile，且不会启动子进程；传入 `--revoke` 可清除审批并驱逐活跃的池化会话与
订阅 worker。先运行 `sync <connector_id>` 完成握手与工具发现，再执行 `bind`。MCP
stdio 包实例以干净环境启动：仅包含最小平台基础变量、连接器临时目录，以及声明的
config 与凭据 `env` 映射。Holon 绝不读取同名的父 shell 环境变量，缺少必需值时失败
关闭；手动 `stdio` 连接器仍保留继承 shell 环境的行为。`upgrade` 与 `rollback` 的预览
会比较命令/参数、权限、凭据映射与 config；使用 `--confirm`、`--confirm-command <COMMAND>`、
`--confirm-arg <ARG>`（按精确顺序重复，需配合 `--confirm-command`）、
`--confirm-permission <PERMISSION>`（可重复）、`--confirm-credentials`、
`--confirm-binding <AGENT_ID>`（命令/参数、凭据映射或权限变化且存在绑定 Agent 时重复）
以及可选 `--config KEY=VALUE` 提交。更改命令、参数、config、凭据映射或 profile、权限的
切换会重置启动审批；再次审批启动后才能同步。

自定义导入保存在 `$HOLON_HOME/connector-packages/custom/<id>/<version>/`，
使用同样的摘要锁：相同内容重复导入是无操作，同版本不同内容会被拒绝，
改动必须以新版本导入。文档必须是单文件 OpenAPI 3 且仅含文内引用；外部
`$ref` 会连同位置一起被拒绝。URL 导入遵守宿主出站规则（HTTPS，测试可用
环回 HTTP），不跟随重定向、不发送凭据、不持久化 URL 参数。导入本身不授
予任何权限，自定义包仅支持 `none` 或 `bearer` 认证；已注册的实例 ID 不
能被改指向其他包——同名自定义包与官方包以不同实例 ID 并存。自定义实例
的版本切换只从已导入的本地版本解析目标，绝不访问目录。`export` 会先重新
校验包，并且只写声明式文件：不含 lock 文件、Profile、授权或绑定。

### 自定义提供商

```bash
holon config providers set my-proxy \
  --transport anthropic_messages \
  --base-url "https://my-proxy.example.com" \
  --credential-source env \
  --credential-env "MY_PROXY_API_KEY" \
  --credential-kind api_key
```

在不覆盖提供商其余配置的前提下，单独管理非敏感静态请求头：

```bash
holon config providers headers set my-proxy --header "X-Custom=value"
holon config providers headers unset my-proxy --name X-Custom
```

本地 daemon 可达时，`holon config providers` 通过 daemon 配置 API 写入并安排
热加载。没有运行中的 daemon 时，提供商写入会回退到离线存储，凭据命令则不会。

### HTTP 服务端

```bash
holon serve --port 8787
holon serve --port 8787 --token "secret"
holon serve --access tunnel
```

### 队列管理

检查并管理目标 Agent 的待处理队列条目、已结算处置记录与死信。所有
`holon queue` 子命令都要求 `--agent <AGENT_ID>`（远程 profile 上拒绝
`--agent self`），并以 JSON 输出。

```bash
holon queue messages --agent worker
holon queue messages --agent worker --priority normal --origin-kind webhook --limit 20
holon queue inspect <MESSAGE_ID> --agent worker
holon queue promote <MESSAGE_ID> --agent worker
holon queue inject <MESSAGE_ID> --agent worker --expected-turn-id <TURN_ID>
holon queue discard <MESSAGE_ID> --agent worker --reason "superseded"
holon queue discard <MESSAGE_ID> --agent worker --reason "operator cancelled" --confirm
holon queue dispositions --agent worker --disposition dead-lettered --limit 20
holon queue dead-letter ack <MESSAGE_ID> --agent worker --incarnation 1
```

- `messages --agent <AGENT_ID> [--priority interject|next|normal|background] [--origin-kind <KIND>] [--created-before <RFC3339>] [--cursor <CURSOR>] [--limit <N>]`：
  通过 `GET /api/agents/{agent_id}/queue/messages` 按派发顺序列出待处理
  队列条目。只返回元数据（优先级、状态、类型、origin 类型、权限类别、
  `waiting_ms`、`position_in_priority`）；绝不返回消息正文。
- `inspect <MESSAGE_ID> --agent <AGENT_ID>`：通过
  `GET /api/agents/{agent_id}/queue/messages/{message_id}` 检查一条待处理
  消息，返回屏障与诊断说明、持久化的派发顺序提示（`message_seq`）、
  `position_in_priority`、待处理的 `injection_request`，以及
  `available_actions`（`promote`、`inject`、`discard`）。
- `promote <MESSAGE_ID> --agent <AGENT_ID>`：通过
  `POST /api/agents/{agent_id}/queue/messages/{message_id}/promote` 持久化
  改写派发顺序提示，把 `normal` 或 `background` 条目移到 `next` 类队首。
  幂等（已在队首时上报 `at_head`），绝不触碰 `interject` 条目
  （`interject_not_promotable`），也绝不打断运行中的回合。
- `inject <MESSAGE_ID> --agent <AGENT_ID> [--expected-turn-id <TURN_ID>]`：
  通过 `POST /api/agents/{agent_id}/queue/messages/{message_id}/inject` 为
  当前打开的回合记录一条持久化的安全点注入请求。该请求由队列准入恰好消费
  一次，且绝不跨回合重定目标；拒绝时使用稳定错误码 `no_active_turn`、
  `turn_changed` 或 `not_injectable`。
- `discard <MESSAGE_ID> --agent <AGENT_ID> --reason <REASON> [--confirm]`：
  通过 `POST /api/agents/{agent_id}/queue/messages/{message_id}/discard`
  丢弃一条未被认领的待处理条目。`--reason` 必填，并记录进不含正文的审计
  轨迹。operator 提交的输入沿用撤回契约（必须 `--confirm`、删除正文、
  冲突时返回 `confirm_required` 或 `already_claimed`）；其他未认领条目
  转入 `dropped`，正文保留供审计。屏障条目以稳定错误码拒绝：
  `timer_wake`（应改为取消对应 timer）、`task_result_barrier` 与
  `recovery_barrier`。
- `dispositions --agent <AGENT_ID> [--disposition degraded|dead-lettered] [--include-acknowledged] [--cursor <CURSOR>] [--limit <N>]`：
  通过 `GET /api/control/agents/{agent_id}/queue/dispositions` 列出已结算
  的降级或死信队列处置记录。
- `dead-letter ack <MESSAGE_ID> --agent <AGENT_ID> --incarnation <N>`：通过
  `POST /api/control/agents/{agent_id}/queue/dead-letters/{message_id}/ack`
  为指定 Agent incarnation 确认一条死信条目。

### 后台任务

```bash
holon task list
holon task list --limit 20 --agent builder
holon task run "Build project" --cmd "cargo build"
holon task status <TASK_ID>
holon task input <TASK_ID> --text "continue\n"
holon task stop <TASK_ID>
```

`holon task list` 列出目标 Agent 最近的 task（`--limit` 默认 `50`，`--agent` 可选），
并打印 JSON。任务生命周期命令默认作用于已配置的默认 Agent（agent 模式下为声明的
调用方）。传入 `--agent <AGENT>` 可以查看或控制属于其他公开 Agent 的任务。所有任务
生命周期命令都会打印对应的 JSON 控制平面或读模型响应。

原 `holon task output` 命令和模型工具 `TaskOutput` 已移除，包括
`block`/`timeout_ms` 轮内短等；不要用 tail 轮询替代。命令日志只从状态响应中
运行时确认的文件路径有界读取，例如：

```bash
dd if="$CONFIRMED_OUTPUT_PATH" bs=1 skip=0 count=8192 status=none
```

变量必须设为精确返回路径，不能从 Agent home 或 task id 拼接。采集可能只保留
头尾并在终态重写文件；EOF 不等于完成，需要稳定最终日志时先等任务终止。
有界进度观测用 [`holon tail --agent`](#agent-输出观测)，不保证任务独占输出。
底层 HTTP task-output 路由与运行时 capture/result 服务继续保留。

### WorkItem

```bash
holon work-item list
holon work-item list --filter open --limit 10 --agent planner
holon work-item list --filter runnable --output json
holon work-item get <WORK_ITEM_ID>
holon work-item get <WORK_ITEM_ID> --agent planner
holon work-item create "Triage failing CI"
holon work-item pick <WORK_ITEM_ID> --reason "unblock release"
holon work-item complete <WORK_ITEM_ID>
```

`list` 和 `get` 为只读。`holon work-item list` 查询
`/agents/:agent_id/work-items?limit=<N>&filter=<FILTER>&format=result`
（`--limit` 默认 `50`），返回工具形状的结果对象（`work_items` 以及 `context`、
`filter`、`returned`、`total_matching` 与 `limit`）。传入 `--filter <FILTER>` 缩小结果
范围（`all`、`current`、`open`、`completing`、`completed`、`queued`、`yielded`、
`blocked`、`waiting_for_operator` 或 `runnable`；默认 `all`），以及
`--output <auto|json|text>`（默认 `auto`）：`auto` 在终端打印 `id<TAB>objective`
行，其他情况打印美化 JSON；`text` 始终打印这些行，`json` 始终打印 JSON。
`holon work-item get` 打印 `/agents/:agent_id/work-items/:work_item_id` 返回的
`WorkItemRecord` JSON。`create`、`update`、`pick` 和 `complete` 子命令会修改
WorkItem 状态，并返回对应的控制平面响应。

### 定时器

```bash
holon timer create --after-ms 60000 --title "心跳" --instruction "执行心跳检查"
holon timer create --at 2026-12-23T15:30:00Z --reason "跟进部署结果"
holon timer list
holon timer get <TIMER_ID>
holon timer pause <TIMER_ID>
holon timer resume <TIMER_ID>
holon timer edit <TIMER_ID> --title "心跳（已更新）"
holon timer cancel <TIMER_ID>
```

`holon timer` 用于管理 Agent 的延时、绝对时间或周期性定时器。定时器命令遵循与其他
命令一致的 peer 控制平面路由：代理模式之外未指定 `--agent <AGENT>` 时使用配置的默认
Agent；代理模式下省略 `--agent` 会指向声明的调用方，显式 `--agent <AGENT>` 则指向
该 Agent，且不改变调用方来源。
`holon timer get <TIMER_ID> [--agent <AGENT>] [--output auto|json|text]` 通过
`/agents/:agent_id/timers/:timer_id` 读取单个定时器，并返回与该 HTTP 路由一致的
`TimerRecord` JSON（`--output auto` 在非 TTY 或 Agent 模式下输出紧凑 JSON，否则输出
人类可读文本）。定时器不存在时以退出码 `1` 结束：JSON 输出模式（含 `--output auto`
选择 JSON 时）在 stderr 输出结构化 `timer_not_found` 错误，而 `--output text` 与
TTY 下的 `auto` 在 stderr 输出人类可读错误；畸形调用方上下文会在发送任何请求前
fail-closed，并在 JSON 模式下输出 `invalid_caller_context`。

在 `holon timer create` 上，需提供一种调度：`--after-ms <MS>`（别名
`--duration-ms`）、`--at <RFC3339>`，或 `--calendar-expression <CRON>` 与
`--timezone <TZ>`。`--at` 按 UTC 或显式偏移的 RFC3339 时间戳安排一次性定时器，时间
必须位于未来。它不能与其他调度参数（`--after-ms`、`--every-ms` 或
`--calendar-expression`）或 `--timezone` 同时使用。固定间隔定时器使用
`--every-ms <MS>`，也可用 `--interval-ms`。`--title` 设置可选展示标签，
`--instruction`（别名 `--reason`；`--summary` 仍为旧别名）设置定时器触发时投递的
提示词。代理模式下创建的定时器使用调用方继承的权限，而不是假定为操作者权限；声明
缺失或畸形时会在发送请求前失败。旧式 `holon timer --after-ms <MS>` 写法仍可用，
但不接受 `--at`、`--title`、`--instruction`，也不接受 `create` 的别名
（`--duration-ms`、`--interval-ms`、`--reason`）。

`edit` 支持通过 `--title` / `--clear-title` 与 `--instruction` /
`--clear-instruction` 就地修改内容，不影响调度周期或已入队的唤醒。

与 `cancel` 一样，`pause` 和 `resume` 会将更新后的 `TimerRecord` 打印为 JSON。
`pause` 会将状态设为 `paused` 并清空 `next_fire_at`；`resume` 会将状态恢复为
`active` 并重新设置 `next_fire_at`。对已暂停的定时器重复执行 `pause` 会保留
冻结的剩余延迟；对活跃定时器重复执行 `resume` 会保留原有调度。对已取消或已完成
的定时器执行这两个命令会返回冲突并以非零状态退出。

### Workspace 管理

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

### 事件

```bash
holon events tail --limit 20
holon events tail --order asc
holon events tail --agent benchmark-run --order asc --offline
holon events stream --after-seq 42 --max-events 100
```

`events tail --offline` 会从本地运行时数据库读取同样稳定的事件信封，无需运行中
的 daemon。在线和离线分页都返回原始事件信封；展示级别过滤属于客户端行为。

### Agent 收件箱

```bash
holon inbox status
holon inbox read --limit 20
holon inbox read <ENTRY_ID>
holon inbox read --ack-through 42 --limit 20
holon inbox context 42 --before 5 --after 5
holon inbox lookup --operation-key <KEY>
holon inbox ack --id <ENTRY_ID>
holon inbox ack --through 42
holon inbox webhook url --policy coalesced --quiet-window-ms 5000 --max-hold-ms 30000
holon inbox webhook list
holon inbox webhook rotate
holon inbox webhook revoke
holon inbox sub [--agent ID] add <EVENT_NAME> [--connector ID] [--arg KEY=VALUE]... [--args-json JSON] [--policy coalesced|quiet] [--quiet-window-ms MS] [--max-hold-ms MS] [--delivery auto|poll|stream|push] [--retire-on-terminal true|false] [--ttl DURATION] [--receive-filter JSON] [--wake-filter JSON]
holon inbox sub [--agent ID] list
holon inbox sub [--agent ID] status <BINDING_ID>
holon inbox sub [--agent ID] doctor [BINDING_ID]
holon inbox sub [--agent ID] remove <BINDING_ID>
holon inbox subscribe <EVENT_NAME> ...
holon inbox follow <CONNECTOR> --list [--agent ID]
holon inbox follow <CONNECTOR> <TEMPLATE> <TARGET> [--dry-run] [--agent ID]
holon inbox follow-pr <OWNER/REPO#NUMBER> [--connector ID] [--agent ID]
```

`holon inbox` 用于读取 Agent 的持久化收件箱账本，并管理专用收件箱 Webhook 绑定与 MCP 事件订阅。
`holon inbox status` 会聚合展示收件箱水位、可用 connector access 与活跃订阅。

`holon inbox follow <CONNECTOR> --list` 调用连接器只读工具 `follow_list`，返回其 follow 模板目录（`{version, templates}`）；模板名与目标格式由连接器定义。同时传入 `<TEMPLATE>` 与 `<TARGET>` 时，`holon inbox follow` 调用 `follow_expand`，并在该连接器上应用返回的 v1 计划（1–16 条订阅）。Holon 会校验计划、要求每条 feed 都有事件访问权限并拒绝重复 feed；使用 `--dry-run` 时只打印计划中的 `create`、`resume` 或 `reuse` 动作，不修改订阅。正式执行会复用兼容的活跃订阅、恢复匹配的暂停或降级订阅，并创建缺失项。同一 feed 存在多条匹配，或活跃/降级订阅的设置不兼容时，会在任何变更前失败；部分失败时只回滚本次新建的订阅。

`holon inbox follow-pr OWNER/REPO#NUMBER` 是 GitHub PR 的快捷命令：要求目标 Agent 已有 connector access，仅创建或复用精确的 `github.pr.activity` 与 `github.pr.checks_settled` 两条窄订阅，冲突与回滚行为同上。

省略 `--agent <AGENT>` 时，Agent 子进程模式默认作用于调用方自身（格式异常的
`HOLON_CALLER_*` 环境变量会按 fail-closed 拒绝），操作者模式默认作用于已配置的默认
Agent。显式目标优先；`webhook` 子命令要求目标 Agent 具备
`ExternalTrigger` 能力族权限。在 `webhook` 和 `sub` 命令下，请将 `--agent <ID>`
放在叶子子命令之前（例如 `holon inbox sub --agent reviewer list`）。

`read` 支持 `--binding <ID>`、`--group <KEY>`、`--group-by-key`、
`--after <POSITION>`、`--ack-through <POSITION>`、`--limit <N>`（默认 50，上限
200）与 `--include-acked`。`webhook url|rotate|revoke` 的 `--name` 默认为
`"default"`；`url` 的 `--policy` 默认为 `coalesced`（可选 `coalesced` 或
`quiet`），`--quiet-window-ms` 与 `--max-hold-ms` 默认为 `0`。

`context <POSITION>` 为只读命令，返回锚点以及同一已记录的会话中前后各至多 `N` 条相邻
条目（`--before` 与 `--after`，范围 `0–50`，默认 `10`），按位置升序排列，且不会确认
条目。响应包含 `anchor_position`、`scope`、`before`、`after`、`entries` 与
`retained_floor_position`。当锚点没有可靠的会话键时，`scope` 为
`anchor_only_no_reliable_key`，窗口只包含锚点，两侧边界均为 `uncertain`。否则 `scope`
为 `same_conversation`：`before` 取值为 `more`、`retention_truncated`（窗口到达已裁剪
的前缀）、`natural_end` 或 `uncertain`，`after` 取值为 `more`、`natural_end` 或
`uncertain`。边界为 `uncertain` 表示 binding 存在已记录的间隙，或旧 generation 缺少
完整历史。锚点不存在或已过期时返回 `404`。

`lookup` 要求 `--entity-key <KEY>` 与 `--operation-key <KEY>` 二者恰好提供一个。该命令
为只读，按位置升序返回已保留的投递元数据，包括已确认条目。`--after <POSITION>` 默认为
`retained_floor_position`，`--limit <N>` 默认为 `50`（上限 `200`）。响应包含 `entries`、
`next_after_position`、`has_more` 与 `retained_floor_position`。业务键由受信任的事件
插件提供，是可选的 `v1:` 前缀结构化值，编码后最多 `512` 字节；运行时绝不会从载荷文本、
到达时间、投递 ID 或订阅名称推断业务键，格式非法的键会被拒绝。查找未命中并不证明操作
从未发生。内建 Webhook 与当前 MCP 解码路径不保证提供业务键，因此即使事件已经投递，
`lookup` 也可能返回空页。

`sub add` 用于开启或幂等恢复一条 MCP 事件订阅。默认值为 `--policy coalesced`、
`--delivery auto`（优先选择流式投递，否则使用 `poll`）与 `--retire-on-terminal true`。
在 `--delivery` 上（包括此处与 `holon config connector bind`），`push` 是 `stream` 的
标准别名；两者都选择 JSON-RPC `events/stream` 流式投递模式。
`--ttl` 接受带 `ms`、`s`、`m`、`h` 或 `d` 后缀的正时长（例如 `500ms`、`30s`、
`15m`、`2h`、`1d`）；不带后缀的数字按秒解释。对同一 Agent、installation、事件名与
规范化参数重复执行 `sub add` 具有幂等性，返回 `binding_id`、`connector_id`、
`event_name`、`delivery_mode`、`status`、`generation`、`start_position` 与 `created`。
订阅收到的事件会写入 Agent 的收件箱，可通过 `holon inbox read` 与 `holon inbox ack`
消费。`subscribe` 是等效于 `sub add` 的顶层快捷命令，接受相同选项。

`sub add`（以及 `webhook url`）上的 `--receive-filter` 与 `--wake-filter` 各接受一个
JSON 对象 `{"include": {...}, "exclude": {...}}`。匹配对象可包含 `group_key` 与
`event_name` 字符串数组。匹配为精确匹配，区分大小写且不做裁剪：同一字段内的多个值按
OR 组合，匹配对象中出现的每个字段都必须命中（AND），指定字段只有在事件携带对应元数据
时才匹配，`{}` 匹配所有事件，空数组不匹配任何事件。`exclude` 优先；省略 `include` 时
允许任何未被排除的事件。`receive` 控制是否保留事件，`wake` 控制已保留事件是否可以触发
主动唤醒；省略某一层表示该层不设规则。`sub add` 与 Webhook ensure 提交的是完整过滤
配置，因此省略这两个参数会清除已有规则。

`sub doctor [BINDING_ID]` 对单条订阅执行只读健康检查；省略 `BINDING_ID` 时检查目标
Agent 的所有订阅。默认输出人类可读摘要，使用 `--json` 时输出结构化 JSON。诊断视图只
返回 binding ID、generation、状态、checkpoint 是否存在、间隙状态与诊断字段，绝不包含
订阅参数、checkpoint token 或 worker 原始错误信息。

`sub remove <BINDING_ID>` 会先围栏保护 binding 的 `generation` 并取消已就绪的
等待声明，再停止 worker，防止关闭后仍有迟到事件被重新写入。

<a id="connector-tools"></a>
### 连接器工具

```bash
holon connector list [--agent ID]
holon connector tools <CONNECTOR_ID> [--agent ID]
holon connector call <CONNECTOR_ID> <TOOL_NAME> [--arg KEY=VALUE]... [--args-json JSON] [--args-stdin] [--timeout DURATION] [--agent ID]
holon connector sessions <CONNECTOR_ID> [--agent ID]
holon connector session kill <CONNECTOR_ID> <SESSION_KEY>
holon connector restart-sessions <CONNECTOR_ID>
```

`holon connector`（别名 `holon mcp`）通过 runtime 宿主查看并调用已绑定实例上的工具，
不会向 Agent 的 shell 环境传递原始凭据，并在运行中的 daemon 上管理池化 MCP 工具会话。

- `list` 返回绑定到目标 Agent 的已启用实例。
- `tools <CONNECTOR_ID>` 列出该 Agent 的绑定所暴露的工具。
- `call <CONNECTOR_ID> <TOOL_NAME>` 在宿主上执行已暴露的工具。每个 `--arg KEY=VALUE` 在 `VALUE` 为合法 JSON 字面量（数字、布尔值、数组、对象或 `null`）时按 JSON 解析，否则视为普通字符串。`--args-json` 必须为 JSON 对象；若存在同名键，`--arg` 覆盖 `--args-json` 中的对应键。`--args-stdin` 从标准输入读取一个 JSON 对象，且与 `--arg`、`--args-json` 互斥。
  **Beta**（自 `v0.66.0-beta.20270101` 起）：`holon connector call` 默认等待连接器的 `request_timeout_ms`，不再因连续 10 秒未收到数据而超时。可传入 `--timeout <DURATION>`（例如 `500ms`、`30s` 或 `2m`）来限制本次调用的客户端等待时间。请求发送前的失败会报告 `control_request_not_sent`。请求发送后若发生客户端超时、EOF 或连接错误，会在断开连接时取消在途请求，命令会报告 `connector_call_result_unknown`；请先核对上游状态再重试。
- `sessions <CONNECTOR_ID> [--agent ID]` 列出该连接器当前活跃的池化 MCP 工具会话（可用 `--agent` 过滤）。每项包含 `session_key`、`connector_id`、`scope`、`transport`、`idle`、`in_flight`、`idle_ttl_secs`、`idle_for_secs`、`last_activity_at`、`reuse_count`，以及可选的 `agent_id`、`child_pid` 和 `exclusive_keys`。
- `session kill <CONNECTOR_ID> <SESSION_KEY>` 按 `session_key` 终止一个活跃的池化会话。空键会被拒绝；未知会话返回 `session_not_found`。
- `restart-sessions <CONNECTOR_ID>` 驱逐该连接器的全部池化会话，并取消、重建其活跃订阅 worker，同时保留绑定 generation、远端 checkpoint 与连接器配置。返回 `evicted_pooled_sessions`、`stopped_subscription_workers` 与 `restarted_subscription_workers`。

返回的 MCP `image` 内容块会被解码并写入
`$AGENT_HOME/tmp/mcp-<uuid>.<ext>`（`png`、`jpg`、`webp` 或 `gif`；其他 MIME
类型使用 `.bin`），然后在工具结果中替换为
`{ "type": "image", "mime_type": "...", "byte_len": N, "saved_path": "..." }`。
文本块原样返回。

仅使用目标 Agent 的绑定，不借用调用方的权限。未绑定的实例或
不在绑定范围内的工具名会被拒绝并返回 `403 mcp_grant_denied`（实例不存在或已禁用时返回
`404 source_unavailable`）。`connectors.bindings[].tools` 列表按工具名限制目录暴露与
调用，并非参数级授权策略。要求 runtime 正在运行。

### 终端 UI

```bash
holon --profile lab tui
holon tui
holon tui --no-alt-screen
holon tui --connect http://remote:8787 --token "secret"
```

### 多轮任务

```bash
holon run --max-turns 5 "Write a Rust function with tests"
holon run --workspace-root /path/to/project "Analyze this codebase"
holon run --agent builder --workspace-root /path/to/project "Fix build errors"
```

## 关键参数参考

### `holon run` 参数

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

### `holon serve` 参数

`serve`、`daemon start` 和 `daemon restart` 会从
`HOLON_HOME/daemon/serve_profile.json` 继承已接受的启动配置，干净退出删除
`run/daemon.json` 不影响它；stop 和 prepare-update 也不清除该文件。
优先级为：显式 CLI > 明确提供的启动环境变量 > profile >
仅迁移时使用的有效旧 metadata > 默认。`HOLON_HTTP_ADDR` 和
`HOLON_CONTROL_TOKEN` 可显式覆盖；环境变量未设置不算覆盖。
对 `serve`、`daemon start` 与 `daemon restart`，数字型 `PORT` 变量
（容器平台通用约定）作为通配监听默认值（`0.0.0.0:$PORT`）生效：低于
`HOLON_HTTP_ADDR` 与显式 CLI，高于继承的 profile，因此持久化的
`HOLON_HOME` 不会把旧端口钉死在重新部署之间。非法 `PORT` 直接启动
失败，而不是静默回退到 loopback 默认值。
启动日志说明来源、覆盖字段及变量名，不输出凭据值。服务管理器持续传入的
CLI/env 仍会覆盖保存值，排查时先看这些诊断。

token-file、web-dist 路径保存为绝对路径，token 内容永不落盘。内联或环境
token 只保存 `external_required` 标记；下次即使监听 loopback，也必须明确
提供 token 或 token-file。文件缺失或内容为空会拒绝启动，不降级为无认证。
只覆盖认证字段不会改变网络、桌面等设置。

serve/start/restart 的 `--reset-serve-options` 显式丢弃继承配置，再按当前
CLI/env/默认解析，例如：

```bash
holon daemon restart --reset-serve-options --access local
```

参数、凭据读取、进程身份或幂等 start 配置冲突等校验失败，不覆盖 profile
也不停旧进程。合法意图一旦接受，后续 bind/readiness 失败仍保留该意图，
但不代表启动成功；请查看 daemon status 和日志。损坏或不支持的 profile
会报错，不静默使用默认值；stop 和 prepare-update 仍可在核验运行身份后
安全停机，不读取或替换损坏的 profile。旧 binary 不读新 profile，降级需显式传入
参数与凭据；旧版本已经删除的历史参数无法恢复。

| 参数 | 说明 |
|--------|-------------|
| `--port <PORT>` | 监听端口 |
| `--host <HOST>` | 绑定主机 |
| `--listen <ADDR>` | 监听地址 |
| `--access <MODE>` | `local`、`tunnel`、`cloudflare`、`lan`、`tailnet` |
| `--token <TOKEN>` | 用于鉴权的 Bearer token |
| `--token-file <PATH>` | 从文件读取 token |
| `--advertise <URL>` | 对外公布的 URL |
| `--cloudflare-token-file <PATH>` | Named Tunnel connector token 文件；要求 cloudflare 模式与 HTTPS 公网域名 |
| `--web-dist <PATH>` | Web 静态资源目录，保存为绝对路径 |
| `--reset-serve-options` | 丢弃继承配置，使用明确的 CLI/env 与默认值 |
| `--desktop-integration[=true\|false]` | 允许已授权调用操作 daemon 主机 Finder；仅支持 macOS，与 LAN/Serve 无关，默认关闭 |
| `--desktop-integration-if-unconfigured` | 仅在生命周期锁内接受请求时仍无 profile 或有效旧配置才开启桌面集成；显式 desktop 参数优先，不能与 reset 组合 |

### `holon daemon start` 参数

| 参数 | 说明 |
|--------|-------------|
| `--port <PORT>` | Daemon 端口 |
| `--access <MODE>` | 访问模式（与 serve 相同） |
| `--host <HOST>` | 绑定主机 |
| `--listen <ADDR>` | 监听地址 |
| `--token <TOKEN>` | 鉴权 token |
| `--token-file <PATH>` | 从文件读取 token，仅保存绝对路径 |
| `--advertise <URL>` | 对外公布的 URL |
| `--cloudflare-token-file <PATH>` | 与 serve 相同；仅保存绝对路径，不保存 connector token |
| `--web-dist <PATH>` | Web 静态资源目录 |
| `--reset-serve-options` | 与 serve 相同；daemon restart 也支持 |
| `--desktop-integration[=true\|false]` | 与 serve 相同；restart 继承设置，除非显式覆盖 |
| `--desktop-integration-if-unconfigured` | 与 serve 相同，restart 也支持；仅为首次启动请求提示，不持久化为覆盖参数 |

### `holon agent create` 参数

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

### `holon solve` 参数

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

## 另见

- [配置参考](/zh-CN/reference/configuration.md) — 配置键与凭据管理
- [HTTP 控制平面](/zh-CN/reference/http-control-plane.md) — HTTP API 设计理念
- [入门指南](/zh-CN/getting-started/first-agent.md) — 配置教程
- [指南](/zh-CN/guides/) — 面向任务的工作流与验证步骤
