---
title: "Blog: Engineering long-lived AI agents"
summary: Articles and engineering insights on event-driven runtime design, durable agent workflows, and practical local AI assistance.
order: 4
---

<div class="blog-page">
<header class="blog-intro">
<p class="blog-eyebrow">THE HOLON BLOG</p>

# Work that keeps going.

<p class="blog-intro__lede">The ideas behind Holon, the design that supports them, and the people putting agents to work.</p>
</header>

<a class="blog-feature" href="/blog/what-is-holon">
<img src="/assets/holon-agent-workspace-cover.webp" width="1600" height="900" alt="" decoding="async" fetchpriority="high">
<div class="blog-feature__copy">
<span class="blog-category">START HERE · PRODUCT · 2026-09-13</span>
<h2>What is Holon? Let agents keep working in your environment.</h2>
<p>Give recurring work to agents with ongoing roles. A tour of the local workbench, from continuous review to remote development and team use.</p>
<span class="blog-read">Meet Holon <span aria-hidden="true">→</span></span>
</div>
</a>

<section class="blog-stories" aria-labelledby="blog-arch-title">
<div class="blog-section-heading">
<h2 id="blog-arch-title">Architecture &amp; benchmarks</h2>
<p>Runtime internals, verification layers, and local model evaluations.</p>
</div>
<a class="blog-story" href="/blog/from-tool-calls-to-events">
<img src="/assets/from-tool-calls-to-events-cover.svg" width="1200" height="630" style="object-fit: cover" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">ARCHITECTURE · 2026-12-27</span>
<h3>The Other Half of Agent Connectivity: From Calling Tools to Receiving Events</h3>
<p>A pull request gets several review comments and a dozen CI results. When should the agent wake up? We trace how UXC and AgentInbox became part of Holon and how the runtime batches events before resuming work.</p>
<span class="blog-read">Read the article <span aria-hidden="true">→</span></span></div>
</a>
<a class="blog-story" href="/blog/qwen4-local-agent-benchmark">
<img src="/assets/qwen4-local-agent-benchmark-cover.webp" width="1280" height="720" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">BENCHMARK · 2026-12-06</span>
<h3>3.27x Faster Local Coding Agents: Benchmarking Qwen4-35B-A3B and llama.cpp with Controlled Attribution</h3>
<p>We reran the same 8 real-repository tasks with Qwen4-35B-A3B on llama.cpp: 22/24 across three cold starts on an M5 Pro, 3.27x faster than Qwen3.8-27B on the same engine, plus a 24/24 cross-check on a 24 GB RTX 3090.</p>
<span class="blog-read">Read the benchmark <span aria-hidden="true">→</span></span></div>
</a>
<a class="blog-story" href="/blog/local-model-agent-benchmark">
<img src="/assets/local-model-agent-benchmark-cover.webp" width="1280" height="720" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">BENCHMARK · 2026-11-18</span>
<h3>Can Local LLMs Complete Multi-Turn Coding Agent Tasks? Benchmarking GGUF, MoE Turn Bloat, and Prompt Caching</h3>
<p>Single-turn coding benchmarks do not predict multi-turn agent success. We benchmarked local Ollama setups on a 64GB Apple M5 Pro across 8 real repo tasks.</p>
<span class="blog-read">Read the benchmark <span aria-hidden="true">→</span></span></div>
</a>
<a class="blog-story" href="/blog/why-agents-need-skill-isolation">
<img src="/assets/why-agents-need-skill-isolation-cover.webp" width="1280" height="720" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">SYSTEM DESIGN · 2026-11-08</span>
<h3>Why your agent gets dumber with more skills (and how to fix it)</h3>
<p>Adding 30 skills to a single agent triggers context dilution, instruction conflicts, and safety risks. Here is how Holon isolates skills across long-lived roles.</p>
<span class="blog-read">Read the analysis <span aria-hidden="true">→</span></span></div>
</a>
<a class="blog-story" href="/blog/ai-delivery-quality-and-verification">
<img src="/assets/ai-delivery-verification-cover.webp" width="1248" height="832" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">ENGINEERING PRACTICE · 2026-10-14</span>
<h3>How to Guarantee Quality in AI Delivery Pipelines: Four Layers of Verification and Acceptance in Real-World Engineering</h3>
<p>Code generation is faster than ever, but software nobody dares deploy remains the real bottleneck. Drawing from an engineering team adopting Holon across cross-platform apps and hardware protocols, this article explores four pragmatic verification layers.</p>
<span class="blog-read">Read the guide <span aria-hidden="true">→</span></span></div>
</a>
<a class="blog-story" href="/blog/event-driven-kernel">
<img src="/assets/event-driven-kernel-cover.webp" width="1248" height="832" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">ARCHITECTURE · 2026-10-09</span>
<h3>From Request-Response to Event-Driven: Designing the Kernel for Long-Lived Agents</h3>
<p>Why while(true) loops fail in production engineering. Drawing from OS history, we explore durable wait-wake scheduling and causal context design.</p>
<span class="blog-read">Read the architecture <span aria-hidden="true">→</span></span></div>
</a>
</section>

<section class="blog-stories" aria-labelledby="blog-stories-title">
<div class="blog-section-heading">
<h2 id="blog-stories-title">Workflows &amp; team practice</h2>
<p>Hands-on guides and real-world team case studies.</p>
</div>
<a class="blog-story" href="/blog/from-prompt-to-finished-work">
<img src="/assets/holon-agent-workspace-cover.webp" width="1600" height="900" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">HANDS-ON GUIDE · 2026-10-06</span>
<h3>From prompt to finished work</h3>
<p>A repeatable workflow for giving an agent a real repository task, letting it work past the prompt, and checking the result when it comes back.</p>
<span class="blog-read">Follow the workflow <span aria-hidden="true">→</span></span></div>
</a>
<a class="blog-story" href="/blog/one-pr-one-work-item">
<img src="/assets/continuous-pr-reviewer-cover.webp" width="1600" height="900" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">HANDS-ON GUIDE · 2026-09-13</span>
<h3>Build a reviewer that follows PRs through</h3>
<p>Set up the code-reviewer template, agree on permissions, and subscribe to PRs. Follow revisions and CI through to the merge decision.</p>
<span class="blog-read">Set up continuous review <span aria-hidden="true">→</span></span></div>
</a>
<a class="blog-story" href="/blog/agents-in-a-small-team">
<img src="/assets/team-shared-agents-cover.webp" width="1536" height="1024" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">TEAM STORY · 2026-09-13</span>
<h3>From personal AI tools to shared team agents</h3>
<p>A small team's 131 days of recorded usage, wake-source breakdown, device investigations, and hands-on testing show where shared agents fit—and where people still step in.</p>
<span class="blog-read">Read the team story <span aria-hidden="true">→</span></span></div>
</a>
<a class="blog-story" href="/blog/why-work-items">
<img src="/assets/workitem-abstract-flow-cover.webp" width="1536" height="768" alt="" loading="lazy" decoding="async">
<div><span class="blog-category">DESIGN · 2026-09-13</span>
<h3>WorkItems: separating work state from conversations</h3>
<p>An API migration and two PRs show why goals, progress, and waiting conditions need a home of their own.</p>
<span class="blog-read">Explore the design <span aria-hidden="true">→</span></span></div>
</a>
</section>

<footer class="blog-next">
<div><h2>Try it with one responsibility.</h2><p>Install Holon, connect a provider, and give your first agent a bounded job.</p></div>
<a href="/getting-started/">Get started <span aria-hidden="true">→</span></a>
</footer>
</div>

<!-- INDEX:START -->

- [What is Holon? Multiple agents working in your environment](./what-is-holon.md)
  Assign recurring work to established roles, let agents follow up in the background, and reconnect when needed. An ongoing review example introduces Holon's local workbench for remote development and team collaboration.
  <!-- mdorigin:index kind=article -->

- [Holon's WorkItem architecture: separating work state from conversation](./why-work-items.md)
  Follow an interface migration from launch to retirement to see how WorkItem differs from Goal and Loop: it keeps objectives, progress, external dependencies, and delivery together across release cycles.
  <!-- mdorigin:index kind=article -->

- [Beyond a one-time review: build a reviewer that follows PRs with Holon](./one-pr-one-work-item.md)
  Create a reviewer with built-in working rules and Skills, set its responsibilities and merge permissions, and have it discover PRs and follow fixes and CI updates.
  <!-- mdorigin:index kind=article -->

- [From personal AI tools to team collaboration: an agent-native case study](./agents-in-a-small-team.md)
  How a small team moved from individual AI tools to shared agents, with 131 days of retained usage records, wake-source breakdown, device investigations, and a hands-on test of silent piano keys.
  <!-- mdorigin:index kind=article -->

- [From prompt to finished work: a practical Holon workflow](./from-prompt-to-finished-work.md)
  A repeatable workflow for giving an agent a real repository task, letting it work past the prompt, and checking the result when it comes back.
  <!-- mdorigin:index kind=article -->

- [From Request-Response to Event-Driven: Designing the Kernel for Long-Lived Agents](./event-driven-kernel.md)
  Why while(true) loops fail in production software engineering. Drawing from OS history—from busy-waiting to hardware interrupts and epoll—we explore durable wait-wake scheduling, decoupled work state, and causal contexts for long-lived autonomous agents.
  <!-- mdorigin:index kind=article -->

- [How to Guarantee Quality in AI Delivery Pipelines: Four Layers of Verification and Acceptance in Real-World Engineering](./ai-delivery-quality-and-verification.md)
  Code generation is faster than ever, but software nobody dares deploy remains the real bottleneck. Drawing from an engineering team adopting Holon across cross-platform apps and hardware protocols, this article explores four pragmatic verification layers: role separation, automated incident triage, continuous instance patrols, and self-healing E2E testing.
  <!-- mdorigin:index kind=article -->

- [Why your agent gets dumber with more skills (and how to fix it)](./why-agents-need-skill-isolation.md)
  Adding 30 skills to a single agent triggers context dilution, instruction conflicts, and safety risks. Here is how Holon isolates skills across long-lived roles.
  <!-- mdorigin:index kind=article -->

- [Can Local LLMs Complete Multi-Turn Coding Agent Tasks? Benchmarking GGUF, MoE Turn Bloat, and Prompt Caching](./local-model-agent-benchmark.md)
  Models that score well on single-turn coding tests often time out inside a multi-turn coding agent with a 30k-token system contract. We tested local Ollama configurations across 8 real repository tasks on an Apple M5 Pro 64GB to measure model selection, inference backends, MoE turn bloat, prompt caching, and KV quantization.
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
