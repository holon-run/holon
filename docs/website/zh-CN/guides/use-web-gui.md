---
title: 使用 Web GUI
summary: 登录后发送第一条请求，跟踪任务并核对结果。
order: 170
---

# 使用 Web GUI

Holon daemon 内置了 Web GUI。按照下方步骤发送第一条请求并核对结果，或从表中选择你要完成的任务。

| 任务 | 指南页面 |
|------|----------|
| 搜索记忆、检查工作进度或删除轮次内容 | [仪表盘、会话与检查器](./use-web-gui-conversation.md) |
| 预览文件或在 Finder 中打开 | [工作区文件与 Finder](./use-web-gui-files.md) |
| 从模板创建 Agent 或跟踪 Skill 安装进度 | [模板、Skill 与 Job](./use-web-gui-skills.md) |
| 配置模型、凭据或连接器 | [设置、语言与图标](./use-web-gui-settings.md) |
| 检查远程访问或排查轮次耗时 | [远程访问、构建与性能诊断](./use-web-gui-diagnostics.md) |

## 前置条件

- 一个包含内嵌 Web GUI 且已配置可用模型路由的 Holon 运行时。模型配置请参见[配置模型](configure-models.md)。
- 一个可以访问该运行时基础 URL 的浏览器。
- 如果运行时启用了认证，需准备 Control Token 或组织登录账号。若从另一台主机访问，请先参见[连接到远程运行时](connect-remote-runtime.md)。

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

## 发送请求

1. 打开仪表盘并选择一个已有的 Agent，或从模板目录新建一个 Agent。
2. 在让 Agent 读取或修改文件之前，先在侧面板确认 Agent 身份和工作区。
3. 在会话输入框中输入请求。如需做连通性检查，可使用：

   ```text
   Reply with "Web GUI connection verified". Do not change any files.
   ```

4. 等待新的回复。如果 Agent 报告失败或需要查看工具结果，展开该轮次的执行详情。

## 跟踪 WorkItem 或 Task

对于需要跨轮次持续推进的工作，让 Agent 跟踪目标、计划与验收标准，并在右侧面板中查看其当前工作：

- 查看 WorkItem 的计划状态和检查清单，了解当前目标。
- 打开 Task 详情以查看后台命令或子 Agent 的执行结果。对于子 Agent，点击打开会话操作可直接进入子 Agent 的会话，并通过返回按钮回到父 Agent。
- 如果 Agent 处于等待状态，在发送新请求前先查看等待原因；它可能在等待操作者输入、任务结果或外部事件。
- 在接受结果前阅读完成简报并核对承诺的产物。单个 Task 完成并不意味着整个 WorkItem 已经完成。

两者的区别请参阅[工作项与任务](../concepts/work-items-and-tasks.md)。

## 查看结果或文件

1. 阅读 Agent 的完成简报，了解产出结果与验证状态。
2. 点击回复中的文件引用，或在右侧上下文面板打开**文件**标签。
3. 在**文件信息**中核对工作区、执行根与路径。文件位于运行时所在主机，可能并非你打开浏览器的这台电脑。
4. 预览文件内容、切换**源码**查看原始 Markdown，或在预览被截断时下载完整文件。

如何浏览目录和在 Finder 中打开文件，见[工作区文件与 Finder](./use-web-gui-files.md)。

## 页面

- <a id="仪表盘"></a>[仪表盘](./use-web-gui-conversation.md#仪表盘)
- <a id="agent-会话"></a>[Agent 会话](./use-web-gui-conversation.md#agent-会话)
- <a id="删除轮次内容"></a>[删除轮次内容](./use-web-gui-conversation.md#删除轮次内容)
- <a id="搜索"></a>[搜索](./use-web-gui-conversation.md#搜索)
- <a id="键盘快捷键与快速切换"></a>[键盘快捷键与快速切换](./use-web-gui-conversation.md#键盘快捷键与快速切换)
- <a id="检查器右侧面板"></a>[检查器（右侧面板）](./use-web-gui-conversation.md#检查器右侧面板)
- <a id="workspace-文件浏览器"></a>[Workspace 文件浏览器](./use-web-gui-files.md#workspace-文件浏览器)
- <a id="可选的-finder-集成macos"></a>[可选的 Finder 集成（macOS）](./use-web-gui-files.md#可选的-finder-集成macos)
- <a id="agent-模板"></a>[Agent 模板](./use-web-gui-skills.md#agent-模板)
- <a id="skill-管理"></a>[Skill 管理](./use-web-gui-skills.md#skill-管理)
- <a id="job-监控"></a>[Job 监控](./use-web-gui-skills.md#job-监控)
- <a id="设置"></a>[设置](./use-web-gui-settings.md#设置)
- <a id="国际化i18n"></a>[国际化（i18n）](./use-web-gui-settings.md#国际化i18n)
- <a id="ui-图标"></a>[UI 图标](./use-web-gui-settings.md#ui-图标)
- <a id="远程访问"></a>[远程访问](./use-web-gui-diagnostics.md#远程访问)
- <a id="内嵌构建与开发构建"></a>[内嵌构建与开发构建](./use-web-gui-diagnostics.md#内嵌构建与开发构建)
- <a id="性能诊断"></a>[性能诊断](./use-web-gui-diagnostics.md#性能诊断)

## 验证会话

确认测试请求出现在目标 Agent 下并收到了新的回复。若涉及文件操作，打开承诺的产物并核对其执行根。刷新页面，确认持久化后的会话记录和工作状态仍然可见；仅凭实时动画并不能证明结果已保存。

## 故障排查

- **登录循环：** 检查所选的认证模式与浏览器会话状态。如使用 OIDC，请参照[配置 OIDC 认证](configure-oidc-authentication.md)核对回调 URL。
- **页面可打开但请求失败：** 检查 API 来源（origin）、代理路由与认证配置，详见[连接到远程运行时](connect-remote-runtime.md)。
- **没有新动态：** 查看 Agent 的等待原因与 Task 状态。刷新页面一次以区分事件流断开还是工作暂停；在确认请求是否已被接收前，避免重复提交同一请求。
- **Skill 安装仍在进行中：** 重试前先查看对应 Job 的状态；初始请求可能在安装完成前就已返回。
- **文件链接打不开：** 检查已注册的工作区与执行根；已移动或已删除的 worktree 会导致旧引用失效。
- **模型不可用：** 在[配置模型](configure-models.md)中检查服务商凭据与模型路由配置。

## 另请参阅

- [创建你的第一个 Agent](../getting-started/first-agent.md) — 初次使用教程
- [连接远程 Holon 运行时](/zh-CN/guides/connect-remote-runtime) — 从另一台机器使用 GUI
- [排查 Holon 任务问题](/zh-CN/guides/troubleshooting) — 诊断常见问题
- [配置参考](/zh-CN/reference/configuration) — CORS、端口和控制平面设置
- [配置 OIDC 身份认证](/zh-CN/guides/configure-oidc-authentication.md) — 设置团队 SSO 与会话策略
