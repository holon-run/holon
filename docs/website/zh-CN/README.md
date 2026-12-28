---
title: 一个人，一支 AI 团队
summary: "Holon 是面向独立开发者、一人公司与精简小团队的开源常驻 AI 团队工作台。自部署在电脑或服务器上，连接外部事件与工具，驱动多模型与 ACP 编码 Harness 持续推进工作。"
order: 1
---

<div class="home-page home-page--zh">
<section class="home-hero">
<div class="home-hero__copy">

<p class="home-eyebrow">面向独立开发者、一人公司与精简小团队</p>

# 一个人，<span class="home-nowrap">一支常驻在岗的 AI 团队。</span>

<p class="home-hero__lede">在自己的电脑或服务器上运行开源的 Holon。给不同 Agent 分配研发、审阅、调研、文档和运营等长期职责，通过内置收件箱持续感知外部事件、调用服务连接器与外部编码 Harness 推进工作，遇到需要拍板的事再来找你或团队成员。</p>

<div class="home-actions">
<a class="home-button home-button--primary" href="#install">安装并开始</a>
<a class="home-button home-button--quiet" href="#positioning">看它与编码 CLI 有何不同 ↓</a>
</div>

<ul class="home-trust-strip" aria-label="核心运行时特性">
<li>云端与本地模型（Ollama / vLLM）</li>
<li>ACP 外部编码 Harness</li>
<li>40+ 连接器与 Event Inbox</li>
<li>等待期零 Token 消耗</li>
</ul>

</div>
<div class="home-stage" data-stage-tabs id="release-example">
<div class="home-stage__bar">
<div class="home-stage-tablist" role="tablist" aria-label="工作台界面切换" hidden>
<button type="button" role="tab" data-stage-tab="web" aria-selected="true">Web 工作台</button>
<button type="button" role="tab" data-stage-tab="tui" aria-selected="false">终端 · TUI 与 CLI</button>
<button type="button" role="tab" data-stage-tab="mobile" aria-selected="false">手机端 · iOS 与 Android</button>
</div>
</div>
<div class="home-stage__panel" data-stage-panel="web">
<a class="home-stage__shot" href="/assets/home-workbench-zh-CN.webp" aria-label="查看 Holon Web 工作台截图大图">
<img src="/assets/home-workbench-zh-CN.webp" width="1600" height="1003" alt="Holon Web 工作台：左侧展示主助手 Holon Bot 与 Leo（代码审阅）、Maya（技术文档）、Nora（内容与增长）四个常驻角色，中间汇总文档与宣发草稿进展，右侧显示 v0.62 发布工作项的计划、阻塞原因与待办清单。" fetchpriority="high" decoding="async">
</a>
</div>
<div class="home-stage__panel" data-stage-panel="tui" hidden>
<div class="home-terminal" role="region" aria-label="在终端通过 CLI 与 TUI 查看 Holon Bot 统筹多角色推进 v0.62 发布">
<div class="home-terminal__chrome" aria-hidden="true"><span class="home-terminal__dots"><i></i><i></i><i></i></span><span class="home-terminal__title">holon — 本地后台服务 · 127.0.0.1:7878</span></div>
<div class="home-terminal__body">
<div class="home-terminal__line"><span class="home-terminal__prompt">$</span> <span class="home-terminal__cmd">holon work-item list</span></div>
<div class="home-terminal__line home-terminal__line--head">WORK ITEM              AGENT          STATUS    TITLE</div>
<div class="home-terminal__line">launch-v062            holonbot       <span class="home-terminal__badge home-terminal__badge--wait">blocked</span>   统筹 v0.62 发布：代码、文档与宣发</div>
<div class="home-terminal__line">demo-leo-work          leo-reviewer   <span class="home-terminal__badge home-terminal__badge--wait">blocked</span>   跟进 PR #128：等待构建与回归测试 CI</div>
<div class="home-terminal__spacer"></div>
<div class="home-terminal__line"><span class="home-terminal__prompt">$</span> <span class="home-terminal__cmd">holon tail --agent holonbot --include-progress</span></div>
<div class="home-terminal__line"><span class="home-terminal__time">10:11</span> <span class="home-terminal__tag home-terminal__tag--ok">maya-docs</span>    已同步快速安装指南与移动端扫码配对文档</div>
<div class="home-terminal__line"><span class="home-terminal__time">10:13</span> <span class="home-terminal__tag home-terminal__tag--ok">nora-growth</span>  已起草 v0.62 发布博客与社媒版本亮点</div>
<div class="home-terminal__line"><span class="home-terminal__time">10:15</span> <span class="home-terminal__tag home-terminal__tag--wait">parked</span>       等待 Leo 回传 PR #128 CI 结果，发布前请你确认</div>
<div class="home-terminal__spacer"></div>
<div class="home-terminal__line"><span class="home-terminal__prompt">$</span> <span class="home-terminal__cmd">holon tui</span></div>
<div class="home-terminal__line home-terminal__line--muted">▸ 已连接本地运行时 · 4 个常驻 Agent 在线 · 2 项已完成，等待 CI 与拍板确认</div>
</div>
</div>
</div>
<div class="home-stage__panel" data-stage-panel="mobile" hidden>
<div class="home-mobile-stage" role="region" aria-label="连接到同一常驻服务的 Holon 手机客户端查看多角色协调进展">
<div class="home-phones" aria-hidden="true">
<div class="home-phone">
<div class="home-phone__notch"><span>9:41</span><i></i><span>5G</span></div>
<div class="home-phone__top"><strong>Holon</strong><span class="home-phone__live">dev-server</span></div>
<div class="home-phone__search">搜索常驻 Agent…</div>
<div class="home-phone__list">
<div class="home-phone__row home-phone__row--active"><span class="home-phone__dot home-phone__dot--wait"></span><div><strong>Holon Bot</strong><small>统筹 v0.62 发布：代码、文档…</small></div><em>等确认</em></div>
<div class="home-phone__row"><span class="home-phone__dot home-phone__dot--wait"></span><div><strong>Leo · 代码审阅</strong><small>跟进 PR #128：等待回归 CI</small></div><em>等 CI</em></div>
<div class="home-phone__row"><span class="home-phone__dot home-phone__dot--ok"></span><div><strong>Maya · 技术文档</strong><small>安装与配对指南已更新</small></div></div>
<div class="home-phone__row"><span class="home-phone__dot home-phone__dot--ok"></span><div><strong>Nora · 内容与增长</strong><small>发布博客与社媒草稿就绪</small></div></div>
</div>
</div>
<div class="home-phone">
<div class="home-phone__notch"><span>9:42</span><i></i><span>5G</span></div>
<div class="home-phone__top"><span>‹ Holon Bot</span><span class="home-phone__chip">文件</span></div>
<div class="home-phone__card">
<span class="home-phone__kicker">V0.62 发布 · 协调简报</span>
<strong>文档与宣发草稿就绪，等待 CI</strong>
<p>Maya 已更新配对文档，Nora 已备好发布文章初稿；仅剩 Leo 跟进的 PR #128 等待 CI。</p>
<div class="home-phone__trace">▸ 已折叠 3 条角色回传与核对记录</div>
</div>
<div class="home-phone__wait">等待 PR #128 CI 与对外发布确认</div>
<div class="home-phone__composer"><span>Leo 确认 CI 通过后即可发布</span><b>↑</b></div>
</div>
</div>
<div class="home-mobile-stage__info">
<span class="home-mobile-stage__kicker">HOLON AGENT REMOTE · IOS &amp; ANDROID</span>
<h3>离开工位，也能随时查看汇总、拍板放行。</h3>
<ul class="home-mobile-stage__list">
<li><strong>扫码一键配对</strong> — 扫描 Web 工作台或 macOS 菜单栏二维码即可连接，可吊销凭据安全存入系统钥匙串。</li>
<li><strong>结果优先时间线</strong> — 直接阅读 Holon Bot 的协调简报或打开 Nora 的草稿文件，底层日志默认折叠不刷屏。</li>
<li><strong>一句话恢复推进</strong> — 在路上确认对外宣发或补充取舍要求，挂起中的工作项收到回复即刻继续。</li>
</ul>
<div class="home-mobile-stage__links">
<a href="https://apps.apple.com/us/app/holon-agent-remote/id6819978897">iOS App Store ↗</a>
<a href="https://github.com/holon-run/holon/releases/download/v0.64.0/holon-android-v0.64.0.apk">下载 Android APK ↗</a>
<a href="/zh-CN/guides/connect-ios-client">iOS 配对指南 →</a>
</div>
</div>
</div>
</div>
<div class="home-stage__callouts">
<div class="home-stage__callout"><span>01 · 代码审阅</span><strong>还差一项检查</strong><p>Leo 正在跟进 PR #128。CI 还没跑完，暂时不能发版。</p></div>
<div class="home-stage__callout"><span>02 · 文档与运营</span><strong>两份材料已经可以看了</strong><p>趁着 CI 还在跑，Maya 更新了使用指南，Nora 写好了发布公告草稿。</p></div>
<div class="home-stage__callout"><span>03 · 由你决定</span><strong>现在就能审稿</strong><p>你在手机上看一眼 Holon Bot 的汇总，就可以先审稿，等检查结果出来再决定何时发布。</p></div>
</div>
</div>

<div class="home-mobile" id="clients" role="group" aria-labelledby="clients-title">
<div class="home-mobile__header">
<h2 id="clients-title">多端客户端</h2>
<span>配对连接电脑或服务器上的 Holon 服务</span>
</div>
<div class="home-client-pills">
<a class="home-pill" href="https://apps.apple.com/us/app/holon-agent-remote/id6819978897">iOS · App Store ↗</a>
<a class="home-pill" href="https://github.com/holon-run/holon/releases/download/v0.64.0/holon-android-v0.64.0.apk">下载 Android APK ↗</a>
<a class="home-pill" href="https://github.com/holon-run/holon/releases/latest">macOS 菜单栏应用 (.dmg) ↗</a>
</div>
<p class="home-mobile__links"><a href="https://getholon.cn/">中国大陆下载镜像 ↗</a> · <a href="https://testflight.apple.com/join/XkTfN12S">iOS · TestFlight 测试版 ↗</a></p>
</div>
</section>

<section class="home-section home-positioning-section" id="positioning">
<div class="home-section__intro">
<p class="home-kicker">为什么选择 Holon</p>

## 补齐单次编码会话之外的常驻外循环。

你不需要换掉顺手的编码工具。当工作跨越几个小时甚至几天、涉及外部消息变化或需要多人接力时，单靠终端会话或桌面多开窗口很难兜住全局。

</div>
<div class="home-positioning-grid">
<article class="home-positioning-card">
<span class="home-positioning-card__tag">对比单会话编码 CLI（Claude Code · Codex 等）</span>
<h3>从“人守着会话跑”到“角色常驻跟进”</h3>
<p>编码 CLI 擅长单次对话内的读写代码与测试，但窗口一关推进就停。Holon 用持久化 <code>WorkItem</code> 记住目标与等待条件，关掉客户端照常跟进；还能通过标准 <strong>ACP 协议</strong>直接拉起外部专业编码 Harness 作为子 Agent 协同干活。</p>
</article>
<article class="home-positioning-card">
<span class="home-positioning-card__tag">对比桌面多开面板（T3 Code · Orca · Cindy 等）</span>
<h3>从“手动切窗口传话”到“事件降噪唤醒”</h3>
<p>桌面多开面板方便在一台电脑上并排看多个编码线程，但仍要靠人盯着状态做中转。Holon 内置 <strong>Event Inbox</strong> 与 40+ 服务连接器，自动接收 GitHub PR/CI、飞书、Telegram 与邮件动态，去重聚合后再按需唤醒对应角色。</p>
</article>
<article class="home-positioning-card">
<span class="home-positioning-card__tag">对比碎片化聊天流或封闭云端托管</span>
<h3>跑在自己环境里的多端与小团队现场</h3>
<p>代码库、完整本地工具链、模型路由与记忆都留在你自己的电脑或服务器上。同一个常驻服务同时连接 Web、TUI 与手机端，既适合一个人离开工位随时拍板，也支持小团队同事与常驻 Agent 围绕同一工作项接力推进。</p>
</article>
</div>
<p class="home-positioning-more"><a href="/zh-CN/concepts/architecture-comparison">阅读完整的运行时架构与工具选型对比 →</a></p>
</section>

<section class="home-section home-product" id="architecture">
<div class="home-section__intro">
<p class="home-kicker">运行时闭环</p>

## 向外连接事件与工具，向内<span class="home-nowrap">调度多模型</span>与<span class="home-nowrap">外部 Harness。</span>

在开发机或团队 Linux 服务器上启动一个后台服务：左侧接入你和团队成员的多端界面与 40+ 外部服务事件，中间由常驻运行时统一管理收件箱、角色与工作项，右侧按任务特征灵活驱动原生大模型或 ACP 编码 Harness 在工作区落地执行。

</div>
<figure class="home-architecture-figure">
<picture class="home-architecture">
<source media="(max-width: 640px)" srcset="/assets/runtime-architecture-v2-zh-narrow.svg" width="480" height="620">
<img src="/assets/runtime-architecture-v2-zh.svg" width="1200" height="390" alt="Holon 运行时架构：多端与小团队接入及 40+ 连接器输入事件连接至你的电脑或服务器上的 Holon 常驻服务（Event Inbox、Agents & WorkItems、Connectors Host），调度 Native 多模型与 ACP 外部编码 Harness 在独立工作区与 Git Worktree 中执行。" loading="lazy" decoding="async">
</picture>
</figure>
<div class="home-team-points">
<div><h3>双向连接外部系统</h3><p>既能通过内嵌 UXC 按需调用 MCP、OpenAPI、GraphQL 与 JSON-RPC 工具，也能通过内置 Event Inbox 持续订阅外部变更并合并唤醒。</p></div>
<div><h3>双模执行不绑死单一栈</h3><p>日常值守、调研与跨角色协调可直接跑在原生云端或本地模型上；重度代码实现可通过 ACP 协议委派给外部编码 Harness 执行。</p></div>
<div><h3>从一个人延伸到小团队</h3><p>先在个人机器上配对手机跨端使用；团队扩大后部署到共享服务器，人类成员与常驻角色在同一个 WorkItem 上共享进展与产物。</p></div>
</div>
<p class="home-product__caption">持续跟进需要运行 Holon 的电脑或服务器及后台服务保持开启。<a href="/zh-CN/guides/connect-mcp-event-sources">MCP 事件与连接器指南 →</a> · <a href="/assets/lite-paper/holon-lite-paper-zh-CN.pdf" type="application/pdf" hreflang="zh-CN" aria-label="阅读中文版 Holon Lite Paper（PDF）">产品白皮书 (PDF) ↗</a></p>
</section>

<section class="home-section home-features-section" id="capabilities">
<div class="home-section__intro">
<p class="home-kicker">关键特性</p>

## 支撑常驻团队长期运转的六项核心能力。

把长期职责拆解为可核验、可恢复、可扩展的运行时原语，而不是靠超长会话上下文硬撑。

</div>
<div class="home-features-grid">
<article class="home-feature-card">
<span class="home-feature-card__num">01 · EVENT INBOX</span>
<h3>内置事件收件箱与聚合降噪</h3>
<p>原生支持 MCP Events（<code>SEP-3415</code>）与内置收件箱 Webhook。利用 <code>follow-pr</code> 等聚合策略与静默窗口把并发 CI 和评论合并后再唤醒 Agent，挂起期间零 Token 消耗。</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">02 · 40+ CONNECTORS</span>
<h3>多协议连接器目录与宿主凭据代管</h3>
<p>官方目录提供 GitHub、Gitea、飞书、Telegram、企微、邮件、Todoist、Playwright 等 40+ 声明式包。API Key 与 OAuth 令牌保存在宿主机凭据库，由运行时代理调用。</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">03 · ACP HARNESS DRIVER</span>
<h3>ACP 驱动外部专业编码 Harness</h3>
<p>通过 Agent Client Protocol（内置 Antigravity <code>agy acp</code>，支持自定义 ACP Profile）将外部编码 Harness 作为受监督子 Agent 拉起、复用会话上下文并在空闲时自动回收。</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">04 · DURABLE WORKITEMS</span>
<h3>跨会话、跨重启存活的 WorkItem 账本</h3>
<p>每个工作项独立记录目标、计划、阶段产物与待确认阻塞原因。无论关闭终端、切换设备还是重启守护进程，任务都能沿着落盘状态原地接着跑。</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">05 · WORKTREES &amp; ROLES</span>
<h3>Git Worktree 与角色级技能隔离</h3>
<p>每个常驻角色拥有独立 <code>agent_home</code>、长期记忆与专属 Skills，避免单 Agent 塞满几十个技能导致指令冲突；并行改代码在受控 Git Worktree 分支中隔离验证。</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">06 · SOLO TO SMALL TEAM</span>
<h3>多端协同与小团队共享现场</h3>
<p>提供 Web 工作台、终端 TUI、macOS 菜单栏及 iOS / Android 原生客户端；共享服务器部署支持 OIDC 单点登录与操作归因，方便人类成员与 Agent 混合协作。</p>
</article>
</div>
</section>

<!-- TEMPLATES:START -->
<!-- 模板卡片由 agent_templates 与 template-display.json 生成。 -->
<!-- TEMPLATES:END -->

<section class="home-section home-start-section" id="install">
<div class="home-start">
<div class="home-start__copy">
<p class="home-kicker">快速开始</p>

## 先从 1 个角色起步，再扩成团队。

无需预先编排多角色流程。安装 Holon 后运行 `holon onboard` 配置云端或本地模型，再用 `holon daemon start` 启动后台服务。

打开 `http://localhost:7878` 或运行 `holon tui`，从现成模板创建第一个常驻角色、绑定所需的连接器跑通一件事，之后随时按需添置新搭档。

<p class="home-start__boundary">推荐版本：<a href="https://github.com/holon-run/holon/releases/tag/v0.64.0">v0.64.0</a></p>

<div class="home-actions">
<a class="home-button home-button--primary" href="/zh-CN/getting-started/">完整安装指南 · 各平台</a>
<a class="home-button home-button--quiet" href="https://github.com/holon-run/holon/releases">下载二进制 ↗</a>
<a class="home-button home-button--quiet" href="https://getholon.cn/">中国大陆下载镜像 ↗</a>
</div>

</div>

<div class="home-start__commands" data-install-tabs>
<div class="home-install-tablist" role="tablist" aria-label="安装方式" hidden>
<button type="button" role="tab" data-install-tab="brew" aria-selected="true">macOS · Homebrew</button>
<button type="button" role="tab" data-install-tab="docker" aria-selected="false">Docker Compose</button>
<button type="button" role="tab" data-install-tab="binary" aria-selected="false">Linux 与二进制</button>
</div>
<div class="home-install-panel" data-install-panel="brew">
<p class="home-start__command-label">macOS · Homebrew</p>

```bash
brew tap holon-run/tap && brew install holon
holon onboard
holon daemon start
```

</div>
<div class="home-install-panel" data-install-panel="docker" hidden>
<p class="home-start__command-label">Docker Compose · 浏览器向导</p>

```bash
git clone https://github.com/holon-run/holon.git && cd holon
docker compose up -d
# 打开 http://localhost:7878/settings 配置模型提供商凭据
```

</div>
<div class="home-install-panel" data-install-panel="binary" hidden>
<p class="home-start__command-label">Linux amd64 / macOS · 预编译二进制</p>

```bash
# 从 https://github.com/holon-run/holon/releases/latest 下载二进制
chmod +x holon && mv holon ~/.local/bin/
holon onboard && holon daemon start
```

</div>
</div>

</div>
</section>

<section class="home-section home-proof">
<div class="home-proof__intro">
<p class="home-kicker">精选文章</p>

## 深入了解架构设计与实战工作流。

看看双向事件连接如何避免淹没 Agent、如何搭建持续跟进 PR 的审阅角色，以及小团队如何与共享 Agent 共事。

</div>
<div class="home-reading-grid">
<a class="home-reading-card" href="/zh-CN/blog/from-tool-calls-to-events">
<img class="home-reading-card__cover home-reading-card__cover--diagram" src="/assets/event-mcp-agent-loop-zh.svg" width="1000" height="436" alt="" loading="lazy" decoding="async">
<span class="home-reading-card__category">01 · 架构设计</span>
<h3>补齐 Agent 连接外部世界的另一半：从主动调工具到持续接事件</h3>
<p>一个 PR 收到多条评审意见、十几项 CI 陆续跑完，什么时候该叫醒 Agent？解析内置连接器与 Event Inbox 的合并唤醒闭环。</p>
<span class="home-reading-card__cta">阅读架构解析 →</span>
</a>
<a class="home-reading-card" href="/zh-CN/blog/one-pr-one-work-item">
<img class="home-reading-card__cover" src="/assets/continuous-pr-reviewer-cover.webp" width="1600" height="900" alt="" loading="lazy" decoding="async">
<span class="home-reading-card__category">02 · 持续工作流</span>
<h3>不止审一次代码：搭建持续跟进 PR 的 Reviewer</h3>
<p>从 code-reviewer 模板起步，约定职责与合并确认门槛，让同一个 Reviewer 持续跟进修订与 CI 直至合并。</p>
<span class="home-reading-card__cta">配置持续审阅 →</span>
</a>
<a class="home-reading-card" href="/zh-CN/blog/agents-in-a-small-team">
<img class="home-reading-card__cover" src="/assets/team-shared-agents-cover.webp" width="1536" height="1024" alt="" loading="lazy" decoding="async">
<span class="home-reading-card__category">03 · 人机团队</span>
<h3>个人有了 AI，团队怎样一起工作？</h3>
<p>从设备故障调查到琴键无声的真机验证，看小团队成员怎样共享常驻 Agent，并沿着同一工作项接力排查。</p>
<span class="home-reading-card__cta">看团队如何协作 →</span>
</a>
</div>
<a class="home-reading-all" href="/zh-CN/blog/">查看全部文章 →</a>
</section>

<section class="home-final">
<div>
<p class="home-kicker">从一个角色开始</p>

## 先交出一件你不想反复盯着的事。

选一件你平时要手动盯着的日常工作，比如跟进 PR 检查、跨仓库技术调研或核对文档变更。从现成模板创建第一个常驻角色，接上所需的连接器，写清哪些节点需要你拍板，剩下的持续跟进交给它。

</div>
<div class="home-final__actions">
<a class="home-button" href="/zh-CN/getting-started/first-agent">创建第一个 Agent</a>
<a href="/zh-CN/guides/">查看任务实战指南 →</a>
<a href="https://groups.google.com/g/holon-pioneers" target="_blank" rel="noreferrer">加入 Holon Pioneers 社区 →</a>
</div>
</section>
</div>

<!-- INDEX:START -->

- [运行时规格](./spec/)
  <!-- mdorigin:index kind=directory -->

- [博客](./blog/)
  <!-- mdorigin:index kind=directory -->

- [开始使用](./getting-started/)
  <!-- mdorigin:index kind=directory -->

- [概念](./concepts/)
  <!-- mdorigin:index kind=directory -->

- [指南](./guides/)
  <!-- mdorigin:index kind=directory -->

- [参考](./reference/)
  <!-- mdorigin:index kind=directory -->

- [维护者](./maintainers/)
  <!-- mdorigin:index kind=directory -->

- [Holon 移动端隐私政策](./privacy.md)
  Holon Android 和 iOS 客户端的数据处理说明。
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
