---
title: "How-To Guides: Step-by-step agent workflows"
summary: Practical guides to automate coding tasks, delegate work across agents, connect tools, and run long-lived AI workflows.
order: 30
---

# Guides: Step-by-step agent workflows

Choose a guide for the outcome you want. Each gives the prerequisites,
steps, and checks needed to finish the task. If you have not yet run a
successful request, start with [Getting started](../getting-started/).

This page and the sidebar group guides by task. To connect an external
service, see **Connectors & integrations**. To schedule recurring work,
see **Ongoing work & automation**.

Read [Concepts](../concepts/) for the underlying objects and boundaries.
Use [Reference](../reference/) for complete command syntax and schemas.

<!-- INDEX:START -->

## Create & customize agents

- [Create an agent from a template](./create-agent.md)
  Instantiate a dedicated role agent in the Web GUI from an inspected template, confirm its isolated home and skills, and verify it with one read-only task.
  <!-- mdorigin:index kind=article -->

- [Create and customize a dedicated role agent with permission boundaries](./customize-agent.md)
  Spin up a role agent from a template or select an existing agent in the Web GUI, persist standing responsibilities and approval gates in AGENTS.md and operator memory through natural conversation, and verify boundaries with a read-only dry run.
  <!-- mdorigin:index kind=article -->

- [Create an agent template](./create-agent-template.md)
  Write a role contract, add optional skill dependencies, and test it with a new agent.
  <!-- mdorigin:index kind=article -->

- [Discover, enable, and verify agent skills](./use-skills.md)
  Extend an agent's capabilities with specialized skills through conversational prompts, verify tool boundaries in AGENTS.md, and run minimal test workflows without memorizing CLI syntax.
  <!-- mdorigin:index kind=article -->

- [Write and verify a skill](./write-skill.md)
  Author a small SKILL.md workflow, enable it for a test agent, and verify that it is loaded and followed.
  <!-- mdorigin:index kind=article -->

## Ongoing work & automation

- [Run an always-on AI assistant on your own computer](./run-always-on-local-assistant.md)
  Bridge a local model you already chat with, such as Ollama or vLLM, to an assistant that keeps working after you close the chat window: durable WorkItems, scheduled wakeups, and results you verify from any device.
  <!-- mdorigin:index kind=article -->

- [Run unattended long-lived tasks and recover across sessions](./run-long-lived-task.md)
  Assign long-running coding goals in conversation, let the agent execute in background WorkItems with zero-token sleep, and resume seamlessly after disconnecting or switching devices.
  <!-- mdorigin:index kind=article -->

- [Schedule recurring agent checks and timers](./schedule-agent-work.md)
  Configure durable recurring timers and calendar schedules in conversation, enforce read-only audit boundaries, inspect wake reports, and cancel schedules safely.
  <!-- mdorigin:index kind=article -->

- [Automate Holon over HTTP](./automate-over-http.md)
  Authenticate, submit one tracked objective, follow its state, and retrieve its completion report.
  <!-- mdorigin:index kind=article -->

## Multi-agent collaboration

- [Delegate Complex Tasks to Subagents Safely and Verify Deliverables](./delegate-work.md)
  Choose between messaging a peer and supervising a subagent. Check the result and save the work before cleanup.
  <!-- mdorigin:index kind=article -->

- [Organize agent skills across dedicated roles](./organize-agent-skills-and-roles.md)
  Avoid skill clutter and instruction conflicts by giving each long-lived agent its own focused skills, role boundaries, and workspace roots.
  <!-- mdorigin:index kind=article -->

## Connectors & integrations

- [Connect MCP event sources and tools](./connect-mcp-event-sources.md)
  Register an MCP connector, grant an agent access, and subscribe to events in the built-in Inbox. Call tools without exposing credentials.
  <!-- mdorigin:index kind=article -->

- [Connect HTTP APIs as agent tools](./connect-http-connectors.md)
  Register an OpenAPI, GraphQL, or JSON-RPC service as a connector and let an agent call it without exposing credentials.
  <!-- mdorigin:index kind=article -->

- [Build an AgentInbox plugin](./develop-agentinbox-plugin.md)
  Write a Python MCP server, test it offline, and deliver one event to a Holon agent without waking it.
  <!-- mdorigin:index kind=article -->

- [Connect external events: Webhooks from GitHub to incident alerts](./connect-external-events.md)
  Send a webhook to the built-in Inbox, verify delivery, acknowledge one entry, and rotate or revoke the URL.
  <!-- mdorigin:index kind=article -->

- [Wake Holon Agents on Error Alerts with Self-Hosted GlitchTip](./glitchtip-error-alerts.md)
  Self-hosted GlitchTip as error tracking: errors ingested via Sentry-compatible endpoints generate issues, project alert webhooks wake Holon, and agents verify issues and events via REST APIs without modifying Holon runtime code.
  <!-- mdorigin:index kind=article -->

- [Wake Holon Agents on Web Page Changes with Self-Hosted changedetection.io](./changedetection-webhook-setup.md)
  Monitor web pages with self-hosted changedetection.io and wake Holon agents via webhook callbacks when changes are detected: Docker deployment, watch and notification configuration, and end-to-end verification.
  <!-- mdorigin:index kind=article -->

- [Unify external notifications and async events with Agent Inbox (Legacy)](./connect-event-inbox.md)
  Maintain an existing @holon-run/agentinbox deployment. For new setups, use Holon's built-in Inbox with MCP connectors or webhooks.
  <!-- mdorigin:index kind=article -->

## Workspaces & development

- [Work in a project workspace or Git worktree](./work-with-workspaces.md)
  Attach your local repository in conversation, isolate coding tasks in managed Git worktrees, verify changes safely, and clean up without touching your main working directory.
  <!-- mdorigin:index kind=article -->

- [Run or follow GitHub issues and PR fixes with Holon](./run-github-task.md)
  Choose between a conversational, worktree-isolated workflow in the Web GUI for multi-round issues and PRs or one-shot holon solve runs from CLI and CI, with explicit preflight checks, publication gates, and cleanup.
  <!-- mdorigin:index kind=article -->

- [Build a local Code Reviewer that follows PRs](./build-code-reviewer.md)
  Create a reviewer agent from the code-reviewer template, then ask it in conversation to attach your repository, record merge permissions, subscribe to GitHub events, and follow commits and CI through merge.
  <!-- mdorigin:index kind=article -->

- [Build a local Docs Steward that keeps docs in sync with code](./build-docs-steward.md)
  Create a documentation hygiene agent from the docs-steward template, ask it in conversation to attach your repository, audit drift between code and docs, and submit cited, docs-only PRs in an isolated worktree.
  <!-- mdorigin:index kind=article -->

- [Build and host local interactive apps](./host-local-apps.md)
  Ask your agent in conversation to create a web dashboard under its apps directory, submit structured requests with window.Holon.request(), and inspect live queue events without running CLI commands.
  <!-- mdorigin:index kind=article -->

## Research & web tools

- [Build a traceable research and decision-brief workflow with research-steward](./build-research-steward.md)
  Instantiate the research-steward template in the Web GUI, drive question framing, primary-source ledgers, citation verification, and structured decision briefs in conversation, and track unresolved follow-ups across sessions.
  <!-- mdorigin:index kind=article -->

- [Build an AI Agent ecosystem researcher for multi-repo research](./build-agent-ecosystem-researcher.md)
  Reuse the Research Steward template and multi-workspace mechanism. Learn the autonomous knowledge base design, auto-clone workspace attach, concise task prompts, and mobile link sharing workflows.
  <!-- mdorigin:index kind=article -->

- [Fetch and search web content](./use-web-tools.md)
  Choose between search and fetch, then read the result without trusting it blindly.
  <!-- mdorigin:index kind=article -->

- [Set Up Self-Hosted SearXNG as Holon WebSearch Provider](./searxng-websearch-provider.md)
  Deploy self-hosted SearXNG with Docker as a credential-free search backend for Holon WebSearch: network tuning, Holon provider configuration, and end-to-end troubleshooting.
  <!-- mdorigin:index kind=article -->

## Models, memory & images

- [Configure and Switch Models: From Local Ollama to Multi-Cloud Failover](./configure-models.md)
  Run agents offline with zero-token-cost local Ollama models, connect cloud providers via interactive onboarding, inspect active models conversationally, and configure resilient multi-cloud failover chains.
  <!-- mdorigin:index kind=article -->

- [Configure advisory decisions](./configure-decision-subsystem.md)
  Choose a Decision route, set call limits, and verify a recommendation or explicit abstention.
  <!-- mdorigin:index kind=article -->

- [Manage agent memory: From long-term preferences and raw history retrieval to memory auditing and pruning](./manage-agent-memory.md)
  Have agents record durable preferences in natural dialogue, retrieve factual evidence from immutable raw history, and audit or prune obsolete memories when workflows change.
  <!-- mdorigin:index kind=article -->

- [Generate an image](./generate-image.md)
  Write a prompt, generate an image, and find the result on disk.
  <!-- mdorigin:index kind=article -->

- [Inspect an image with a vision tool](./inspect-image.md)
  Point a vision model at a local image and read back what it sees.
  <!-- mdorigin:index kind=article -->

## Clients & remote access

- [Use the Web GUI](./use-web-gui.md)
  Sign in, send a request, and verify the result.
  <!-- mdorigin:index kind=article -->

- [Web GUI: Dashboard, conversations, and inspector](./use-web-gui-conversation.md)
  Check agent activity, search memory, and inspect a turn.
  <!-- mdorigin:index kind=article -->

- [Web GUI: Workspace files and Finder](./use-web-gui-files.md)
  Preview or download workspace files and set up Finder on macOS.
  <!-- mdorigin:index kind=article -->

- [Web GUI: Templates, skills, and jobs](./use-web-gui-skills.md)
  Create an agent from a template and track skill installation jobs.
  <!-- mdorigin:index kind=article -->

- [Web GUI: Settings, language, and icons](./use-web-gui-settings.md)
  Manage models, connectors, credentials, pairing, and language.
  <!-- mdorigin:index kind=article -->

- [Web GUI: Remote access, builds, and diagnostics](./use-web-gui-diagnostics.md)
  Check remote access, compare builds, and inspect turn timings.
  <!-- mdorigin:index kind=article -->

- [Connect to a remote Holon runtime](./connect-remote-runtime.md)
  Reach a runtime from another computer or mobile phone and retrieve task results.
  <!-- mdorigin:index kind=article -->

- [Connect with the iOS client](./connect-ios-client.md)
  Set up the native iOS client, pair with a running Holon daemon, inspect deliverables and files, and report AI content on iPhone and iPad.
  <!-- mdorigin:index kind=article -->

- [Connect with the Android client](./connect-android-client.md)
  Set up the native Android client, pair with a running Holon daemon, and manage agents on mobile.
  <!-- mdorigin:index kind=article -->

## Deployment & team access

- [Keep your always-on agent coming back after a reboot with systemd or launchd](./run-at-boot-systemd-launchd.md)
  Supervise holon serve with a systemd user unit on Linux or a launchd LaunchAgent on macOS, keep the same HOLON_HOME and token file, then verify three things after a real reboot: supervisor state, phone pairing, and an open WorkItem.
  <!-- mdorigin:index kind=article -->

- [Run Private Agents in Offline and Self-Hosted Environments: From Ollama to Private Search and Local Toolchains](./run-offline-private-agent.md)
  Deploy Holon in air-gapped or self-hosted intranet environments: lock local Ollama/vLLM models, disable cloud fallback, configure SearXNG or command-based local search, enforce WebFetch host allowlists, set local toolchain rules, and verify boundaries in chat.
  <!-- mdorigin:index kind=article -->

- [Share AI assistants with your team](./share-with-your-team.md)
  Deploy Holon on a shared server, enable team sign-in, assign tasks to common assistants, and track progress together.
  <!-- mdorigin:index kind=article -->

- [Configure OIDC authentication](./configure-oidc-authentication.md)
  Set up OpenID Connect single sign-on, attribute prompts in shared team runtimes, tune session policies, and audit user activity.
  <!-- mdorigin:index kind=article -->

- [Configure OIDC Single Sign-On with Google Workspace](./google-workspace-oidc-authentication.md)
  Create an OAuth client in Google Cloud, configure Google Workspace as Holon's identity provider, enforce organization access boundaries, and verify single sign-on.
  <!-- mdorigin:index kind=article -->

- [Configure OIDC Single Sign-On with Self-Hosted GitLab CE](./gitlab-ce-oidc-authentication.md)
  Deploy a self-hosted GitLab CE instance, register an OAuth application, configure Holon's OIDC authentication, and verify end-to-end single sign-on without external accounts.
  <!-- mdorigin:index kind=article -->

- [Configure OIDC Single Sign-On with Self-Hosted Keycloak](./keycloak-oidc-authentication.md)
  Deploy a self-hosted Keycloak instance with Docker, configure realms and clients, set up Holon's OIDC authentication, and verify end-to-end single sign-on without external accounts.
  <!-- mdorigin:index kind=article -->

- [Configure OIDC Single Sign-On with Self-Hosted Casdoor](./casdoor-oidc-authentication.md)
  Deploy a self-hosted Casdoor instance with Docker, initialize organizations and applications, configure Holon's OIDC authentication, and verify end-to-end single sign-on without external accounts.
  <!-- mdorigin:index kind=article -->

## Operations & troubleshooting

- [Observe, track, and verify agent progress](./observe-agent-work.md)
  Track an agent's live execution status, inspect dynamic Todo checklists in the Web GUI, diagnose active waits in conversation, and verify completion reports and artifacts without tailing raw terminal logs.
  <!-- mdorigin:index kind=article -->

- [Troubleshoot a stuck or unresponsive agent task](./troubleshooting.md)
  Diagnose silent, stalled, or failed agent tasks in Web GUI conversation first, distinguish active WaitFor pauses from real blockers, inspect TaskStatus and subagents, and resume safely without duplicating work.
  <!-- mdorigin:index kind=article -->

- [Configure observability](./configure-observability.md)
  Export traces, scrape protected metrics, and verify the telemetry path separately from task execution.
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
