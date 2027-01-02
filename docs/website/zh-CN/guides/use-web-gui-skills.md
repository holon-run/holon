---
title: "Web GUI：模板、Skill 与 Job"
summary: 从模板创建 Agent，查看 Skill 安装进度。
order: 173
---

# Web GUI：模板、Skill 与 Job

从模板创建 Agent 后，可以在 Skill 库安装或更新 Skill。重试安装前，先查看后台 Job 的状态。

返回[使用 Web GUI](./use-web-gui.md)。

## Agent 模板

可以直接在 Web GUI 中浏览、安装模板并据此创建 Agent。Agent 模板现在位于**设置 → 资源库**中的标签页，可从左侧边栏底部的**设置**菜单进入，也可直接访问 `/templates`：

- **模板目录** — 浏览已安装模板的显示名、描述和来源信息（本地、远程 URL 或已同步来源）。
- **创建 Agent** — 点击模板打开已预填模板选择器的“创建 Agent”对话框。Agent 会按模板的角色契约和预装 skills 初始化。
  对话框中的**执行驱动**默认使用**自动（沿用模板，未指定时使用 Native）**：跟随模板的驱动设置，模板未指定时使用 Native；选择 **Native** 会强制使用 Holon 的 native 驱动，选择 **ACP** 则可选择执行环境（Harness Profile）与可选的 ACP 模型 ID。选择 ACP 时，可选 profile 来自运行时上报的内置 profile 列表，并标出已配置的默认项；运行时不检查对应的执行环境是否已安装或已认证。
- **远程来源** — 查看和管理已配置的远程模板来源（GitHub 仓库）。daemon 启动时会从这些来源同步模板。
- **模板详情** — 点击模板查看完整元数据，包括模板 manifest、预装 skills 和来源。

命令行管理模板见 [Agent 模板指南](/zh-CN/reference/agent-templates.md)。

## Skill 管理

在浏览器中管理 Skill Library 和 Agent skills：

- **库目录** — 浏览本地 Skill Library 中注册的全部 skills，含名称、描述和来源信息。
- **添加 skill** — 从本地路径、远程 URL 或 GitHub `uses` 简写导入 skill。
- **移除 skill** — 从库中移除 skill。
- **启用/停用** — 用开关按 Agent 启用或停用单个 skill，并可查看每个 Agent 当前生效的 skills。
- **Skill 详情** — 点击 skill 查看完整元数据，包括 scope、source root 和发现路径。

Skill 管理页面位于**设置 → 资源库**中的标签页，可从左侧边栏底部的**设置**菜单进入，也可直接访问 `/skills`。

通过 Web GUI 安装 skill 是**非阻塞**的：在浏览器中添加 skill 后，安装会作为后台任务运行（见 [Job API](#job-监控)）。进度指示器显示当前状态，任务状态存在 localStorage 中，刷新页面也能继续跟踪。

Skills 页面还支持**更新**已安装的 skill。远程来源中发布了新版本的 skill 会显示更新按钮，点击后会创建一个拉取最新版本的目录更新任务。任务完成后就地显示成功或错误反馈，更新任务同样以后台任务运行（见 [Job API](#job-监控)）。Skill 目录更新也作为任务运行。

命令行管理 skill 见 [Skills 指南](/zh-CN/reference/skills.md)。

## Job 监控

skill 安装这类长时间操作会作为可跟踪的任务运行，而不是阻塞请求：

- **就地进度** — Skills 页面为运行中的任务显示进度指示器，完成时给出成功或错误反馈。
- **Job 状态** — API 客户端可通过 `/api/jobs/{job_id}` 查看进度和错误。
