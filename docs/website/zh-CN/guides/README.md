---
title: 指南
summary: 完成特定任务、验证交付成果并排查常见问题的操作指南。
order: 30
---

# 指南

按任务选择指南。每篇指南都列出了前置条件、操作步骤和验证方法。如果你还没成功运行过一次请求，请先看[开始使用](../getting-started/)。

本页和侧栏按相同的任务分组。要接入外部服务，请看**连接器与集成**。要安排周期性任务，请看**持续工作与自动化**。

阅读[概念](../concepts/)了解核心对象与系统边界；查阅[参考](../reference/)获取完整命令语法与 Schema 契约。

<!-- INDEX:START -->

## 创建和定制 Agent

- [在 Web GUI 中从模板创建首个专用 Agent 并跑通测试任务](./create-agent.md)
  在 Web GUI 中审阅并实例化角色模板，确认独立 agent_home 与预置 Skill 到位，并用一个只读测试任务完成初始化验收。
  <!-- mdorigin:index kind=article -->

- [创建并定制专属角色 Agent 与权限边界](./customize-agent.md)
  在 Web GUI 中从模板创建或打开已有角色 Agent，通过自然语言对话将常驻职责、自主权限与审批门禁持久化写入 AGENTS.md 和操作者记忆，并以只读演练核验边界生效。
  <!-- mdorigin:index kind=article -->

- [创建 Agent 模板](./create-agent-template.md)
  编写角色契约，添加可选的 Skill 依赖，并通过新 Agent 验证其有效性。
  <!-- mdorigin:index kind=article -->

- [为 Agent 发现、启用与验证扩展技能](./use-skills.md)
  在自然语言对话中为 Agent 扩展专项能力，在 AGENTS.md 中固化权限边界，并通过轻量测试用例即时验证，无需死记硬背底层 CLI 命令。
  <!-- mdorigin:index kind=article -->

- [编写与验证 Skill](./write-skill.md)
  编写轻量级 SKILL.md 工作流，为测试 Agent 启用并验证其加载与遵循情况。
  <!-- mdorigin:index kind=article -->

## 持续工作与自动化

- [在自己的电脑上运行常驻 AI 助手](./run-always-on-local-assistant.md)
  把你已经在用的本地模型（Ollama、vLLM 或其他 OpenAI 兼容端点）接入 Holon，升级为关闭聊天窗口后仍在干活的常驻助手：任务状态存入 WorkItem 跨会话存续、按计划定时唤醒，并从手机或其他设备验收结果。
  <!-- mdorigin:index kind=article -->

- [运行无须值守的长周期任务与恢复](./run-long-lived-task.md)
  在对话中向 Agent 交代长周期研发目标，利用持久化 WorkItem 与后台任务实现零 Token 休眠，在断开连接或跨设备时平滑恢复。
  <!-- mdorigin:index kind=article -->

- [让 Agent 执行定时巡检与周期性任务](./schedule-agent-work.md)
  在对话中让 Agent 配置持久化定时器与日历调度，设定只读巡检安全边界，跨会话查看唤醒简报并安全注销定时任务。
  <!-- mdorigin:index kind=article -->

- [通过 HTTP 自动化执行](./automate-over-http.md)
  鉴权接入、提交单一跟踪目标、跟进执行状态并获取完成报告。
  <!-- mdorigin:index kind=article -->

## 多 Agent 协作

- [将复杂任务安全委派给子 Agent 并验收交付](./delegate-work.md)
  判断何时联系对等 Agent，何时启动子 Agent。核验并保存成果后，再清理临时实例。
  <!-- mdorigin:index kind=article -->

- [为不同角色规划与隔离 Agent Skills](./organize-agent-skills-and-roles.md)
  避免技能杂乱与指令冲突：为不同长期 Agent 分配聚焦的技能集、角色边界与独立工作区根，保持上下文清晰。
  <!-- mdorigin:index kind=article -->

## 连接器与集成

- [接入 MCP 事件源与工具](./connect-mcp-event-sources.md)
  注册 MCP 连接器，向 Agent 授权，通过内置 Inbox 订阅事件，并在不暴露凭据的前提下调用工具。
  <!-- mdorigin:index kind=article -->

- [将 HTTP API 接入为 Agent 工具](./connect-http-connectors.md)
  将 OpenAPI、GraphQL 或 JSON-RPC 服务注册为连接器，授权 Agent 使用该连接器，并在不暴露凭据的前提下调用。
  <!-- mdorigin:index kind=article -->

- [开发 AgentInbox 插件](./develop-agentinbox-plugin.md)
  用 Python 编写 MCP 轮询插件，离线验证协议，再向 Holon Agent 的收件箱投递一条事件，不唤醒 Agent。
  <!-- mdorigin:index kind=article -->

- [为 Agent 配置外部事件 Webhook：从 GitHub 到即时通讯通知响应](./connect-external-events.md)
  向内置收件箱发送 Webhook，验证投递、确认单条消息，并轮换或吊销回调地址。
  <!-- mdorigin:index kind=article -->

- [用自托管 GlitchTip 把错误告警唤醒 Holon](./glitchtip-error-alerts.md)
  自托管 GlitchTip 作为错误追踪：错误经 Sentry 兼容摄入生成 issue，项目告警 webhook 唤醒 Holon，agent 再用 REST API 核对 issue 与事件。不改 Holon 运行时代码。
  <!-- mdorigin:index kind=article -->

- [用自托管 changedetection.io 让网页变更唤醒 Holon agent](./changedetection-webhook-setup.md)
  自托管 changedetection.io 监控任意网页，检出变更后通过 webhook 回调唤醒 Holon agent：Docker 部署、watch 与通知配置、端到端验证，全程本地闭环。
  <!-- mdorigin:index kind=article -->

- [用外部 Agent Inbox 服务收口通知与异步事件（旧版）](./connect-event-inbox.md)
  维护已部署的独立 @holon-run/agentinbox 服务。新部署请通过 MCP 连接器或 Webhook 将事件接入 Holon 内置 Inbox。
  <!-- mdorigin:index kind=article -->

## 工作区与开发工作流

- [在项目工作区与 Git Worktree 中工作](./work-with-workspaces.md)
  在对话中直接挂载本地代码仓库、在受控 Git Worktree 中隔离编码改动并完成本地验证，安全清理临时工作树而不污染主工作区。
  <!-- mdorigin:index kind=article -->

- [用 Holon 一次跑通或持续跟进 GitHub Issue 与 PR 修复](./run-github-task.md)
  根据场景选择 Web GUI 对话式工作流（适合多轮 PR 反馈、CI 等待与独立 worktree 隔离）或单次执行的 holon solve（适合 CLI 与 CI 批处理），明确前置核验、发布门禁与收尾清理。
  <!-- mdorigin:index kind=article -->

- [搭建持续跟进 PR 的本地 Code Reviewer](./build-code-reviewer.md)
  从 code-reviewer 模板创建审阅 Agent，直接通过对话让它挂载代码库、记录合并权限并订阅 GitHub 事件，持续跟进新提交与 CI 直至合并。
  <!-- mdorigin:index kind=article -->

- [搭建持续同步代码与文档的本地 Docs Steward](./build-docs-steward.md)
  从 docs-steward 模板创建文档维护 Agent，通过对话让它挂载代码仓库、审计代码与文档的不一致漂移，并在独立 Git worktree 中提交带有证据引用的纯文档 PR。
  <!-- mdorigin:index kind=article -->

- [为 Agent 搭建与托管本地交互应用](./host-local-apps.md)
  在对话中直接让 Agent 在其 apps 目录下创建可视化任务看板，使用 window.Holon.request() 提交结构化请求并实时接收队列事件，无需手动查找目录或执行 CLI 命令。
  <!-- mdorigin:index kind=article -->

## 调研与网页工具

- [用 research-steward 模板构建可溯源的调研与决策简报工作流](./build-research-steward.md)
  在 Web GUI 中从 research-steward 模板创建专用调研 Agent，通过自然语言驱动问题界定、一手来源台账、引用核验与结构化决策简报生成，并跨会话跟进待核验队列。
  <!-- mdorigin:index kind=article -->

- [搭建 AI Agent 生态研究员：跨多开源项目的持续深度调研](./build-agent-ecosystem-researcher.md)
  复用 Research Steward 模板与多 Workspace 机制。深入剖析 Agent 自动维护知识库的底层原理，展示让 Agent 自动克隆挂载仓库、精简指令交互，以及移动端随手转发链接的异步调研工作流。
  <!-- mdorigin:index kind=article -->

- [获取与搜索网络内容](./use-web-tools.md)
  在搜索与抓取之间做取舍，并在保持审慎的前提下阅读外部网页产物。
  <!-- mdorigin:index kind=article -->

- [用自托管 SearXNG 配置 Holon WebSearch 搜索后端](./searxng-websearch-provider.md)
  使用 Docker 自托管 SearXNG 开源元搜索引擎，为 Holon 提供免云端凭据的 WebSearch 本地搜索后端：容器部署调优、配置接入与端到端验证排错。
  <!-- mdorigin:index kind=article -->

## 模型、记忆与图像

- [配置与切换大模型：从本地 Ollama 到多云灾备](./configure-models.md)
  从本地零成本离线运行 Ollama 到云端主流模型接入，在对话中随时自检生效模型，并配置自动多云灾备回退链保障高可用。
  <!-- mdorigin:index kind=article -->

- [配置咨询决策子系统](./configure-decision-subsystem.md)
  选择决策模型路由、设置调用限额，并验证决策建议或显式弃权行为。
  <!-- mdorigin:index kind=article -->

- [管理 Agent 记忆：从长期偏好沉淀、原始历史检索到过期记忆核验与纠偏](./manage-agent-memory.md)
  在自然语言对话中让 Agent 沉淀操作偏好与长期事实，利用强原始历史检索避免信息丢失与幻觉，并在环境变更时核验与修剪过期矛盾记忆。
  <!-- mdorigin:index kind=article -->

- [生成图片](./generate-image.md)
  编写提示词、生成图片并在磁盘中定位产物。
  <!-- mdorigin:index kind=article -->

- [用视觉工具检查图片](./inspect-image.md)
  让视觉模型观察本地图片并解读画面内容。
  <!-- mdorigin:index kind=article -->

## 客户端与远程访问

- [使用 Web GUI](./use-web-gui.md)
  登录后发送第一条请求，跟踪任务并核对结果。
  <!-- mdorigin:index kind=article -->

- [Web GUI：仪表盘、会话与检查器](./use-web-gui-conversation.md)
  查看 Agent 动态、搜索记忆并检查轮次详情。
  <!-- mdorigin:index kind=article -->

- [Web GUI：工作区文件与 Finder](./use-web-gui-files.md)
  预览或下载工作区文件，在 macOS 上启用 Finder 集成。
  <!-- mdorigin:index kind=article -->

- [Web GUI：模板、Skill 与 Job](./use-web-gui-skills.md)
  从模板创建 Agent，查看 Skill 安装进度。
  <!-- mdorigin:index kind=article -->

- [Web GUI：设置、语言与图标](./use-web-gui-settings.md)
  管理模型、连接器、凭据、设备配对与显示语言。
  <!-- mdorigin:index kind=article -->

- [Web GUI：远程访问、构建与性能诊断](./use-web-gui-diagnostics.md)
  检查远程访问、区分构建方式并查看轮次各阶段耗时。
  <!-- mdorigin:index kind=article -->

- [连接到远程 Holon 运行时](./connect-remote-runtime.md)
  从另一台电脑或手机访问远程运行时，验证连接并查回已有任务结果。
  <!-- mdorigin:index kind=article -->

- [使用 iOS 客户端连接](./connect-ios-client.md)
  配置原生 iOS 客户端，与运行中的 Holon 守护进程配对，在 iPhone 和 iPad 上查看产物与文件并举报 AI 内容。
  <!-- mdorigin:index kind=article -->

- [使用 Android 客户端连接](./connect-android-client.md)
  配置原生 Android 客户端，与运行中的 Holon 守护进程配对，并在移动设备上管理 Agent。
  <!-- mdorigin:index kind=article -->

## 部署与团队管理

- [重启后让常驻助手自己回来：systemd / launchd](./run-at-boot-systemd-launchd.md)
  在 Linux 上用 systemd 用户单元、在 macOS 上用 launchd LaunchAgent 守护 holon serve；保持同一个 HOLON_HOME 与 Token 文件，并在真实重启后验证三件事：守护状态、手机配对、未收尾的 WorkItem。
  <!-- mdorigin:index kind=article -->

- [在离线与自托管环境中运行私有 Agent：从 Ollama 到私有搜索与本地工具链](./run-offline-private-agent.md)
  把 Holon 运行时部署在纯断网离线或内网自托管环境中：锁定本地 Ollama/vLLM 模型与禁用云端回退，配置 SearXNG 私有搜索或命令型本地检索、WebFetch 内网白名单、本机工具链边界，并在对话中完成验证。
  <!-- mdorigin:index kind=article -->

- [与团队共用 AI 助手](./share-with-your-team.md)
  在共享服务器部署 Holon、配置团队单点登录，全组协同交办任务给同一个长期 AI 助手并跟踪进度。
  <!-- mdorigin:index kind=article -->

- [配置 OIDC 认证](./configure-oidc-authentication.md)
  配置 OpenID Connect 单点登录、团队共享运行时提示词审计与会话超时策略。
  <!-- mdorigin:index kind=article -->

- [用 Google Workspace 配置 OIDC 单点登录](./google-workspace-oidc-authentication.md)
  在 Google Cloud 中创建 OAuth 客户端，把 Google Workspace 作为 Holon 的身份提供商，并完成组织准入、配置与验证。
  <!-- mdorigin:index kind=article -->

- [用自托管 GitLab CE 配置 OIDC 单点登录](./gitlab-ce-oidc-authentication.md)
  自托管 GitLab CE 作为 Holon 的 OIDC 身份提供商：部署实例、创建 OAuth 应用、配置 Holon 并完成端到端验证，全程不依赖任何外部账号。
  <!-- mdorigin:index kind=article -->

- [用自托管 Keycloak 配置 OIDC 单点登录](./keycloak-oidc-authentication.md)
  自托管 Keycloak 作为 Holon 的 OIDC 身份提供商：Docker 部署、创建 realm 与客户端、配置 Holon 并完成端到端验证，全程不依赖任何外部账号。
  <!-- mdorigin:index kind=article -->

- [用自托管 Casdoor 配置 OIDC 单点登录](./casdoor-oidc-authentication.md)
  自托管 Casdoor 作为 Holon 的 OIDC 身份提供商：Docker 部署、初始化组织与应用、配置 Holon 并完成端到端验证，全程不依赖任何外部账号。
  <!-- mdorigin:index kind=article -->

## 运维与故障排查

- [实时观察、追踪与验收 Agent 工作进展](./observe-agent-work.md)
  在 Web GUI 中实时追踪 Agent 执行状态与动态 Todo 清单，在自然语言对话中排查等待门禁，并验收权威完成简报与交付产物，无需 SSH 登录终端排查日志。
  <!-- mdorigin:index kind=article -->

- [排查卡住或无响应的 Agent 任务](./troubleshooting.md)
  在 Web GUI 对话中优先自检卡住、长时间无输出或失败的 Agent 任务：区分正常的 WaitFor 挂起等待与真实阻塞，逐层核查 TaskStatus 与子 Agent 状态、模型路由、工作树冲突及守护进程故障，并安全恢复推进。
  <!-- mdorigin:index kind=article -->

- [配置可观测性](./configure-observability.md)
  导出追踪 Trace、抓取受保护的指标端点，并将遥测通道与业务执行独立核验。
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
