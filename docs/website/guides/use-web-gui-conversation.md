---
title: "Web GUI: Dashboard, conversations, and inspector"
summary: Check agent activity, search memory, and inspect a turn.
order: 171
---

# Web GUI: Dashboard, conversations, and inspector

Select an agent on the Dashboard to open its conversation. The inspector shows what the agent is working on.

Back to [Use the Web GUI](./use-web-gui.md).

## Dashboard

The Dashboard provides a runtime overview:

- **Action inbox and notifications** — check items waiting for your input or
  approval under **Needs your action** and **Needs your input**, alongside recent
  notifications. Dismiss or ignore individual alerts, clear them in
  bulk, or enable optional browser notifications.
- **Agent roster** — view all agents with their status (Awake, Asleep, Booting),
  pending input counts, active tasks, timers, mounted workspaces, and current
  model. Filter by workspace (including standalone agents), group by workspace,
  filter by attention or active work, search by name, work, or model, sort by
  recent activity or name, and switch between card and compact views.
- **Runtime health** — scheduler posture, wake hints, and recent activity.
- **Task list** — click a task to open its detail panel showing status,
  command, workdir, and output. Task events (creation, status updates,
  completion) refresh the list in real time.
- **Quick actions** — create a blank agent or instantiate one from a template,
  optionally set a display name and execution driver, attach workspaces, and
  open agent detail.
- **Agent lifecycle** — start, stop, and delete agents from the dashboard.
  Creation shows progress and any failure. Before deleting, preserve needed
  results and review the confirmation and any blockers. Include private
  children only when you intend to remove them.
- **Timer overview** — View active and paused relative and calendar timers (with
  cron rules and timezones), check upcoming fire times, and pause, resume, or
  edit titles/instructions, or cancel timers in the agent detail panel.
- **Agent sidebar** — the left sidebar lists root agents with a flattened
  one-level list of their child agents. Stopped agents sort last unless they
  have outstanding operator attention. Within a tier, rows sort by their newest
  operator-facing signal (direct operator chat or outstanding operator
  attention), newest first. Ties, and rows without an operator signal, fall back
  to routine brief activity in 10-minute buckets (timestamps inside the same
  bucket do not reorder rows), then display name. A root group also inherits the
  tier and operator-facing signal of its active children, so it moves up when an
  active child needs operator attention or has recent direct operator chat. A
  chevron beside each root row shows the total child count; groups with active
  children start expanded, while idle-only groups start collapsed and load their
  children when you first expand them. If a child's direct supervisor is not the
  root, its row shows `via <name>`. The expanded list starts with all active
  children and fills up to five rows with idle children; **Show more** adds 15
  rows at a time. When a group is collapsed, a count badge on the root row shows
  how many children need your attention. Opening an agent automatically expands
  its owning root subtree, loads or expands folded children as needed, and
  scrolls its row into view. If a search or workspace filter, collapsed subtree,
  or subagent pagination hides the current agent's row, a **Current** shortcut
  button appears above the list; clicking it jumps to the current agent and
  clears the agent and workspace filters.

## Agent Conversation

Select an agent from the Dashboard to open its conversation page:

- **Message stream** — recent messages, tool calls, and briefs displayed as a
  threaded conversation. Markdown content in conversation messages and rendered
  Markdown previews renders LaTeX math with KaTeX, accepting `$...$`, `$$...$$`,
  and `\(...\)` / `\[...\]`; invalid formulas appear as inline error text rather
  than breaking the message.
- **Display levels** — switch between Info (compact user-facing output),
  Verbose (tool calls and intermediate results), and Debug (full runtime
  metadata including tool execution records).
- **Input bar** — send operator messages to the selected agent, or paste files
  directly from your clipboard as attachments. Typing `@` opens a completion
  menu of the currently visible agents, filtered by display name or agent ID.
  It is not offered inside Markdown code spans, fenced code blocks, or IME
  composition. Navigate with `↑` / `↓`, confirm with `Enter`, `Tab`, click, or
  tap, and close it with `Esc` without changing your text. Confirming replaces
  only the `@...` fragment before the cursor with plain text
  (`@agent:<agent_id>`); the message is sent as normal text to the current
  conversation and does not wake the referenced agent.
- **Tool execution details** — expand individual tool calls in the message
  stream to inspect request/response payloads, timing, and metadata.
  Tool result panels show structured output alongside raw data, making
  it easier to debug agent behavior.
- **Live conversation updates** — watch new turns, tool activity, and completion
  briefs update in real time.
- **Waiting & scheduler indicators** — clearly displays explicit wait states when agents invoke `WaitFor` (waiting on background tasks, external events, or operator input), including delivery modes (`final` vs `silent`).

## Delete a turn's content

Once a turn finishes, hover over its header to reveal the delete action. The
action is only shown for turns in a terminal state and does not appear while a
turn is still running.

- Opening the confirmation dialog loads the deletion scope first, showing the
  counts of inputs, replies, tool executions, and transcript entries in that
  turn. Confirming deletes those records permanently.
- The turn identifier, timestamps, and settlement references remain in place,
  along with any formal completion brief on a settled WorkItem.
- If the turn is still running or its content version has changed, the server
  rejects the request with a conflict and makes no partial changes; reload the
  page and try again.
- Deleting turn content only affects Holon records and does not revert external
  side effects such as file edits, pull requests, or sent messages.

## Search

Search across agent memory from the browser.

Results include:

- **Excerpts** — Each result shows a contextual snippet highlighting the
  matched terms so you can evaluate relevance without opening the full
  record.
- **Expandable sources** — Click a result to expand its full content
  inline without navigating away from the search page.
- **Agent filtering** — Scope results to one or more agent IDs.
- **Full-text search** — Query the runtime memory index across agents.

## Keyboard shortcuts and quick switcher

Use the quick switcher (`⌘K` on macOS, `Ctrl+K` on other platforms) to jump
between agents or run navigation commands from the keyboard:

- Filter agents by name or workspace, or type `>` to filter commands (**Go to
  Dashboard**, **Search messages**, **Create new agent**, **Toggle left
  sidebar**, **Toggle right context panel**, **Open Settings**, **Settings ·
  Model Providers**, **Settings · Language Models**, **Settings · Connectors**,
  **Settings · Skills**, **Settings · Agent Templates**, **Settings · Connector
  Catalog**, and **Keyboard shortcuts**).
- Results are grouped under **Needs attention & unread**, **Recent**,
  **Agents**, and **Commands**. Attention results and the previous/next unread
  or needs-attention shortcuts list agents with operator attention first, then
  follow the same roster ranking as the sidebar. Typing plain text also offers
  **Message search** to search conversations for that query.
- Press `↑` / `↓` to move selection, `Enter` to open, and `Esc` to close.

Global keyboard shortcuts:

| Action | macOS | Other platforms |
| --- | --- | --- |
| Quick switcher | `⌘K` | `Ctrl+K` |
| Previous agent | `⌥↑` | `Alt+↑` |
| Next agent | `⌥↓` | `Alt+↓` |
| Previous unread or needs-attention agent | `⌥⇧↑` | `Alt+Shift+↑` |
| Next unread or needs-attention agent | `⌥⇧↓` | `Alt+Shift+↓` |
| Search messages | `⌘⇧F` | `Ctrl+Shift+F` |
| Focus message input | `⇧Esc` (or `/`) | `Shift+Esc` (or `/`) |
| Toggle left sidebar | `⌘B` | `Ctrl+B` |
| Toggle right context panel | `⌘\` | `Ctrl+\` |
| Expand or restore right panel | `⌘.` | `Ctrl+.` |
| Keyboard shortcuts cheatsheet | `⌘/` (or `?`) | `Ctrl+/` (or `?`) |

Global shortcuts do not fire while a dialog is open or during IME composition.
Agent-stepping shortcuts (`Alt` / `⌥` arrows) and single-key shortcuts (`/` and
`?`) are also ignored while typing in an input field. The shortcuts cheatsheet
(`⌘/` or `Ctrl+/`) groups all shortcuts under **Switch agents**, **Search &
input**, **Panels & layout**, and **Help**. Inside the sidebar agent filter,
use `↑` / `↓` and `Enter` to select an agent.

## Inspector (Right Panel)

When viewing an agent or the Dashboard, the right panel shows:

- **Agent identity** — display name, agent ID, and incarnation when the id was
  recreated, plus **Driver** (`Native`, or `ACP · <profile>`), **Model** (the
  native route model, or the ACP session's confirmed or requested model), and
  scheduling posture.
- **Current work** — active work item, plan status, and todo list.
- **Token usage** — cumulative and per-turn token consumption.
- **Active children** — spawned child agents and their status.
- **Agent connectors** — view the **Connectors** overview card and open the full
  manager for this agent. The manager shows direct and inherited (`*`)
  bindings. You can sync a connector, preview tool schemas, and manage access.
  Selecting individual tools or events does not narrow access. If `*` grants
  access, you cannot revoke it for just one agent.
  Inbox subscription diagnostics show the
  event name, delivery mode, status, gaps, and the last error; a link opens
  **Settings → Connectors** for host-level management.
- **Inbox webhooks** — the **Webhooks** card lists the agent's Event Inbox
  webhooks with their wake policy, status, quiet window, max hold, and token
  fingerprint summary; it shows an issue count badge when any webhook is
  degraded or has an error, and an empty state when none are configured. Click
  **Manage webhooks** to create, update, rotate, revoke, or reactivate
  per-agent webhook URLs. The form accepts **Webhook name** (defaults to
  `default`), **Wake policy** (`Coalesced (debounce bursts and wake)` or
  `Quiet (store in inbox without waking)`), **Quiet window (ms)**, and
  **Max hold (ms)**. Re-submitting an active name updates its policy and windows
  (and clears any CLI-configured filters) while reusing the current token — it
  is not a read-only lookup; submitting a revoked name reactivates it with a new
  token. Treat the returned capability URL as a secret: it appears once after
  saving or rotating with a **Copy URL** action — never paste it into chat,
  logs, or source control. If the runtime callback base URL is loopback-only,
  the manager warns that external senders cannot reach it until a public base
  URL is configured. See
  [Inbox webhooks and consumption](/reference/events-and-timers.md#inbox-webhooks-and-consumption)
  and [Set up and test a webhook](connect-external-events.md).
- **Tool latency** — per-tool call count and total duration.

The inspector refreshes while it is open and stops background reads when the
panel is collapsed. Task and WorkItem details update in place. For delegated
child agents, click the conversation button to switch into the subagent view
without a full-page reload, then use the return link to resume the parent.

Expand the right panel when you need more room to read a detail view.
