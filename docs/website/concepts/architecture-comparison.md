---
title: Architecture comparison
summary: How Holon's always-on Rust agent runtime compares with single-session coding CLIs, desktop multi-agent panels (T3 Code / Orca / Cindy), and hosted cloud bots.
order: 160
---

# Architecture comparison: always-on agent runtime vs. coding CLIs and desktop panels

If you are evaluating **self-hosted AI agent workbenches** or deciding how **Claude Code / Codex**, **desktop multi-agent panels (such as T3 Code, Orca, or Cindy)**, and **Holon** fit together, it helps to separate four architectural layers. Comparing surface UI widgets alone hides the real question: **who owns long-lived task state, external event intake, role continuity, and multi-device or small-team access?**

## Four tool and architectural layers

| Category | Examples | Who owns loop & state | Primary strength | Boundary & trade-off |
|---|---|---|---|---|
| **Self-hosted always-on agent runtime** | **Holon** (Rust daemon) | Holon runtime (drives both Native models and **external ACP harnesses**) | Durable `WorkItem`s, built-in **Event Inbox** & **40+ connectors** (MCP / OpenAPI), `git worktree` isolation, solo multi-device & shared small-team server flow | Uses flexible `host_local` execution rather than heavy per-action VM sandboxes; no bundled voice or embedded browser engine |
| **Single-session coding CLIs / harnesses** | `Claude Code`, `Codex`, `Antigravity CLI (agy)` | Terminal session harness | Deep inner-loop coding, file editing, context compaction, and existing vendor CLI subscriptions | Session-bound lifecycle: stops when the terminal closes, no built-in multi-source event inbox or non-coding team roles (**ACP-compatible harnesses can run inside Holon as supervised subagents**) |
| **Desktop multi-session panels / ADEs** | `T3 Code`, `Orca`, `Cindy`, OpenMausBot | Wrapped local coding CLIs + desktop app | Run and inspect parallel coding CLI threads and Git worktree diffs side by side on one computer | Human-triggered desktop session multiplexers: lack a headless event-coalescing Inbox daemon and shared server collaboration across human and AI teammates |
| **Closed cloud bot platforms** | Vendor-hosted SaaS agents & cloud bots | Vendor cloud host | Zero local setup with managed cloud sandboxes or chat entry points | Vendor lock-in; repositories, credentials, and memory live on third-party infrastructure outside your local toolchain |

*Note: Third-party tool names are cited solely to illustrate representative architectural categories across different workflows.*

## Where Holon differs in runtime behavior

When work spans hours or days on your own machine or server, the decisive differences live in the background runtime:

1. **Work survives client disconnects and daemon restarts.** The Web UI, terminal TUI, macOS menu bar app, and native iOS and Android apps all connect to one background `holon` daemon. Execution handles (`TaskHandle`) and ongoing objectives (`WorkItem`) live in runtime storage rather than inside an open browser tab or terminal window.
2. **Bidirectional connectivity: 40+ connectors and a built-in Event Inbox.** Holon embeds the `UXC` multi-protocol engine (supporting local and remote MCP with OAuth, OpenAPI 3, GraphQL, and JSON-RPC while keeping credentials in the host store) alongside a durable **Event Inbox** (supporting MCP Events `SEP-3415` and Inbox Webhooks). Bursty external updates are persisted, deduplicated, and coalesced via scoped rules such as `follow-pr` and quiet windows before waking a sleeping agent.
3. **Dual execution drivers: native model routing plus external ACP harnesses.** You do not have to abandon specialized coding harnesses to use Holon. Standing roles for triage, research, docs, and coordination can run directly on native cloud or local models (Anthropic, OpenAI, Gemini, DeepSeek, Ollama, `llama.cpp`), while heavy coding subtasks can be delegated over the **Agent Client Protocol (ACP)** to external coding harnesses (built-in Antigravity `agy acp` profile plus configurable ACP profiles) as supervised subagents with session reuse.
4. **Workspace, Git worktree, and per-role skill isolation.** Each standing agent separates its persistent `agent_home` (identity, memory, notes, and focused `skills/`) from attached project workspaces, avoiding context dilution from cramming dozens of skills into one prompt. Parallel edits on the same repository run in managed linked `git worktree` checkouts.
5. **Flexible host execution with explicit message provenance.** To stay practical for real engineering and operations, Holon uses flexible `host_local` execution without imposing rigid per-command VM virtualization. At the runtime envelope layer, it distinguishes operator instructions from untrusted external `wake_hint` signals and pairs with role contracts (`AGENTS.md`) so merges, releases, and external posts pause for human sign-off.

## Shipped capabilities and explicit boundaries

| Dimension | Holon today (verified in repository) | Notes for evaluators |
|---|---|---|
| **Runtime & deployment** | Rust binary (`holon`), background daemon, Docker Compose | Runs on a personal laptop/desktop or shared Linux server; Linux amd64, macOS arm64/amd64 |
| **Clients & collaboration** | Web GUI, TUI, CLI, macOS menu bar (`HolonMenu`), native iOS & Android apps | Supports solo multi-device pairing as well as shared team servers with OIDC SSO and attribution |
| **Role templates & multi-agent** | 35+ checked-in `agent_templates`, `InvokeAgent` supervised children, peer `SendAgentMessage` | Spans coding, PR review, QA, docs, research, growth, email triage, and ops |
| **Connectors & Event Inbox** | Built-in `Event Inbox` + 40+ official catalog packages (MCP `stdio` / `streamable_http` + OAuth, OpenAPI 3, GraphQL, JSON-RPC) | Credentials stay in host `credentials.json`; inbound events coalesce before waking agents |
| **Execution drivers (Native + ACP)** | `NativeTurnDriver` (cloud & local models) + `AcpTurnDriver` (ACP `stdio` external harnesses) | Built-in `antigravity` (`agy acp`) profile plus configurable custom ACP harness profiles |
| **Host execution model** | Workspace-scoped shell commands, patches, Git worktrees, background `command_task`s | Flexible `host_local` toolchain access; not desktop GUI mouse automation or per-action micro-VMs |
| **Voice & browser automation** | No bundled TTS/STT or embedded browser binary | Headless browser automation connects on demand via official `playwright-mcp` and `chrome-devtools-mcp` packages |

## Choosing the right fit

- **Use a single-session coding CLI** (`Claude Code`, `Codex`) when you are sitting at your terminal driving an interactive code change or debugging session in real time.
- **Use a desktop multi-agent panel** (`T3 Code`, `Orca`, `Cindy`) when your primary goal is viewing and diffing several local coding CLI threads side by side on one workstation.
- **Use Holon** (including pairing Holon with your preferred models and ACP harnesses) when you want an **always-on AI team that keeps working after you close your laptop**: ingesting GitHub, chat, and mail events through a low-noise Inbox, maintaining long-lived role responsibilities across engineering and operations, letting you approve decisions from your phone, and supporting shared human-agent collaboration on a team server.

## How to verify these capabilities locally

You can verify Holon's runtime behavior directly on your own machine:

1. **Daemon restart survival and zero-token waits:** Follow [Run a long-lived task](../guides/run-long-lived-task.md), inspect active work items and timers while parked, and restart the daemon:
   ```bash
   holon work-item list --agent main
   holon timer list --agent main
   holon daemon stop && holon daemon start
   holon daemon status
   ```
   The same `WorkItem` and timer survive the restart without polling loops.
2. **MCP connectors and coalesced Inbox wakes:** Follow [Connect MCP event sources and tools](../guides/connect-mcp-event-sources.md) to install an official connector package with host-managed credentials and scoped inbox subscriptions.
3. **Linked Git worktree isolation:** Follow [Work in a project workspace or Git worktree](../guides/work-with-workspaces.md) and run `git worktree list` to confirm parallel branch edits leave your main checkout clean.

## Next reading

- [Runtime model](./runtime-model.md) — how the daemon, clients, agents, work items, and workspaces fit together
- [Work items and tasks](./work-items-and-tasks.md) — durable objectives vs. supervised execution handles
- [Events, waits, and wakeups](./events-and-waits.md) — how agents pause and resume on timers, tasks, and external wakes
- [Connect MCP event sources and tools](../guides/connect-mcp-event-sources.md) and [Connect HTTP APIs as agent tools](../guides/connect-http-connectors.md) — official connector catalog and built-in Inbox guides
- [Getting started](../getting-started/) — install Holon and create your first persistent role
