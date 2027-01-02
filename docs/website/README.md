---
title: Your own always-on AI team
summary: "Build an always-on AI team with Holon, an open-source workbench for solo developers, one-person companies, and small teams. Self-host it to connect external events, tools, and ACP coding harnesses."
order: 1
---

<div class="home-page home-page--en">
<section class="home-hero">
<div class="home-hero__copy">

<p class="home-eyebrow">Built for solo developers, one-person companies, and small teams.</p>

# Your own <span class="home-nowrap">always-on AI team.</span>

<p class="home-hero__lede">Run Holon, an open-source workbench, on your own computer or server. Give agents ongoing roles across engineering, review, research, docs, and operations so they keep following external updates and bring decisions back to you or your teammates.</p>

<div class="home-actions">
<a class="home-button home-button--primary" href="#install">Install and start</a>
<a class="home-button home-button--quiet" href="#release-example">See the team at work ↓</a>
</div>

<ul class="home-trust-strip" aria-label="Core runtime capabilities">
<li>Cloud APIs &amp; local Ollama / vLLM</li>
<li>ACP external coding harnesses</li>
<li>Connectors &amp; built-in Event Inbox</li>
<li>Zero-token sleep while waiting</li>
</ul>

</div>
<div class="home-stage" data-stage-tabs id="release-example">
<div class="home-stage__bar">
<div class="home-stage-tablist" role="tablist" aria-label="Workbench interfaces" hidden>
<button type="button" role="tab" data-stage-tab="web" aria-selected="true">Web Workbench</button>
<button type="button" role="tab" data-stage-tab="tui" aria-selected="false">Terminal · TUI &amp; CLI</button>
<button type="button" role="tab" data-stage-tab="mobile" aria-selected="false">Mobile · iOS &amp; Android</button>
</div>
</div>
<div class="home-stage__panel" data-stage-panel="web">
<a class="home-stage__shot" href="/assets/home-workbench-en.webp" aria-label="View the Holon web workbench screenshot at full size">
<img src="/assets/home-workbench-en.webp" width="1600" height="1003" alt="Holon web workbench: Holon Bot coordinates Leo (Code Review), Maya (Docs), and Nora (Growth) on the left, summarizes completed docs and launch drafts in the center, and tracks the v0.62 release WorkItem checklist and CI wait state on the right." fetchpriority="high" decoding="async">
</a>
</div>
<div class="home-stage__panel" data-stage-panel="tui" hidden>
<div class="home-terminal" role="region" aria-label="Terminal CLI and TUI session inspecting Holon Bot coordinating the v0.62 launch WorkItem">
<div class="home-terminal__chrome" aria-hidden="true"><span class="home-terminal__dots"><i></i><i></i><i></i></span><span class="home-terminal__title">holon — local daemon · 127.0.0.1:7878</span></div>
<div class="home-terminal__body">
<div class="home-terminal__line"><span class="home-terminal__prompt">$</span> <span class="home-terminal__cmd">holon work-item list</span></div>
<div class="home-terminal__line home-terminal__line--head">WORK ITEM              AGENT          STATUS    TITLE</div>
<div class="home-terminal__line">launch-v062            holonbot       <span class="home-terminal__badge home-terminal__badge--wait">blocked</span>   Coordinate v0.62 launch: code, docs &amp; content</div>
<div class="home-terminal__line">demo-leo-work          leo-reviewer   <span class="home-terminal__badge home-terminal__badge--wait">blocked</span>   Follow PR #128: waiting on release CI checks</div>
<div class="home-terminal__spacer"></div>
<div class="home-terminal__line"><span class="home-terminal__prompt">$</span> <span class="home-terminal__cmd">holon tail --agent holonbot --include-progress</span></div>
<div class="home-terminal__line"><span class="home-terminal__time">10:11</span> <span class="home-terminal__tag home-terminal__tag--ok">maya-docs</span>    Updated quickstart &amp; mobile QR pairing guides</div>
<div class="home-terminal__line"><span class="home-terminal__time">10:13</span> <span class="home-terminal__tag home-terminal__tag--ok">nora-growth</span>  Drafted v0.62 launch post &amp; release highlights</div>
<div class="home-terminal__line"><span class="home-terminal__time">10:15</span> <span class="home-terminal__tag home-terminal__tag--wait">parked</span>       Waiting on Leo (PR #128 CI) &amp; your approval to publish</div>
<div class="home-terminal__spacer"></div>
<div class="home-terminal__line"><span class="home-terminal__prompt">$</span> <span class="home-terminal__cmd">holon tui</span></div>
<div class="home-terminal__line home-terminal__line--muted">▸ Attached to local runtime · 4 agents online · 2 todos done, waiting on CI &amp; sign-off</div>
</div>
</div>
</div>
<div class="home-stage__panel" data-stage-panel="mobile" hidden>
<div class="home-mobile-stage" role="region" aria-label="Holon mobile client connected to Holon Bot and specialist agents">
<div class="home-phones" aria-hidden="true">
<div class="home-phone">
<div class="home-phone__notch"><span>9:41</span><i></i><span>5G</span></div>
<div class="home-phone__top"><strong>Holon</strong><span class="home-phone__live">dev-server</span></div>
<div class="home-phone__search">Filter agents...</div>
<div class="home-phone__list">
<div class="home-phone__row home-phone__row--active"><span class="home-phone__dot home-phone__dot--wait"></span><div><strong>Holon Bot</strong><small>Coordinate v0.62 launch: code...</small></div><em>Wait</em></div>
<div class="home-phone__row"><span class="home-phone__dot home-phone__dot--wait"></span><div><strong>Leo · Code Review</strong><small>Follow PR #128: waiting on CI</small></div><em>CI</em></div>
<div class="home-phone__row"><span class="home-phone__dot home-phone__dot--ok"></span><div><strong>Maya · Docs</strong><small>Pairing &amp; CLI guides updated</small></div></div>
<div class="home-phone__row"><span class="home-phone__dot home-phone__dot--ok"></span><div><strong>Nora · Growth</strong><small>Launch post &amp; social draft ready</small></div></div>
</div>
</div>
<div class="home-phone">
<div class="home-phone__notch"><span>9:42</span><i></i><span>5G</span></div>
<div class="home-phone__top"><span>‹ Holon Bot</span><span class="home-phone__chip">Files</span></div>
<div class="home-phone__card">
<span class="home-phone__kicker">V0.62 LAUNCH · BRIEF</span>
<strong>Docs &amp; launch draft ready; waiting on CI</strong>
<p>Maya updated the guides and Nora drafted the launch post. Only PR #128 with Leo is waiting on CI.</p>
<div class="home-phone__trace">▸ 3 role updates &amp; checks collapsed</div>
</div>
<div class="home-phone__wait">Waiting on PR #128 CI &amp; publish sign-off</div>
<div class="home-phone__composer"><span>Publish once Leo confirms CI passes</span><b>↑</b></div>
</div>
</div>
<div class="home-mobile-stage__info">
<span class="home-mobile-stage__kicker">HOLON AGENT REMOTE · IOS &amp; ANDROID</span>
<h3>Step away from your desk without pausing the team.</h3>
<ul class="home-mobile-stage__list">
<li><strong>QR code pairing:</strong> Scan once from the Web UI or macOS menu bar. Revocable credentials stay in your system Keychain.</li>
<li><strong>Result-first timeline:</strong> Read clean briefs and draft files from Holon Bot, Maya, or Nora while raw logs stay collapsed.</li>
<li><strong>Approve on the go:</strong> Sign off on a launch post or steer an ongoing WorkItem in one reply from anywhere.</li>
</ul>
<div class="home-mobile-stage__links">
<a href="https://apps.apple.com/us/app/holon-agent-remote/id6819978897">iOS App Store ↗</a>
<a href="https://github.com/holon-run/holon/releases/download/v0.65.0/holon-android-v0.65.0.apk">Android APK ↗</a>
<a href="/guides/connect-ios-client">iOS pairing guide →</a>
</div>
</div>
</div>
</div>
<div class="home-stage__callouts">
<div class="home-stage__callout"><span>01 · Code review</span><strong>One check is still running</strong><p>Leo is tracking PR #128. The release is waiting on CI.</p></div>
<div class="home-stage__callout"><span>02 · Docs and launch</span><strong>The drafts are ready</strong><p>While CI runs, Maya updates the guides and Nora drafts the announcement.</p></div>
<div class="home-stage__callout"><span>03 · Your decision</span><strong>Review now, ship later</strong><p>Check Holon Bot’s summary on your phone. You can review the drafts now and decide when to ship.</p></div>
</div>
</div>

<div class="home-mobile" id="clients" role="group" aria-labelledby="clients-title">
<div class="home-mobile__header">
<h2 id="clients-title">Companion apps</h2>
<span>Pair with your running Holon daemon</span>
</div>
<div class="home-client-pills">
<a class="home-pill" href="https://apps.apple.com/us/app/holon-agent-remote/id6819978897">iOS · App Store ↗</a>
<a class="home-pill" href="https://github.com/holon-run/holon/releases/download/v0.65.0/holon-android-v0.65.0.apk">Android APK ↗</a>
<a class="home-pill" href="https://github.com/holon-run/holon/releases/latest">macOS Menu Bar (.dmg) ↗</a>
</div>
<p class="home-mobile__links"><a href="/guides/use-remote-cli">Remote CLI</a> · <a href="/guides/call-holon-from-agents">Holon skill for other agents</a> · <a href="https://testflight.apple.com/join/XkTfN12S">iOS beta via TestFlight ↗</a></p>
</div>
</section>

<section class="home-section home-positioning-section" id="positioning">
<div class="home-section__intro">
<p class="home-kicker">Why Holon</p>

## Keep work moving after a single session ends.

Keep the coding tools you already like. When work spans hours or days, depends on external updates, or involves teammates, terminal sessions and local window switchers leave you acting as the router.

</div>
<div class="home-positioning-grid">
<article class="home-positioning-card">
<span class="home-positioning-card__tag">vs. Single-session coding CLIs</span>
<h3>From terminal sessions to persistent roles</h3>
<p>Coding CLIs excel inside one active terminal prompt, then stop when the window closes. Holon records goals and wait conditions in durable <code>WorkItem</code>s, keeps following up in the background, and can supervise ACP-compatible coding harnesses as subagents.</p>
</article>
<article class="home-positioning-card">
<span class="home-positioning-card__tag">vs. Desktop multi-session panels</span>
<h3>From manual tab switching to event-driven wakes</h3>
<p>Multi-session panels help you view parallel coding threads on one desktop, yet you still relay updates by hand. Holon’s connectors bring updates from GitHub, Feishu, Telegram, and email into the <strong>Event Inbox</strong>. It groups related events and wakes the right agent when needed.</p>
</article>
<article class="home-positioning-card">
<span class="home-positioning-card__tag">vs. Ad-hoc chat bots &amp; closed cloud hosts</span>
<h3>One self-hosted workspace for solo and small-team flow</h3>
<p>Your repositories, local toolchains, model routes, and memory remain on your own machine or server. One background daemon serves Web, TUI, and mobile apps so you can approve decisions away from your desk or collaborate with teammates on shared WorkItems.</p>
</article>
</div>
<p class="home-positioning-more"><a href="/concepts/architecture-comparison">Read the full runtime architecture comparison →</a></p>
</section>

<section class="home-section home-product" id="architecture">
<div class="home-section__intro">
<p class="home-kicker">Runtime loop</p>

## Connect external events and tools. Drive native models and ACP harnesses.

Run one background daemon on your workstation or shared Linux server. On the left, connect your devices, teammates, and external services. In the center, Holon manages the Event Inbox, persistent roles, and WorkItems. On the right, dispatch turns to native cloud or local models or to external ACP coding harnesses and run them in your project workspace, using linked Git worktrees for parallel edits.

</div>
<figure class="home-architecture-figure">
<picture class="home-architecture">
<source media="(max-width: 640px)" srcset="/assets/runtime-architecture-v2-en-narrow.svg" width="480" height="620">
<img src="/assets/runtime-architecture-v2-en.svg" width="1200" height="390" alt="Holon runtime architecture: Web, TUI, mobile clients, teammates, and service connectors connect to the always-on Holon daemon on your host, coordinating Event Inbox, Agents, and WorkItems across Native models and ACP external coding harnesses in your project workspaces (with linked Git worktrees for parallel edits)." loading="lazy" decoding="async">
</picture>
</figure>
<div class="home-team-points">
<div><h3>Bidirectional connectivity</h3><p>Call MCP, OpenAPI, GraphQL, and JSON-RPC tools through the embedded UXC engine, and subscribe to external updates through the built-in Event Inbox.</p></div>
<div><h3>Dual execution drivers</h3><p>Run standing roles on cloud APIs or local Ollama models, and delegate heavy coding turns to external harnesses over the Agent Client Protocol (ACP).</p></div>
<div><h3>Solo to small-team continuity</h3><p>Start alone across laptop and phone, or host on a shared team server so colleagues and persistent agents advance the same WorkItem together.</p></div>
</div>
<p class="home-product__caption">Ongoing work requires the host computer or server and the Holon background daemon to stay running. <a href="/guides/connect-mcp-event-sources">MCP events &amp; connectors guide →</a> · <a href="/assets/lite-paper/holon-lite-paper-en.pdf" type="application/pdf" hreflang="en" aria-label="Read the Holon lite paper in English (PDF)">Lite paper (PDF) ↗</a></p>
</section>

<!-- TEMPLATES:START -->
<!-- Template cards are generated from agent_templates and template-display.json. -->
<!-- TEMPLATES:END -->

<section class="home-section home-features-section" id="capabilities">
<div class="home-section__intro">
<p class="home-kicker">Key capabilities</p>

## Six runtime primitives built for ongoing work.

Break long-running responsibilities into inspectable, recoverable runtime primitives instead of stretching a single chat transcript.

</div>
<div class="home-features-grid">
<article class="home-feature-card">
<span class="home-feature-card__num">01 · EVENT INBOX</span>
<h3>Built-in Event Inbox with burst coalescing</h3>
<p>Supports the open MCP Events specification and built-in Inbox Webhooks. Scoped rules such as <code>follow-pr</code> and quiet windows merge noisy CI runs and review comments into a single wake with bounded batch reads and ack cursors.</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">02 · CONNECTORS</span>
<h3>Multi-protocol catalog &amp; host credentials</h3>
<p>Install declarative packages for GitHub, Gitea, Feishu, Telegram, Email, Todoist, Playwright, and HTTP APIs. API keys and OAuth tokens stay in the host credential store and are proxied by the runtime.</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">03 · ACP HARNESS DRIVER</span>
<h3>ACP driver for external coding harnesses</h3>
<p>Supervise external coding harnesses over the Agent Client Protocol (built-in Antigravity <code>agy acp</code> profile plus custom ACP profiles) as bounded subagents with session reuse and idle process retirement.</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">04 · DURABLE WORKITEMS</span>
<h3>WorkItems that survive disconnects &amp; restarts</h3>
<p>Each WorkItem persists its goal, plan, artifacts, and blocking reason in runtime storage. Close your terminal, switch devices, or restart the daemon and pick up from the exact saved state.</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">05 · WORKTREES &amp; ROLES</span>
<h3>On-demand Git worktrees &amp; role skill isolation</h3>
<p>Each standing role loads only its own <code>agent_home</code>, durable memory, and focused skill set so unrelated instructions do not dilute context; parallel code edits use managed linked Git worktrees on demand.</p>
</article>
<article class="home-feature-card">
<span class="home-feature-card__num">06 · SOLO TO SMALL TEAM</span>
<h3>Multi-device &amp; shared team workbench</h3>
<p>Connect from the Web UI, terminal TUI, macOS menu bar, or native iOS and Android apps. Shared team servers support OIDC single sign-on and prompt attribution across human and AI teammates.</p>
</article>
</div>
</section>

<section class="home-section home-start-section" id="install">
<div class="home-start">
<div class="home-start__copy">
<p class="home-kicker">Quick start</p>

## Start with one role, then grow your team.

You do not need to wire up a multi-agent graph upfront. Install Holon, run `holon onboard` to configure a cloud or local model, and run `holon daemon start`.

Open `http://localhost:7878` or run `holon tui` to create your first role agent from a template, bind a connector for one recurring job, and add teammates as needed.

<p class="home-start__boundary">Recommended release: <a href="https://github.com/holon-run/holon/releases/tag/v0.65.0">v0.65.0</a></p>

<div class="home-actions">
<a class="home-button home-button--primary" href="/getting-started/">Setup guide · all platforms</a>
<a class="home-button home-button--quiet" href="https://github.com/holon-run/holon/releases">Download binaries ↗</a>
<a class="home-button home-button--quiet" href="https://getholon.cn/">Mainland China mirror ↗</a>
</div>

</div>

<div class="home-start__commands" data-install-tabs>
<div class="home-install-tablist" role="tablist" aria-label="Installation methods" hidden>
<button type="button" role="tab" data-install-tab="brew" aria-selected="true">macOS · Homebrew</button>
<button type="button" role="tab" data-install-tab="docker" aria-selected="false">Docker Compose</button>
<button type="button" role="tab" data-install-tab="binary" aria-selected="false">Linux &amp; Binary</button>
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
<p class="home-start__command-label">Docker Compose · Browser setup</p>

```bash
git clone https://github.com/holon-run/holon.git && cd holon
docker compose up -d
# Open http://localhost:7878/settings to configure a model provider
```

</div>
<div class="home-install-panel" data-install-panel="binary" hidden>
<p class="home-start__command-label">Linux amd64 &amp; macOS · Prebuilt release</p>

```bash
# Download from https://github.com/holon-run/holon/releases/latest
chmod +x holon && mv holon ~/.local/bin/
holon onboard && holon daemon start
```

</div>
</div>

</div>
</section>

<section class="home-section home-proof">
<div class="home-proof__intro">
<p class="home-kicker">Featured articles</p>

## Architecture notes and practical workflows.

See how bidirectional event intake prevents notification floods, how to run a continuous PR reviewer, and how small teams collaborate with shared agents.

</div>
<div class="home-reading-grid">
<a class="home-reading-card" href="/blog/from-tool-calls-to-events">
<img class="home-reading-card__cover home-reading-card__cover--diagram" src="/assets/event-mcp-agent-loop-en.svg" width="1000" height="436" alt="" loading="lazy" decoding="async">
<span class="home-reading-card__category">01 · ARCHITECTURE</span>
<h3>The Other Half of Agent Connectivity: From Calling Tools to Receiving Events</h3>
<p>Four comments, twelve CI jobs. When should the agent wake up, and why should it check GitHub again before replying?</p>
<span class="home-reading-card__cta">Read the architecture post →</span>
</a>
<a class="home-reading-card" href="/blog/one-pr-one-work-item">
<img class="home-reading-card__cover" src="/assets/continuous-pr-reviewer-cover.webp" width="1600" height="900" alt="" loading="lazy" decoding="async">
<span class="home-reading-card__category">02 · WORKFLOW</span>
<h3>Build a reviewer that follows PRs through</h3>
<p>Three commits, two blocking findings. See how a reviewer uses one WorkItem per PR to pick up where it left off.</p>
<span class="home-reading-card__cta">Read the case study →</span>
</a>
<a class="home-reading-card" href="/blog/agents-in-a-small-team">
<img class="home-reading-card__cover" src="/assets/team-shared-agents-cover.webp" width="1536" height="1024" alt="" loading="lazy" decoding="async">
<span class="home-reading-card__category">03 · TEAM</span>
<h3>Everyone has AI. How does the team work together?</h3>
<p>Follow a small team investigating a faulty digital piano, sharing one standing agent and feeding hardware test results into the same WorkItem.</p>
<span class="home-reading-card__cta">Read the team story →</span>
</a>
</div>
<a class="home-reading-all" href="/blog/">View all articles →</a>
</section>

<section class="home-final">
<div>
<p class="home-kicker">Start small</p>

## Hand off one recurring job first.

Pick a repository check, a PR review loop, or an ecosystem research topic you already track by hand. Create one role agent from a template, bind the connector it needs, set what requires your sign-off, and let it follow the task while you focus elsewhere.

</div>
<div class="home-final__actions">
<a class="home-button" href="/getting-started/first-agent">Create your first agent</a>
<a href="/guides/">Read step-by-step guides →</a>
<a href="https://groups.google.com/g/holon-pioneers" target="_blank" rel="noreferrer">Join Holon Pioneers →</a>
</div>
</section>
</div>

<!-- INDEX:START -->

- [Runtime specs](./spec/)
  <!-- mdorigin:index kind=directory -->

- [Blog](./blog/)
  <!-- mdorigin:index kind=directory -->

- [Getting started](./getting-started/)
  <!-- mdorigin:index kind=directory -->

- [Concepts](./concepts/)
  <!-- mdorigin:index kind=directory -->

- [Guides](./guides/)
  <!-- mdorigin:index kind=directory -->

- [Reference](./reference/)
  <!-- mdorigin:index kind=directory -->

- [Maintainers](./maintainers/)
  <!-- mdorigin:index kind=directory -->

- [Holon Mobile Privacy Policy](./privacy.md)
  Data handling in the Holon Android and iOS clients.
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
