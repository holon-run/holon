---
title: "How-To Guides: Step-by-step agent workflows"
summary: Practical guides to automate coding tasks, delegate work across agents, connect tools, and run long-lived AI workflows.
order: 30
---

# Guides: Step-by-step agent workflows

Choose a guide for the outcome you want. Each gives the prerequisites,
steps, and checks needed to finish the task. If you have not yet run a
successful request, start with [Getting started](../getting-started/).

The catalog follows a working sequence: set up agents and extensions, run
and follow continuing work, configure models and memory, connect clients,
then work with web content, images, and apps. The final guides cover checking
results, troubleshooting, and runtime telemetry.

Read [Concepts](../concepts/) for the underlying objects and boundaries.
Use [Reference](../reference/) for complete command syntax and schemas.

<!-- INDEX:START -->

- [Create an agent from a template](./create-agent.md)
  Instantiate a dedicated role agent in the Web GUI from an inspected template, confirm its isolated home and skills, and verify it with one read-only task.
  <!-- mdorigin:index kind=article -->

- [Create and customize a dedicated role agent with permission boundaries](./customize-agent.md)
  Spin up a role agent from a template or select an existing agent in the Web GUI, persist standing responsibilities and approval gates in AGENTS.md and operator memory through natural conversation, and verify boundaries with a read-only dry run.
  <!-- mdorigin:index kind=article -->

- [Create an agent template](./create-agent-template.md)
  Write a role contract, add optional skill dependencies, and test it with a new agent.
  <!-- mdorigin:index kind=article -->

- [Install, enable, and update skills](./use-skills.md)
  Manage the shared Skill Library and verify the skills available to a selected agent.
  <!-- mdorigin:index kind=article -->

- [Write and verify a skill](./write-skill.md)
  Author a small SKILL.md workflow, enable it for a test agent, and verify that it is loaded and followed.
  <!-- mdorigin:index kind=article -->

- [Work in a project workspace or Git worktree](./work-with-workspaces.md)
  Attach your local repository in conversation, isolate coding tasks in managed Git worktrees, verify changes safely, and clean up without touching your main working directory.
  <!-- mdorigin:index kind=article -->

- [Run an always-on AI assistant on your own computer](./run-always-on-local-assistant.md)
  Bridge a local model you already chat with into an assistant that keeps working after the chat window closes: durable WorkItems, scheduled wakeups, and results you verify from any device.
  <!-- mdorigin:index kind=article -->

- [Keep your always-on agent coming back after a reboot with systemd or launchd](./run-at-boot-systemd-launchd.md)
  Supervise holon serve with a systemd user unit or a launchd LaunchAgent, keep the same HOLON_HOME and token file, and verify supervisor state, phone pairing, and open work after a real reboot.
  <!-- mdorigin:index kind=article -->

- [Run a long-lived task](./run-long-lived-task.md)
  Keep an agent working after closing your terminal, wait for dependencies, and retrieve the same task result across sessions.
  <!-- mdorigin:index kind=article -->

- [Delegate Complex Tasks to Subagents Safely and Verify Deliverables](./delegate-work.md)
  Instruct your primary agent in plain language to delegate deep audits, isolated test runs, or refactors to scoped subagents with strict read-only or worktree boundaries, then verify deliverables and clean up instances safely.
  <!-- mdorigin:index kind=article -->

- [Build an AI Agent ecosystem researcher for multi-repo research](./build-agent-ecosystem-researcher.md)
  Reuse the Research Steward template and multi-workspace mechanism. Learn the autonomous knowledge base design, auto-clone workspace attach, concise task prompts, and mobile link sharing workflows.
  <!-- mdorigin:index kind=article -->

- [Build a traceable research and decision-brief workflow with research-steward](./build-research-steward.md)
  Instantiate the research-steward template in the Web GUI, drive question framing, primary-source ledgers, citation verification, and structured decision briefs in conversation, and track unresolved follow-ups across sessions.
  <!-- mdorigin:index kind=article -->

- [Build a local Code Reviewer that follows PRs](./build-code-reviewer.md)
  Create a reviewer agent from the code-reviewer template, then ask it in conversation to attach your repository, record merge permissions, subscribe to GitHub events, and follow commits and CI through merge.
  <!-- mdorigin:index kind=article -->

- [Build a local Docs Steward that keeps docs in sync with code](./build-docs-steward.md)
  Create a documentation hygiene agent from the docs-steward template, ask it in conversation to attach your repository, audit drift between code and docs, and submit cited, docs-only PRs in an isolated worktree.
  <!-- mdorigin:index kind=article -->

- [Organize agent skills across dedicated roles](./organize-agent-skills-and-roles.md)
  Avoid tool clutter and instruction conflicts by giving each long-lived agent its own focused skills, boundaries, and workspace permissions.
  <!-- mdorigin:index kind=article -->

- [Run or follow GitHub issues and PR fixes with Holon](./run-github-task.md)
  Choose between a conversational, worktree-isolated workflow in the Web GUI for multi-round issues and PRs or one-shot holon solve runs from CLI and CI, with explicit preflight checks, publication gates, and cleanup.
  <!-- mdorigin:index kind=article -->

- [Connect external events: Webhooks from GitHub to incident alerts](./connect-external-events.md)
  Configure external Webhook callbacks in natural dialogue, suspend tasks with zero token consumption, and resume securely on external events.
  <!-- mdorigin:index kind=article -->

- [Unify external notifications and async events with Agent Inbox](./connect-event-inbox.md)
  Subscribe to shared GitHub, email, and Feishu streams via AgentInbox, wake agents with low-noise wake_hint signals, triage unread batches safely, and clean up temporary follows.
  <!-- mdorigin:index kind=article -->

- [Connect MCP event sources and tools](./connect-mcp-event-sources.md)
  Register an MCP connector, bind an agent to scoped tools and events, stream or poll its events into the inbox, and call bound tools without exposing credentials.
  <!-- mdorigin:index kind=article -->

- [Connect HTTP APIs as agent tools](./connect-http-connectors.md)
  Register an OpenAPI, GraphQL, or JSON-RPC service as a connector, bind its operations to an agent, and call them without exposing credentials.
  <!-- mdorigin:index kind=article -->

- [Schedule agent work](./schedule-agent-work.md)
  Schedule an authorized read-only check, verify the resulting work, and cancel the timer.
  <!-- mdorigin:index kind=article -->

- [Automate Holon over HTTP](./automate-over-http.md)
  Authenticate, submit one tracked objective, follow its state, and retrieve its completion report.
  <!-- mdorigin:index kind=article -->

- [Configure and Switch Models: From Local Ollama to Multi-Cloud Failover](./configure-models.md)
  Run agents offline with zero-token-cost local Ollama models, connect cloud providers via interactive onboarding, inspect active models conversationally, and configure resilient multi-cloud failover chains.
  <!-- mdorigin:index kind=article -->

- [Run Private Agents in Offline and Self-Hosted Environments: From Ollama to Private Search and Local Toolchains](./run-offline-private-agent.md)
  Deploy Holon in air-gapped or self-hosted intranet environments: lock local Ollama/vLLM models, disable cloud fallback, configure SearXNG or command-based local search, enforce WebFetch host allowlists, set local toolchain rules, and verify boundaries in chat.
  <!-- mdorigin:index kind=article -->

- [Configure advisory decisions](./configure-decision-subsystem.md)
  Choose a Decision route, set call limits, and verify a recommendation or explicit abstention.
  <!-- mdorigin:index kind=article -->

- [Manage agent memory: From long-term preferences and raw history retrieval to memory auditing and pruning](./manage-agent-memory.md)
  Have agents record durable preferences in natural dialogue, retrieve factual evidence from immutable raw history, and audit or prune obsolete memories when workflows change.
  <!-- mdorigin:index kind=article -->

- [Connect to a remote Holon runtime](./connect-remote-runtime.md)
  Reach a runtime from another computer or mobile phone and retrieve task results.
  <!-- mdorigin:index kind=article -->

- [Use the Web GUI](./use-web-gui.md)
  Drive agents, work items, and skills from the browser.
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

- [Wake Holon Agents on Web Page Changes with Self-Hosted changedetection.io](./changedetection-webhook-setup.md)
  Monitor web pages with self-hosted changedetection.io and wake Holon agents via webhook callbacks when changes are detected: Docker deployment, watch and notification configuration, and end-to-end verification.
  <!-- mdorigin:index kind=article -->

- [Wake Holon Agents on Error Alerts with Self-Hosted GlitchTip](./glitchtip-error-alerts.md)
  Self-hosted GlitchTip as error tracking: errors ingested via Sentry-compatible endpoints generate issues, project alert webhooks wake Holon, and agents verify issues and events via REST APIs without modifying Holon runtime code.
  <!-- mdorigin:index kind=article -->

- [Share AI assistants with your team](./share-with-your-team.md)
  Deploy Holon on a shared server, enable team sign-in, assign tasks to common assistants, and track progress together.
  <!-- mdorigin:index kind=article -->

- [Connect with the Android client](./connect-android-client.md)
  Set up the native Android client, pair with a running Holon daemon, and manage agents on mobile.
  <!-- mdorigin:index kind=article -->

- [Connect with the iOS client](./connect-ios-client.md)
  Set up the native iOS client, pair with a running Holon daemon, inspect deliverables and files, and report AI content on iPhone and iPad.
  <!-- mdorigin:index kind=article -->

- [Fetch and search web content](./use-web-tools.md)
  Choose between search and fetch, then read the result without trusting it blindly.
  <!-- mdorigin:index kind=article -->

- [Set Up Self-Hosted SearXNG as Holon WebSearch Provider](./searxng-websearch-provider.md)
  Deploy self-hosted SearXNG with Docker as a credential-free search backend for Holon WebSearch: network tuning, Holon provider configuration, and end-to-end troubleshooting.
  <!-- mdorigin:index kind=article -->

- [Generate an image](./generate-image.md)
  Write a prompt, generate an image, and find the result on disk.
  <!-- mdorigin:index kind=article -->

- [Inspect an image with a vision tool](./inspect-image.md)
  Point a vision model at a local image and read back what it sees.
  <!-- mdorigin:index kind=article -->

- [Build and host local interactive apps](./host-local-apps.md)
  Ask your agent in conversation to create a web dashboard under its apps directory, submit structured requests with window.Holon.request(), and inspect live queue events without running CLI commands.
  <!-- mdorigin:index kind=article -->

- [Observe agent work](./observe-agent-work.md)
  Locate an agent's objective, inspect task progress, and retrieve the completion report and artifacts.
  <!-- mdorigin:index kind=article -->

- [Troubleshoot a stuck or unresponsive agent task](./troubleshooting.md)
  Diagnose silent, stalled, or failed agent tasks in Web GUI conversation first, distinguish active WaitFor pauses from real blockers, inspect TaskStatus and subagents, and resume safely without duplicating work.
  <!-- mdorigin:index kind=article -->

- [Configure observability](./configure-observability.md)
  Export traces, scrape protected metrics, and verify the telemetry path separately from task execution.
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
