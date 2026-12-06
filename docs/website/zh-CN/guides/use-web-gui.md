---
title: 使用 Web GUI
summary: 在浏览器里驱动 Agent、Work Item 和 Skill。
order: 16
---

# 使用 Web GUI

Web GUI 就装在 daemon 里：启动 daemon，打开浏览器，就可以不碰终端地操作 Agent、
工作项、Skill 和文件。本页讲第一次使用和几个主要界面。

## 快速开始

```bash
# 启动 daemon（Web GUI 默认启用）
holon daemon start
```

然后在浏览器中打开 [http://127.0.0.1:7878/](http://127.0.0.1:7878/)。

默认 CORS 配置允许 `localhost` 来源，因此 Web GUI 在本机上开箱即用。

> **注意：** 如果你配置了自定义监听地址或端口，请相应调整 URL。

## 身份认证与登录

在远程访问或启用了认证的环境下，浏览器访问控制台需要先在 `/login` 完成认证：

- **本地 Token 模式** (`auth.mode = "local"`)：输入静态 Control Token，系统将自动换取 HttpOnly 的 `holon_session` Cookie。
- **OIDC 单点登录模式** (`auth.mode = "oidc"`)：点击 **Continue with organization login**，跳转至企业 IdP 完成认证。

有关 IdP 接入与会话超时策略的完整配置，请参阅[配置 OIDC 身份认证](/zh-CN/guides/configure-oidc-authentication.md)。

## 删除轮次内容

轮次结束后，将鼠标悬停在轮次标题栏上即可看到删除操作。该操作仅对已进入终态的轮次显示，轮次仍在运行时不会出现。

- 打开确认对话框时，界面会先加载本次删除的影响范围，显示该轮次包含的输入、回复、工具执行以及 transcript 记录条数。确认后会永久删除这些记录。
- 轮次标识、时间戳与结算引用会保留，已结算 WorkItem 上的正式完成简报也不受影响。
- 如果该轮次仍在运行或内容版本已变更，服务端会以冲突错误拒绝请求且不做部分修改；刷新页面后重试即可。
- 删除轮次内容只影响 Holon 内部记录，不会回滚文件改动、Pull Request 或已发送消息等外部副作用。

## 页面

### 仪表盘

仪表盘提供运行时总览：

- **待办收件箱与通知** — 在 **待你处理** 和 **待处理** 分组下集中查看等待你输入或审批的事项以及近期提醒。支持单条忽略、全部忽略，也可按需开启浏览器系统通知。
- **Agent 名册** — 查看所有 Agent 的状态（Awake、Asleep、Booting）、待处理输入数、活跃任务、定时器、已挂载工作区与当前模型。支持按工作区筛选（含未绑定工作区的独立 Agent）或分组、按需要关注或活跃工作筛选、按名称、工作项或模型搜索、按近期活动或名称排序，并在卡片视图与紧凑列表间切换。
- **运行时健康** — 调度器状态、唤醒提示和近期活动。
- **任务列表** — 点击任务打开详情面板，查看状态、命令、workdir 和输出。任务事件（创建、状态更新、完成）会实时刷新列表。
- **快捷操作** — 创建空白 Agent 或从模板实例化（可指定显示名称）、挂载 workspace、查看 Agent 详情。
- **Agent 生命周期** — 直接在仪表盘上启动、停止和删除 Agent。创建过程会显示进度和失败信息。删除会永久移除该 Agent 及其数据，可选择一并移除它的私有子 Agent。
- **定时器概览** — 在 Agent 详情面板中查看当前活跃和已暂停的相对定时器与日历定时器（包含 cron 规则与时区），核对下次预计触发时间，并可直接暂停、恢复、编辑标题/指令或取消定时器。

### Agent 会话

从仪表盘选择 Agent 即可打开它的会话页面：

- **消息流** — 以线索式会话展示近期消息、工具调用和简报。
- **显示级别** — 在 Info（紧凑的面向用户输出）、Verbose（工具调用和中间结果）与 Debug（完整运行时元数据，含工具执行记录）之间切换。
- **输入栏** — 向选中的 Agent 发送 operator 消息，或直接从剪贴板粘贴文件作为附件。
- **虚拟滚动** — 消息列表采用虚拟化渲染，长对话下依然流畅，且不带来 DOM 开销。
- **工具执行详情** — 在消息流中展开单次工具调用，查看请求/响应载荷、耗时和元数据。工具结果面板同时展示结构化输出和原始数据，便于调试 Agent 行为。
- **实时会话流式刷新** — 实时同步思考过程、活跃工具执行状态指示器与即时简报（briefs）。
- **调度等待与交付状态指示** — 当 Agent 执行 `WaitFor`（等待后台命令任务、外部回调或用户输入）时，界面显式呈现等待原因与交付模式（`final` 或 `silent`）。

### 搜索

在浏览器中搜索 Agent 记忆。

结果包含：

- **摘录** — 每条结果展示高亮匹配词的上下文片段，无需打开完整记录即可判断相关性。
- **可展开的来源** — 点击结果就地展开完整内容，无需离开搜索页。
- **按 Agent 过滤** — 把结果限定在一个或多个 Agent ID 上。
- **全文搜索** — 跨 Agent 查询运行时记忆索引。

### Agent 模板

可以直接在 Web GUI 中浏览、安装模板并据此创建 Agent。页面位于 `/templates`：

- **模板目录** — 浏览已安装模板的显示名、描述和来源信息（本地、远程 URL 或已同步来源）。
- **创建 Agent** — 点击模板打开已预填模板选择器的“创建 Agent”对话框。Agent 会按模板的角色契约和预装 skills 初始化。
- **远程来源** — 查看和管理已配置的远程模板来源（GitHub 仓库）。daemon 启动时会从这些来源同步模板。
- **模板详情** — 点击模板查看完整元数据，包括模板 manifest、预装 skills 和来源。

命令行管理模板见 [Agent 模板指南](/zh-CN/reference/agent-templates.md)。

### Skill 管理

在浏览器中管理 Skill Library 和 Agent skills：

- **库目录** — 浏览本地 Skill Library 中注册的全部 skills，含名称、描述和来源信息。
- **添加 skill** — 从本地路径、远程 URL 或 GitHub `uses` 简写导入 skill。
- **移除 skill** — 从库中移除 skill。
- **启用/停用** — 用开关按 Agent 启用或停用单个 skill，并可查看每个 Agent 当前生效的 skills。
- **Skill 详情** — 点击 skill 查看完整元数据，包括 scope、source root 和发现路径。

Skill 管理页面位于 Web GUI 的 `/skills`。daemon 运行内嵌 GUI 时，也可以从导航侧栏进入。

通过 Web GUI 安装 skill 是**非阻塞**的：在浏览器中添加 skill 后，安装会作为后台任务运行（见 [Job API](#job-monitoring)）。进度指示器显示当前状态，任务状态存在 localStorage 中，刷新页面也能继续跟踪。

Skills 页面还支持**更新**已安装的 skill。远程来源中发布了新版本的 skill 会显示更新按钮，点击后会创建一个拉取最新版本的目录更新任务。任务完成后就地显示成功或错误反馈，更新任务同样以后台任务运行（见 [Job API](#job-monitoring)）。Skill 目录更新也作为任务运行。

命令行管理 skill 见 [Skills 指南](/zh-CN/reference/skills.md)。

### Workspace 文件浏览器

从右侧面板的 **文件** 标签进入，或点击会话中的文件引用（Agent 回复中的裸主机文件路径也会自动转为可点击链接）。选中文件后直接显示正文；Markdown 支持“预览 / 源码”切换，文本文件支持语法高亮。

- **浮动查看窗口**：可以把文件浏览器弹出为独立浮动窗口，在不遮挡主会话的情况下浏览或阅读文件。
- **浏览目录**：切回所在目录，保留选中文件和阅读位置；展开面板后可以并排查看目录与正文。
- **位置栏**：切换工作区、浏览上层目录。长路径折叠中间目录；点击“文件信息”查看完整路径、执行根、类型、大小和修改时间。
- **文件操作**：复制路径、Markdown 引用、网页链接，以及下载和刷新，都在 `⋯` 菜单中。新窗口按钮可以打开独立阅读页面。
- **返回来源**：面板顶部的返回按钮沿文件浏览历史返回原来的详情；右上角关闭按钮关闭整个面板。

文件定位保留工作区和执行根身份。路径穿越与符号链接越界会被拦截；文本预览上限为 1 MB，下载可获取完整文件。
工作区文件仅支持显式读取。当 WorkItem 关联的 plan 文件在磁盘上发生变更时，界面会提示有新版本可用并提供
重新加载提示，后台刷新绝不会静默覆盖当前正在展示或阅读的正文。

#### 可选的 Finder 集成（macOS）

当 Holon 直接运行在浏览器所在的 Mac 上时，可以在启动时明确开启：

```bash
holon daemon start --access local --desktop-integration
# 对已经运行的本机实例，有意重启后启用：
holon daemon restart --access local --desktop-integration
```

Holon macOS 菜单应用默认对它管理的 daemon 开启 `--desktop-integration`，独立于 LAN 保留此设置。在 localhost/loopback 浏览器入口，文件操作菜单会出现 **在 Holon 主机的 Finder 中显示**，用于定位文件，不会打开或执行文件内容。其他平台仍支持预览、复制和下载。

直接使用 CLI 启动时，此选项默认关闭，需要手动指定；菜单应用保留独立设置。CLI 重启会继承设置，也可以用 `--desktop-integration=false` 覆盖。LAN/Serve 不会关闭 Finder；已授权远程 API 也可定位 Holon 主机内的合法路径，前端只在 LAN/Serve 入口隐藏操作以防误点，并非权限隔离。`localhost` 不能证明文件属于当前电脑，因此界面显示“本机地址”，不据此断言“本机运行”。

### 设置

在浏览器中配置 Holon：

设置页分为**系统与接入**（常规、远程接入与配对）、**模型与能力**（模型服务商、语言模型、图像模型、联网搜索、辅助决策）与**高级与诊断**（执行限制与诊断）：

- **模型服务商** — 通过凭据存储配置 API key、在浏览器完成 OAuth 设备登录（如 Codex）、添加自定义网关（提供商 ID、transport、base URL、可选 API key 与模型发现设置）、收藏常用模型，或点击模型直接设为全局默认。
- **语言模型** — 设置全局默认模型，并通过箭头或拖拽调整备用模型顺序。对于由 Holon 原生 runtime 驱动的 Agent，还可以直接在 Agent 对话视图中覆盖单个 Agent 的模型与思考深度。由外部 ACP harness 驱动的 Agent 会隐藏 Holon 的模型、速度与思考选择器，并在输入栏显示 **Model: <名称>** 控件。该控件打开与原生 Agent 相同的模型菜单，列出 **Default** 和当前 ACP 会话通告的模型，并标记当前选择；如果会话尚未通告模型，菜单会提示暂时没有可选的模型。选中模型会保存一条 Agent 级 ACP 模型请求，并在下一轮生效；如果当前有轮次正在运行，菜单会提示当前回复不会改变。选择 **Default** 会清除该请求，并回退到 profile 的 `model` 配置或 harness 默认值。是否接受请求由 harness 决定；若失败，输入栏会显示错误并提供 **Choose again** 操作，该轮消息不会发送给模型，Holon 也不会静默回退到其他模型。路由细节见[配置模型](configure-models.md)。
- **本地服务商发现** — 免凭据或支持匿名访问的本地服务（如 Ollama、vLLM、Magpie）在启动时不会自动探测。声明服务商、在已配置路由中引用或触发模型刷新后，其模型就会出现在选择器中。
- **语言** — 切换 Web GUI 显示语言，支持英文（EN）和简体中文（ZH-CN）。所有界面文案（导航、按钮、标签、状态消息）都会实时更新，无需重载页面。
- **图像生成** — 直接在设置页配置默认图像生成模型（`image_generation.default`）。模型选择器只显示支持图像生成能力的模型。
- **控制面访问与 Bearer Token** — 在远程访问或开启鉴权的环境中，支持在界面中直接配置并安全存储 Bearer 访问令牌。
- **运行时配置** — 查看当前执行环境、已挂载的 workspaces 和策略快照。
- **Decision 决策设置** — 直接在浏览器中配置决策路由与提供者。支持在远程端点（如 TypeSafe Jev 或 OpenAI 兼容模型）与零外发本地 ONNX 预设之间切换，查看决策遥测数据，并开启或关闭咨询工具访问。
- **设备配对** — 直接在设置页生成 2 分钟有效的一次性配对二维码和快速链接。使用 Holon Android 客户端扫码或在其他浏览器中打开即可快速建立认证会话，无需手动复制或传输长期控制令牌。
- **Tailscale Serve 控制** — 在设置页中查看状态并启停 Tailscale Serve。启用后，系统会自动为当前控制平面配置 Tailscale 内网 HTTPS 访问与证书，无需手动配置反向代理或公网端口转发。

配对默认优先使用有效的 Serve HTTPS 地址，手机须加入相应 tailnet 并具有 ACL 权限；显式自定义地址优先，LAN 仍可作为替代。通过 HTTPS 反向代理访问时可直接使用当前 origin，无需为二维码传 `--advertise`；Web 与 API 须部署在同源根路径。OIDC 用户使用正常登录，不使用票据配对。Serve 需要有效控制认证和包含 loopback 的后端监听，但不要求 LAN on。菜单可在明确启用确认后准备私有 token、必要时重启其管理的 daemon；Web 只提示配置方式。菜单启用 LAN 会监听所有 IPv4 接口（可能包括公网接口），不只单一 LAN 网卡，并保留 loopback 供 Serve 使用。

### 国际化（i18n）

Web GUI 使用 react-i18next 做完整国际化。设置页的语言选择器可在英文和简体中文之间切换。所有界面文案（导航项、按钮标签、表单提示、状态消息和错误页）都会在选中后立即切换。翻译资源与 UI 资源一起编译进内嵌构建，无需外部文件或网络访问。

设置页还包含 **search provider** 区块，可在浏览器中配置网页搜索和原生搜索提供商。

### UI 图标

Web GUI 的状态指示、导航图标和文件浏览器图标现在统一使用 lucide 图标（通过 lucide-react），取代了之前的 Unicode 符号方案。工具提示经过精简以更清晰，面板标题统一使用 `label(N)` 格式。

### 检查器（右侧面板）

查看 Agent 或仪表盘时，右侧面板显示：

- **Agent 身份** — Agent ID、可见性、归属和 profile preset。
- **当前工作** — 进行中的工作项、计划状态和 todo 清单。
- **Token 用量** — 累计及每轮 token 消耗。
- **活跃子 Agent** — 派生的子 Agent 及其状态。
- **工具延迟** — 每个工具的调用次数和总耗时。

右侧面板也承载上下文详情视图。例如，在仪表盘中点击任务会在主视图旁打开**任务详情**面板，显示状态、类型、命令、workdir 和输出。对于派生的子 Agent 任务，点击打开会话按钮即可通过应用内导航无刷新切换至子 Agent 对话视图，并可通过返回链接随时回到父 Agent 界面。
右侧面板打开时会自动刷新，折叠后停止后台读取；任务与工作项详情会在原位更新。

右侧面板支持展开为全屏模式；模型菜单通过固定定位 portal 渲染，不会被布局溢出裁剪。

## 远程访问

Web GUI 兼容 Holon 的远程访问模式。daemon 配置为远程访问（tunnel、tailnet 或 LAN）后，通过同一端点打开 GUI URL：

```bash
# 示例：从同一网络中的另一台机器经 LAN 访问
http://<daemon-host>:7878/
```

从不同来源访问时需要配置 CORS。详见[远程访问](/zh-CN/guides/connect-remote-runtime)和[配置](/zh-CN/reference/configuration)。

## 内嵌构建与开发构建

| 模式 | 访问方式 | 适用场景 |
|------|--------------|-------------|
| **内嵌**（默认） | `holon daemon start` → `/` | 日常使用 |
| **开发服务器** | `cd web-gui/app && npm run dev` | UI 开发 |

内嵌构建在发布时通过 `rust-embed` 编译进 `holon` 二进制。生产使用无需单独执行 `npm` 安装或构建。

做 UI 开发时启动开发服务器：

```bash
cd web-gui/app
npm install
npm run dev
```

开发服务器支持热重载，没有 Holon 服务端在运行时使用 fixture 数据。可设置 `HOLON_API_PROXY_TARGET` 把开发服务器的 `/api` 代理指向运行中的 Holon daemon（默认 `http://127.0.0.1:7878`）。

## 性能诊断

Web GUI 通过 `/api/control/runtime/performance` 暴露运行时性能指标。该端点返回按阶段分组的细粒度计时数据：

| 分组 | 指标 |
|-------|---------|
| `turn.*` | 总轮次时间、上下文构建、provider 轮次、工具执行、清理 |
| `provider.*` | 请求构建、轮次总计、重试延迟 |
| `tool.execution` | 工具执行累计计时 |
| `storage.*` | 事件追加和状态持久化计时 |
| `projection.*` | Agent 状态投影子步骤（任务、定时器、工作项等） |
| `http.*` | 按路由的 HTTP 响应计时 |
| `scheduler.*` | 按结果的轮询延迟 |

每个指标包含 `count`、`total_ms`、`max_ms` 和 `avg_ms`。可用来诊断慢轮次、找出耗时的工具，或长期跟踪 provider 延迟。

### Job 监控

skill 安装这类长时间操作会作为可跟踪的任务运行，而不是阻塞请求：

- **就地进度** — Skills 页面为运行中的任务显示进度指示器，完成时给出成功或错误反馈。
- **Job 状态** — API 客户端可通过 `/api/jobs/{job_id}` 查看进度和错误。

## 另请参阅

- [创建你的第一个 Agent](../getting-started/first-agent.md) — 初次使用教程
- [连接远程 Holon 运行时](/zh-CN/guides/connect-remote-runtime) — 从另一台机器使用 GUI
- [排查 Holon 任务问题](/zh-CN/guides/troubleshooting) — 诊断常见问题
- [配置参考](/zh-CN/reference/configuration) — CORS、端口和控制平面设置
- [配置 OIDC 身份认证](/zh-CN/guides/configure-oidc-authentication.md) — 设置团队 SSO 与会话策略
