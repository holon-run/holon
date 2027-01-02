---
title: Use the Web GUI
summary: Drive agents, work items, and skills from the browser.
order: 170
---

# Use the Web GUI

Use the Web GUI to send an agent a request, follow its work, and inspect the
result and files. Start with the steps below; the page descriptions cover
settings and less frequent tasks.

## Prerequisites

- A Holon runtime with the embedded Web GUI and a working model route.
  For model setup, follow [Configure models](configure-models.md).
- A browser that can reach the runtime's base URL.
- A control token or organization login if the runtime requires authentication.
  For another host, first follow [Connect to a remote runtime](connect-remote-runtime.md).

## Quick Start

```bash
# Start the daemon (Web GUI is enabled by default)
holon daemon start
```

Then open [http://127.0.0.1:7878/](http://127.0.0.1:7878/) in a
browser.

The default CORS configuration permits `localhost` origins so the GUI works
out of the box on the same machine.

> **Note:** If you configured a custom listen address or port, adjust the URL
> accordingly.

## Authentication and Login

When connecting remotely or running with authentication enabled, navigate to
`/login` to authenticate:

- **Local Token mode** (`auth.mode = "local"`): Enter your static control token.
  The runtime exchanges it for an HttpOnly `holon_session` cookie so you stay
  logged in.
- **OIDC Single Sign-On** (`auth.mode = "oidc"`): Click **Continue with organization login**
  to authenticate through your company's identity provider.

For full IdP setup and session timeouts, see [Configure OIDC authentication](/guides/configure-oidc-authentication.md).

## Send a request

1. Open the Dashboard and select an existing agent, or create one from the
   template catalog.
2. Check the agent identity and workspace in the side panel before asking it
   to read or change files.
3. Enter a request in the conversation input. For a connection check, use:

   ```text
   Reply with "Web GUI connection verified". Do not change any files.
   ```

4. Wait for the new response. Expand the turn's execution details if the agent
   reports a failure or you need to inspect a tool result.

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

## Follow a WorkItem or Task

For work that must survive across turns, ask the agent to track the objective,
plan, and acceptance criteria. Inspect its current work in the right panel:

- Read the WorkItem's plan status and checklist to understand the goal.
- Open a Task detail to inspect a background command or child-agent result.
  For child agents, use the open-conversation action to navigate directly into
  the subagent's conversation, with a verified back button to return to the parent.
- If the agent is waiting, read the wait reason before sending another request.
  It may need operator input, a task result, or an external event.
- Read the completion brief and check the promised artifacts before accepting
  the result. A finished Task does not necessarily finish the WorkItem.

See [WorkItems and Tasks](../concepts/work-items-and-tasks.md) for the distinction.

## Inspect a result or file

1. Read the agent's completion brief for the outcome and verification status.
2. Follow a file reference in the response, or open **Files** in the context
   panel.
3. Check **File information** for the workspace, execution root, and path.
   Files belong to the runtime host, which may be different from your browser's
   computer.
4. Preview the content, use **Source** for literal Markdown, or download the
   full file when the preview is truncated.

The [Workspace File Browser](#workspace-file-browser) section below covers
navigation and host-side Finder integration.

## Pages

Use these screens for the task you need:

### Dashboard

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

### Agent Conversation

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
- **Waiting & scheduler indicators** — clearly displays explicit wait states when agents invoke `WaitFor` (waiting on background tasks, external callbacks, or operator input), including delivery modes (`final` vs `silent`).

### Search

Search across agent memory from the browser.

Results include:

- **Excerpts** — Each result shows a contextual snippet highlighting the
  matched terms so you can evaluate relevance without opening the full
  record.
- **Expandable sources** — Click a result to expand its full content
  inline without navigating away from the search page.
- **Agent filtering** — Scope results to one or more agent IDs.
- **Full-text search** — Query the runtime memory index across agents.

### Agent Templates

Browse, install, and create agents from templates directly in the Web GUI.
Agent Templates is available as a tab under **Settings → Library**, from the
**Settings** menu at the bottom of the left sidebar, or directly at `/templates`:

- **Template catalog** — Browse installed templates with display name,
  description, and source information (local, remote URL, or synced source).
- **Create Agent** — Click a template to open the Create Agent dialog
  pre-filled with the template selector. The agent is initialized with the
  template's role contract and pre-installed skills. The **Execution driver**
  field defaults to **Automatic (template or Native)**, which follows the
  template and falls back to Native when no driver is set. Choose **Native** to
  force Holon's native driver, or **ACP** to select a harness profile and an
  optional ACP model ID. For ACP, the runtime reports the built-in profile
  choices and marks its configured default; it does not check whether the
  harness is installed or authenticated.
- **Remote sources** — View and manage configured remote template sources
  (GitHub repositories). The daemon syncs templates from these sources at
  startup.
- **Template detail** — Click a template to view its full metadata including
  the template manifest, pre-installed skills, and source provenance.

For CLI-based template management, see
[Agent Templates reference](../reference/agent-templates.md).

### Skill Management

Manage the Skill Library and agent skills from the browser:

- **Library catalog** — Browse all skills registered in the local Skill
  Library with name, description, and source information.
- **Add skill** — Import a skill from a local path, remote URL, or
  GitHub `uses` shorthand.
- **Remove skill** — Remove a skill from the library.
- **Enable/disable** — Enable or disable individual skills per agent
  with a toggle. View which skills are active for each agent.
- **Skill detail** — Click a skill to view its full metadata including
  scope, source root, and discovery path.

The Skill Management page is available as a tab under **Settings → Library**,
from the **Settings** menu at the bottom of the left sidebar, or directly at
`/skills`.

Skill installation through the Web GUI is **non-blocking** — when you
add a skill via the browser, the install runs as a background job (see
[Job API](#job-monitoring)). A progress indicator shows the current
status, and the job state persists in localStorage so you can track it
across page reloads.

The Skills page also supports **updating** installed skills. A skill that
has a newer version published in its remote source shows an update button.
Clicking it queues a catalog update job that fetches the latest version.
Success and error feedback appears inline after the job completes, and
update jobs run as background tasks (see [Job API](#job-monitoring)).
Skill catalog updates also run as jobs, with progress tracked in the job
list.

For CLI-based skill management, see [Use skills](use-skills.md).

### Workspace File Browser

Open **Files** in the context side panel, or follow a file reference in a
conversation (including bare host file paths in agent replies, which link
automatically). Selecting a file opens its preview. Markdown supports **Preview**
and **Source** modes; text files support syntax highlighting.

- **Floating viewer** — pop out the file browser into a floating window so you can read or browse files while keeping the conversation visible.
- **Browse folder** switches back to the directory while retaining the selected
  file and reading position. Expanded panels can show directory and preview
  together.
- The location row contains the workspace selector and folder breadcrumb. Long
  paths collapse their ancestors into a menu. **File information** shows the full
  path, execution root, type, size, and modification time.
- **File actions** contains copy path, copy Markdown reference, copy web link,
  download, and refresh. **Open in new tab** provides a dedicated viewer. In the
  directory view, the actions menu also offers **Copy directory absolute path**.
- The panel's Back button returns through file navigation to its source. The
  top-right close button closes the side panel.

Files are resolved against registered workspaces and execution roots. Absolute
paths inside registered roots or an existing linked Git worktree of a registered
workspace resolve to a complete location; file references also accept `file://`
URLs for those paths. Path traversal and symlink escapes are blocked. Code
previews accept GitHub-style line fragments (`#L12`, `#L12-L34`), scroll to and
highlight the requested range, and still open the file normally when the range
is inaccurate or out of range. Text previews are capped at 1 MB;
downloads can retrieve the complete file.
Workspace files are read only when you open them. If a WorkItem plan file
changes on disk, the browser asks before reloading it.

#### Optional Finder integration (macOS)

When Holon runs directly on the same Mac as your browser, explicitly enable
desktop integration at startup:

```bash
holon daemon start --access local --desktop-integration
# To enable it on an already running local instance, restart intentionally:
holon daemon restart --access local --desktop-integration
```

The Holon macOS menu app defaults to `--desktop-integration` for its managed
daemon and preserves the opt-in independently of LAN access. At a
localhost/loopback browser entry point, the file actions menu offers
**Show in Holon host's Finder**. It locates the selected
file without opening or executing its contents. Other platforms continue to
support preview, copying, and downloading.

Direct CLI launches default to off and require an explicit option. The menu app
retains the independent setting; a CLI restart retains it unless overridden
with `--desktop-integration=false`. LAN and Serve do not disable Finder.
Authorized remote API calls can reveal a validated path on the Holon host;
the Web UI hides this action at LAN/Serve origins only to prevent misclicks.
A loopback address does not prove that files belong to the computer displaying
the browser. The
connection indicator says **Loopback address**, rather than claiming that the
runtime is local.

### Keyboard shortcuts and quick switcher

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

### Settings

Configure Holon from the browser. Open **Settings** from the **Settings**
button at the bottom of the left sidebar (gear icon, connection status dot, and
chevron). That menu links directly to **Settings**, **Skills**, **Agent
Templates**, and **Connector Catalog**, and includes a **Connection** panel
with the current server address, connection health, **Retry connection**, and
**Sign out** when signed in.

Settings are grouped into **System & Access** (General, Access & Pairing),
**Models & Capabilities** (Model Providers, Language Models, Image, Web Search,
Decision, Connectors, Credentials), **Library** (Skills, Agent Templates,
Connector Catalog — showing the installed-package count), and **Advanced**
(execution limits and diagnostics):

- **Model Providers** — filter your configured model services, or click
  **Connect a service** to open a searchable catalog of built-in services with
  brand logos. The catalog groups services under **Subscriptions**, **Model
  vendors**, **Gateways & relays**, **Local & self-hosted**, and **Other
  services**, and lets you hide services that are already configured. Pick a
  built-in service to open its credential and model settings, where you can
  save an API key in the credential store or run a browser OAuth login (for
  example Codex), star favorite models, or click a model to set it as the
  global default. To declare an OpenAI- or Anthropic-compatible endpoint,
  choose **Custom provider** inside **Connect a service** and enter a provider
  ID, transport, base URL, optional API key, and discovery path.
- **Language Models** — set the global default model and reorder fallback models
  with arrows or drag-and-drop. For agents driven by Holon's native runtime, you
  can also override per-agent models and thinking effort directly from the agent
  conversation view. Agents driven by an external ACP harness omit Holon's
  native model and speed selectors and show a **Model: \<name\>** control in
  the composer. It opens the same model menu used for native agents, listing
  **Default** and the models advertised by the active ACP session with the
  current choice marked; if the session has not advertised models yet, the menu
  notes that no models are available to choose yet. Choosing a model saves a
  per-agent ACP model request that applies on the next turn, and if a turn is
  running, the menu notes that the current reply will not change. Choosing
  **Default** clears the request and falls back to the profile's `model`
  setting or the harness default. The harness decides whether to accept the
  request; if it fails, the composer shows an error with a **Choose again**
  action, that turn's message is not sent to the model, and Holon does not
  silently fall back to another model. When the active ACP session advertises
  thinking-level choices, the composer also displays a thinking-level selector
  beside the model control. **Default** uses the harness default (or profile
  `thinking_level` when configured); selecting a level sets an agent override.
  If the harness
  rejects a requested thinking level, the composer shows a failure banner with
  a **Clear agent override** action, and the dropdown keeps the failure hint
  until the selection changes or the override is cleared. See
  [Configure models](configure-models.md) for route details.
- **Local provider discovery** — credential-free and anonymous-access local
  servers (such as Ollama, vLLM, and Magpie) are not probed automatically at
  startup. Opt in by declaring the provider, referencing it in a configured
  route, or triggering a model refresh so its models appear in the selectors.
- **Language** — switch the Web GUI display language. Supported languages are
  English (EN) and Simplified Chinese (ZH-CN). All UI text — navigation,
  buttons, labels, and status messages — updates in real time without a
  page reload.
- **Image generation** — configure the default image-generation model
  (`image_generation.default`) directly from the Settings page. The
  model selector shows only models that support image generation
  capability.
- **Control plane & bearer token** — configure and store Bearer authentication tokens directly in the UI when connecting to remote or authenticated Holon instances.
- **Runtime configuration** — view the current execution environment,
  attached workspaces, and policy snapshot.
- **Decision settings** — configure decision routes and providers directly from the browser. Switch between remote endpoints (such as TypeSafe Jev or OpenAI-compatible models) and zero-egress local ONNX presets, view decision telemetry, and toggle advisory tool access.
- **Connectors** — manage host connectors from the browser under **Settings →
  Models & Capabilities → Connectors**:
  - **Official catalog** — opens the **Connector Catalog** library view under
    **Settings → Library → Connector Catalog** (also available from the sidebar
    footer menu, the Quick Switcher, or `/connector-catalog`). The page has
    **Official catalog** and **Local packages** segmented views plus
    **Import custom package**. The catalog view filters entries with a
    single-select business category filter, a protocol filter (OpenAPI, MCP
    stdio, Remote MCP, GraphQL, JSON-RPC), and a text search; filters intersect,
    and a clear action resets them. An additional status filter narrows entries
    to installed or not installed. Each catalog entry carries 1-3 business
    categories. In **Official catalog**, clicking **Add instance**
    (or **Use vX.Y.Z** under collapsible **Older versions**) automatically
    verifies and locks that exact version locally (reusing an existing local
    lock immediately) and opens package configuration directly, with no separate
    install step. Cancelling configuration registers no instance and creates no
    bindings, and MCP instances still default to `allow_launch: false`. When a
    configured instance runs an older version, its catalog card shows an in-card
    **Upgrade** strip (for example `billing-prod (v1.0.0 → v2.0.0)`); selecting
    it opens the audited version switch diff and confirmation modal with the
    latest target preselected. The **Local packages** view inspects locally
    retained versions (for offline use and rollback), manages custom imported
    packages, and uninstalls a package only when no references remain (removing
    only that package version; credential profiles, other instances, and other
    packages are never deleted). After registering an instance from the catalog,
    **Manage bindings** returns to **Connectors** to configure agent bindings.
  - **Configure instance** — open from a catalog entry or local package to
    review the package ID and version, pick a unique connector instance ID
    (existing instances are never taken over), fill typed configuration
    parameters declared by MCP packages (showing each target `env` name), and
    select or create a credential profile stored in Holon `credentials.json`.
    For non-OAuth HTTP packages the GUI configures `none` and `bearer` auth.
    For `oauth` packages it keeps the existing host OAuth profile selector and
    can create a new profile from the dialog:
    - **Device Code** is offered when the authorization server advertises
      `device_authorization_endpoint` (or a verified official package declares
      a matching `auth.deviceCode` fallback). Open the verification URL and
      enter the user code to authorize.
    - **Authorization Code + PKCE** (**Beta**, since `v0.66.0-beta.20270101`)
      is offered when Device Code is unavailable and the authorization server
      supports Authorization Code + PKCE (`S256`)
      with public dynamic client registration. The dialog shows the fixed
      redirect URI derived from the host's non-loopback HTTPS
      `HOLON_CALLBACK_BASE_URL` plus `/oauth/callback`. Open the authorization
      URL, approve access, then paste the full callback URL (or the raw
      authorization code) to complete the single-use 15-minute PKCE session.
      When the callback base URL is loopback-only or not HTTPS, the dialog
      explains why this sign-in is unavailable and points to an HTTPS
      `HOLON_CALLBACK_BASE_URL` or `holon config credentials oauth login` on
      the Holon host.

    **Advanced OAuth options** accept optional scopes (and, for Device Code, a
    registration-only redirect URI for providers whose dynamic client
    registration requires one). On success the dialog creates the profile,
    stores it in `credentials.json`, and selects it; register the instance to
    finish. Cancelling, denying, or letting the code or PKCE session expire
    before the host begins saving credentials creates no profile, so you can
    retry immediately. For MCP stdio packages the GUI saves a single
    credential slot as a `bearer_token` profile, or a profile with named fields
    for multiple slots, and leaves the profile unset for anonymous packages.
    Registering saves the instance only; no agent has access until you add a
    binding, and MCP package instances start with launch approval off.
  - **MCP package launch approval** — review the declared command and arguments
    on an MCP package instance, then use **Approve launch** or
    **Revoke launch**. Switching an MCP package version when command,
    arguments, permissions, or credential mappings change resets launch
    approval until launch is approved again.
  - **Import custom package** — import one OpenAPI 3 document as a custom
    package version by pasting text, uploading a file (read in the browser and
    sent as document text, so the host never receives a local path), or
    supplying an anonymous URL (fetched once by the host over HTTPS or loopback
    HTTP with no embedded credentials and no redirects). Set the package ID,
    version, base URL, auth type (`none` or `bearer`), and optional display
    name and summary.
  - **Version management** — on the **Connectors** page, outdated package
    connector cards display **Upgrade to vX.Y.Z** from the cached catalog
    without making a network call on cold mount, and the header offers an
    explicit **Check updates** action to refresh catalog and package state on
    demand. Click **Upgrade to vX.Y.Z** or **Versions** on a package-backed
    instance to switch to a catalog upgrade, a newer imported version, or an
    installed rollback. Nothing changes until **Confirm and switch**. The
    preview shows target and header mapping changes plus parameter and
    request-body diffs, and requires explicit confirmations for newly covered
    operations and (for MCP packages) command/arguments, permissions,
    credential mappings, and affected bound agents. For HTTP packages, the GUI
    confirms `none` and `bearer` versions; other auth types stay CLI-managed.
  - **Add connector** — create manual connectors (`stdio`, `streamable_http`,
    `openapi`, `graphql`, and `jsonrpc`) from generic templates (MCP Stdio, MCP
    Streamable HTTP, OpenAPI, GraphQL, and JSON-RPC) or a blank connector,
    including environment variables, timeouts, idle TTL, session scope, and
    inline write-only credentials. Official integrations come from the
    **Official catalog** rather than presets; legacy manual stdio instances
    created from earlier presets remain recognized and editable.
  - Each list row shows the transport, enabled state, cached tool and event
    counts, binding count, and a warning when a referenced credential profile
    is missing. You can sync one connector or all of them, enable or disable a
    connector, manage `*` or agent-specific bindings with tool and inbox event
    scopes, and delete a connector after confirming how many bindings will be
    removed. See
    [Connect MCP event sources and tools](connect-mcp-event-sources.md) and
    [Connect HTTP APIs as agent tools](connect-http-connectors.md) for transport
    and event semantics.
- **Credentials** — create write-only credential profiles for API keys and
  tokens, basic auth, custom HTTP headers, or named fields. The list shows each
  profile's kind, non-secret metadata, and the connectors that reference it.
  Secret values are never returned to the browser, and deleting a profile that
  a connector still uses shows a warning.
- **Device pairing** — generate short-lived, single-use pairing QR codes and links directly from the Settings page. Scan with the Holon Android client or open in another browser to establish an authenticated session without exposing your long-lived control token.
- **Tailscale Serve** — inspect status and toggle Tailscale Serve from the browser. When enabled, your Holon instance is securely shared across your private tailnet with automatic HTTPS certificates, requiring no manual firewall or reverse proxy setup.

Pairing prefers a valid Serve HTTPS destination; the phone must join the tailnet
and have ACL access. A custom destination overrides the default, and LAN remains
an alternative. From an HTTPS reverse proxy, the current origin can be used
without passing `--advertise`; serve Web and API at the same origin's root.
OIDC users use normal login rather than ticket pairing. Serve needs effective
control authentication and a loopback-capable backend, but does not require LAN
access. The menu may prepare a private token and restart its managed daemon after
an explicit enable confirmation; the Web UI only provides configuration guidance.
Enabling menu LAN access binds all IPv4 interfaces (potentially public ones), not
just one LAN adapter, while retaining loopback for Serve.

### Internationalization (i18n)

Choose English or Simplified Chinese in [Settings](#settings). Changing the
interface language does not translate agent responses or file contents.

The Settings page also includes a **search provider** section for configuring
web search and native search providers through the browser.

### UI Icons

Use icon tooltips to identify an action before selecting it. For file actions,
see [Workspace File Browser](#workspace-file-browser).

### Inspector (Right Panel)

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
  bindings, and lets you edit tool and event scopes, sync a connector, unbind
  it, add a direct override for an inherited binding, bind a host connector,
  and preview tool schemas on demand. Inbox subscription diagnostics show the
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
  and [Connect Event Inbox](connect-event-inbox.md).
- **Tool latency** — per-tool call count and total duration.

The inspector refreshes while it is open and stops background reads when the
panel is collapsed. Task and WorkItem details update in place. For delegated
child agents, click the conversation button to switch into the subagent view
without a full-page reload, then use the return link to resume the parent.

Expand the right panel when you need more room to read a detail view.

## Remote Access

The Web GUI works with Holon's remote access modes. When the daemon is
configured for remote access (tunnel, tailnet, or LAN), open the GUI URL
through the same endpoint:

```text
# Example: LAN access from another machine on the same network
http://<daemon-host>:7878/
```

Configure CORS if accessing from a different origin. See
[Remote Access](/guides/connect-remote-runtime) and
[Configuration](/reference/configuration) for details.

## Embedded vs Development Build

Release binaries include the Web GUI. Start the daemon and open its browser
origin; normal use needs no Node.js installation or UI build.

For UI development, follow [Run Holon locally](../maintainers/local-runtime.md#web-gui-development).

## Performance Diagnostics

If a request is slow, first inspect the agent's wait reason and execution
details. For counters across the runtime, use the
[observability guide](configure-observability.md). The endpoint and field
definitions are in [Runtime performance snapshots](../reference/observability.md#runtime-performance-snapshots).

### Job Monitoring

Long-running operations such as skill installation run as tracked jobs
instead of blocking the request:

- **Inline progress** — the Skills page shows a progress indicator for the
  running job, with success or error feedback when it finishes.
- **Job status** — API clients can check `/api/jobs/{job_id}` for progress and
  errors.

## Verify your session

Check that your test request appears under the intended agent and has a new
response. For file work, open the promised artifact and check its execution
root. Refresh the page and confirm that the persisted conversation and work
status remain visible; live animation alone is not evidence of a saved result.

## Troubleshooting

- **Login loops:** Check the selected auth mode and the browser's session.
  For OIDC, verify the callback URL using the
  [OIDC guide](configure-oidc-authentication.md).
- **Page loads but requests fail:** Check the API origin, proxy routing, and
  authentication. Follow [Remote access](connect-remote-runtime.md).
- **No new activity:** Read the agent's wait reason and Task status. Refresh
  once to distinguish a disconnected event stream from paused work; avoid
  resubmitting the same request until you know whether it was accepted.
- **Skill installation still running:** Inspect its job status before retrying.
  The initial request can return before installation finishes.
- **File link fails:** Check the registered workspace and execution root.
  A moved or removed worktree may make an old reference unavailable.
- **Model unavailable:** Check provider credentials and model routing in
  [Configure models](configure-models.md).

## See Also

- [Run your first agent](../getting-started/first-agent.md) — the first-session walkthrough
- [Connect to a remote Holon runtime](/guides/connect-remote-runtime) — use the GUI from another machine
- [Troubleshoot a Holon task](/guides/troubleshooting) — diagnose common problems
- [Configuration Reference](/reference/configuration) — CORS, ports, and
  control plane settings
- [Configure OIDC authentication](/guides/configure-oidc-authentication.md) — set up team SSO and session policies
