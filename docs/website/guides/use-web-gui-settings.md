---
title: "Web GUI: Settings, language, and icons"
summary: Manage models, connectors, credentials, pairing, and language.
order: 174
---

# Web GUI: Settings, language, and icons

Open Settings to manage model providers, connector access, and device pairing. You can also change the display language here.

Back to [Use the Web GUI](./use-web-gui.md).

## Settings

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
    connector, or grant access to all agents (`*`) or one agent. Before
    deleting a connector, check how many bindings the dialog says it will remove.
    **Access covers the whole connector.** Selecting tools or events in the
    binding dialog does not restrict that grant. To receive events, open an
    Event Inbox subscription (see
    [Receive external events in the Event Inbox](connect-event-inbox.md) and
    [Connect MCP event sources and tools](connect-mcp-event-sources.md)); see
    [Connect HTTP APIs as agent tools](connect-http-connectors.md) for HTTP API
    tool semantics.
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

## Internationalization (i18n)

Choose English or Simplified Chinese in [Settings](#settings). Changing the
interface language does not translate agent responses or file contents.

The Settings page also includes a **search provider** section for configuring
web search and native search providers through the browser.

## UI Icons

Use icon tooltips to identify an action before selecting it. For file actions,
see [Workspace File Browser](./use-web-gui-files.md).
