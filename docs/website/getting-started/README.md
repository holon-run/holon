---
title: "Quickstart: Run your first AI agent locally"
summary: Install Holon, configure a model, and get your first autonomous AI assistant running locally in minutes.
order: 10
---

# Getting started: Run your first AI agent locally

Holon ships as an installable release. This section gives you
the shortest path from install to a running agent, then shows where to branch
based on what you want to do next.

## Fastest path

```bash
brew tap holon-run/tap && brew install holon
holon onboard
holon daemon start
```

Open <http://localhost:7878> or run `holon tui`. A successful first session
means you can:

1. send a bounded request to the default main agent;
2. see the agent inspect a real workspace or run an approved tool;
3. receive a concise result or an explicit request for the next decision.

The walkthroughs below cover provider setup, installation, connecting with
the TUI, and creating your first agent.

For the first durable workflow, choose a responsibility with a natural wait:
following a pull request through CI, investigating an issue while waiting for
evidence, or coordinating a release with explicit human approval.

## Which runtime mode should I use?

Holon gives you three ways to interact with the runtime:

| Mode | Command | Best for |
|------|---------|----------|
| **One-shot** | `holon run "..."` | Bounded tasks that finish in one command invocation |
| **Daemon + TUI** | `holon daemon start` + `holon tui` | Interactive agent sessions with state, queues, and workspaces |
| **Daemon + HTTP** | `holon daemon start` + HTTP client | Integrations, automation, control-plane consumers |

The first-agent walkthrough below covers a named agent and client follow-up,
with a one-shot alternative for a bounded question. One command invocation can
include several model and tool turns.

## After your first agent responds

| What do you want to try? | Start here | Check the result |
| --- | --- | --- |
| Run a scheduled check | [Keep the assistant running](../guides/run-always-on-local-assistant.md) and [set a timer](../guides/schedule-agent-work.md). | Close the client, leave the runtime running, then reconnect after the timer fires. Look for the check in the task history. |
| Call an external service | Choose a [connector](/connectors/), [grant access](../concepts/connectors-and-access.md), then try a read-only [MCP](../guides/connect-mcp-event-sources.md) or [HTTP](../guides/connect-http-connectors.md) tool. | Compare the returned data with the service. |
| Track a GitHub pull request | [Subscribe with `holon inbox follow-pr`](../guides/connect-mcp-event-sources.md) and [ask the reviewer to wait](../guides/build-code-reviewer.md). | After a new comment, compare the reviewer's wake report with the PR and its current head SHA. |
| Hand off a review | [Create agents from templates](../guides/create-agent.md), [assign roles](../guides/organize-agent-skills-and-roles.md), then [delegate a check](../guides/delegate-work.md). | Ask for a file and line number. Verify the finding against the same revision. |

You can run several agents on your own. To give coworkers separate logins to the same server, see [Share an agent with coworkers](../guides/share-with-your-team.md).

## Explore other workflows

- **[Run a long-lived task](../guides/run-long-lived-task.md)** — track progress, wait for events, and verify completion
- **[Delegate work to another agent](../guides/delegate-work.md)** — hand a scoped task to a child agent
- **[Use the remote CLI](../guides/use-remote-cli.md)** — connect to a running server from your terminal
- **[Call Holon from another agent](../guides/call-holon-from-agents.md)** — install the `holon` skill and verify a handoff
- **[Automate Holon over HTTP](../guides/automate-over-http.md)** — drive Holon from code
- **[Concepts](../concepts/)** — agents, reusable roles, workspaces, and continuing work
- **[CLI reference](../reference/cli.md)** — full command surface
- **[Troubleshoot a Holon task](../guides/troubleshooting.md)** — diagnose common setup problems

## Contribute or develop?

If you plan to modify or contribute to Holon itself:

- **[Run Holon locally](../maintainers/local-runtime.md)** — conservative development workflow
- **[Documentation workflow](../maintainers/documentation-workflow.md)** — how to build and preview this site
- Repository `docs/` directory — RFCs, implementation decisions, and architecture notes

## Requirements

- Holon installed on `PATH` (Homebrew, `install.sh`, npm, or direct binary; see the walkthrough below)
- Access to a supported model provider and its required credentials

## Community & feedback

- Join the [Holon Pioneers Google Group](https://groups.google.com/g/holon-pioneers) to exchange experience, discuss recipes, and test early releases.
- Follow [@holonrun on X](https://x.com/holonrun) for product announcements and runtime highlights.
- Report issues and request features on [GitHub Issues](https://github.com/holon-run/holon/issues).

## Looking for contributor specifications?

If you are contributing to the Holon runtime engine or need internal lifecycle state machine contracts, consult the [Runtime specs](../spec/) and repository development guidelines.

<!-- INDEX:START -->

- [Create your first agent](./first-agent.md)
  Install Holon, configure a model, and get a verified result from a named agent.
  <!-- mdorigin:index kind=article -->

- [Onboarding guide](./onboarding.md)
  Interactive setup with `holon onboard` — provider, credential, model, and search configuration.
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
