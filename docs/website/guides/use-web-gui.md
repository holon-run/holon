---
title: Use the Web GUI
summary: Sign in, send a request, and verify the result.
order: 170
---

# Use the Web GUI

The Web GUI runs inside the Holon daemon. Follow the steps below to send
your first request and check the result, or choose a task from the table.

| Task | Guide |
|------|-------|
| Search memory, inspect work, or delete turn content | [Dashboard, conversations, and inspector](./use-web-gui-conversation.md) |
| Preview a file or open it in Finder | [Workspace files and Finder](./use-web-gui-files.md) |
| Create an agent or track a skill installation | [Templates, skills, and jobs](./use-web-gui-skills.md) |
| Configure models, credentials, or connectors | [Settings, language, and icons](./use-web-gui-settings.md) |
| Check remote access or investigate slow turns | [Remote access, builds, and diagnostics](./use-web-gui-diagnostics.md) |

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

See [Workspace files and Finder](./use-web-gui-files.md) for file navigation and Finder integration.

## Pages

- <a id="dashboard"></a>[Dashboard](./use-web-gui-conversation.md#dashboard)
- <a id="agent-conversation"></a>[Agent Conversation](./use-web-gui-conversation.md#agent-conversation)
- <a id="delete-a-turns-content"></a>[Delete a turn's content](./use-web-gui-conversation.md#delete-a-turns-content)
- <a id="search"></a>[Search](./use-web-gui-conversation.md#search)
- <a id="keyboard-shortcuts-and-quick-switcher"></a>[Keyboard shortcuts and quick switcher](./use-web-gui-conversation.md#keyboard-shortcuts-and-quick-switcher)
- <a id="inspector-right-panel"></a>[Inspector (Right Panel)](./use-web-gui-conversation.md#inspector-right-panel)
- <a id="workspace-file-browser"></a>[Workspace File Browser](./use-web-gui-files.md#workspace-file-browser)
- <a id="optional-finder-integration-macos"></a>[Optional Finder integration (macOS)](./use-web-gui-files.md#optional-finder-integration-macos)
- <a id="agent-templates"></a>[Agent Templates](./use-web-gui-skills.md#agent-templates)
- <a id="skill-management"></a>[Skill Management](./use-web-gui-skills.md#skill-management)
- <a id="job-monitoring"></a>[Job Monitoring](./use-web-gui-skills.md#job-monitoring)
- <a id="settings"></a>[Settings](./use-web-gui-settings.md#settings)
- <a id="internationalization-i18n"></a>[Internationalization (i18n)](./use-web-gui-settings.md#internationalization-i18n)
- <a id="ui-icons"></a>[UI Icons](./use-web-gui-settings.md#ui-icons)
- <a id="remote-access"></a>[Remote Access](./use-web-gui-diagnostics.md#remote-access)
- <a id="embedded-vs-development-build"></a>[Embedded vs Development Build](./use-web-gui-diagnostics.md#embedded-vs-development-build)
- <a id="performance-diagnostics"></a>[Performance Diagnostics](./use-web-gui-diagnostics.md#performance-diagnostics)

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
