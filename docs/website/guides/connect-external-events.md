---
title: "Connect external events: Webhooks from GitHub to incident alerts"
summary: Send a webhook to the built-in Inbox, verify delivery, acknowledge one entry, and rotate or revoke the URL.
order: 100
---

# Connect external events: Webhooks from GitHub to incident alerts

Use a built-in Inbox webhook when a CI server or alerting service can send an HTTP POST to Holon. This example follows a GitHub Actions run. You’ll test delivery before trusting a wake to resume work.

If Holon needs to poll the source, see [MCP event subscriptions](connect-mcp-event-sources.md). To query an API from the agent, see [HTTP connectors](connect-http-connectors.md). [Connectors and access](../concepts/connectors-and-access.md) explains which permissions each path needs.

## Prerequisites

- A running Holon runtime, a test agent, and permission to manage its webhooks (`ExternalTrigger`).
- A private Bash session with `holon`, `jq`, and `curl`.
- A callback URL reachable by the sender. For public senders use HTTPS, expose only the webhook route, and redact paths from request logs.

For full HTTP routes, headers, limits, and filter rules, see [Events and timers](../reference/events-and-timers.md#inbox-webhooks-and-consumption).

---

## Practical Steps

### 1. Understand the Wake-Hint mechanism and trust boundaries

Check delivery and resumption separately. A `202 Accepted` receipt tells you how Holon handled the request. An `inserted` entry is durable, but a wake may come later or be suppressed by policy.

Anyone with the URL can post a payload. Treat it as a hint: read the entry, then check the source with a trusted read-only tool. A wake notifies the agent without clearing a work item’s `WaitFor(wake="external")`.

---

### 2. Provision a Webhook callback URL

Replace `builder` with your test agent ID. Put `--agent` before the webhook subcommand. Start with a read-only check:

```bash
AGENT=builder
holon inbox webhook --agent "$AGENT" list
```

The output is sanitized: it reports each binding's `webhook_name`, `status`, `token_fingerprint`, wake policy, and `callback_base_url_is_loopback` without exposing the capability token. If `callback_base_url_is_loopback` is `true`, external cloud senders will not be able to reach the generated URL until you configure a reachable public or tunnel `callback_base_url`.

Choose an unused name. Capture the URL without printing it:

```bash
set +x
WEBHOOK_URL=$(holon inbox webhook --agent "$AGENT" url --name github-ci \
  --policy coalesced --quiet-window-ms 5000 --max-hold-ms 30000 \
  --json | jq -er '.webhook_url')
```

`url` changes settings. For an active name it reuses the token but applies the supplied policy and filters. Omitting filters clears them. Use `list` for inspection.

The URL contains a secret (`iwh_…`). Keep it out of chats, issues, shared logs, and source control. After the test below, transfer it privately to the sender’s webhook configuration. For GitHub, select **Workflow runs** and send JSON by `POST`.

---

### 3. Instruct the agent to start the task and park for completion

For a live run, give the agent a condition it can verify:

> Track CI for the current head commit of PR #42. When notified, compare the run’s commit with the PR head and check the required jobs. If they’re still running, keep waiting. Report failures without retrying the jobs.

The agent can park with `WaitFor(wake="external", …)` and set `recheck_after_ms` as a fallback. This does not configure the sender. Once the agent verifies the condition, it can resume the work item with `PickWorkItem(work_item_id=…, clear_blocker=true, reason=…)`.

---

### 4. Send a test wake and verify end-to-end resumption

Run this in the same private shell. Pass the URL over stdin so it stays out of the `curl` argument list:

```bash
printf 'url = "%s"\n' "${WEBHOOK_URL:?}" | curl -q --config - -i -X POST \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: test-delivery-001" \
  -H "X-Holon-Event: workflow_run" \
  -H "X-Holon-Subject: PR #42 CI dry-run" \
  -d '{"repo":"owner/repo","pr":42,"status":"in_progress"}'
```

Expect `202 Accepted`. The actual position and IDs will vary:

```json
{
  "ok": true,
  "binding_id": "webhook:<agent_id>:github-ci",
  "disposition": "inserted",
  "entry_id": "<entry_id>",
  "position": 1
}
```

Sending the exact same request again with `Idempotency-Key: test-delivery-001` returns `202 Accepted` with `"disposition": "duplicate"` and the same `entry_id` and `position` (reusing the same deduplication ID with a **different** payload returns `409 external_event_id_conflict`). Built-in ingress maps `Idempotency-Key`, `Webhook-Id`, `X-GitHub-Delivery`, and `X-Request-Id` automatically for deduplication.

Set `ENTRY_ID` to the `entry_id` in the receipt. Read the test entry even if the agent has already acknowledged it:

```bash
ENTRY_ID='replace-with-entry-id'
holon inbox status --agent "$AGENT"
holon inbox read --agent "$AGENT" --binding "webhook:$AGENT:github-ci" --limit 10
holon inbox read "$ENTRY_ID" --agent "$AGENT"
```

Review the payload, then acknowledge just that entry. Avoid `--through`: it also acknowledges other bindings’ entries up to that position.

```bash
holon inbox ack --agent "$AGENT" --id "$ENTRY_ID"
```

The test payload cannot prove that CI finished. After connecting the real sender, check that the agent verifies the right commit and resumes only when the condition holds.

---

### 5. Common Integration Patterns

| External Service | Trigger Scenario | Recommended Inbox Webhook Configuration |
|---|---|---|
| **GitHub Actions** | CI build completion for PR reviews and merges | Repository webhook subscribing to `Workflow runs`. Holon reads `X-GitHub-Delivery` for deduplication and `X-GitHub-Event` as the event name; set a short `--quiet-window-ms` to coalesce multi-job fan-out, and have the agent verify Commit SHA and check-runs on wake. |
| **GitLab CI/CD** | Pipeline success or failure notifications | Project webhook subscribing to `Pipeline events`. Send `X-Holon-Event` or use a dedicated `--name gitlab-ci` binding; the agent queries GitLab state before resuming work. |
| **Monitoring Alerts (Alertmanager / Sentry)** | Incident alerts waking an on-call diagnostic agent | Configure a named webhook (for example `--name alerts --policy coalesced --quiet-window-ms 5000 --max-hold-ms 30000`) to absorb alert storms; the agent reads the entry, inspects cluster metrics and logs via read-only tools, and acks each triaged alert. |
| **Team Chatbots (Slack / Teams / Lark)** | Outbound bot webhook events notifying an agent | Configure the bot callback to post to a dedicated `--name chat-events` binding; if you need bidirectional structured event feeds and bound tools instead of raw webhooks, see [Connect MCP event sources and tools](connect-mcp-event-sources.md). |

---

## Production Security and Capability Lifecycle

### 1. Capability Rotation

If the URL leaks, rotate it immediately. Replace the sender’s stored URL with the new one:

```bash
set +x
WEBHOOK_URL=$(holon inbox webhook --agent "$AGENT" rotate --name github-ci --json | jq -er '.webhook_url')
```

Rotating bumps the binding's `generation`, immediately invalidates the old capability token, and returns a new `webhook_url` (`Cache-Control: no-store`). Requests to the old URL fail immediately with `403 Forbidden`.

To disable a webhook binding without issuing a replacement, revoke it:

```bash
holon inbox webhook --agent "$AGENT" revoke --name github-ci
unset WEBHOOK_URL
```

Calling `url` again for a revoked name creates a new token and reactivates the binding.

### 2. Automatic Cleanup on Agent Deletion

Stopping an agent does **not** revoke built-in webhooks. The stopped agent ignores wakes. Revoke the webhook explicitly to stop deliveries. Deleting the agent removes its Inbox entries, bindings, and tokens.

### 3. Migrating from deprecated `holon agent trigger` and legacy wake routes

`holon agent trigger`, `holon agent reset-callback`, and `/api/callbacks/wake/:callback_token` are deprecated. Create a named Inbox webhook, switch the sender to the new URL, and verify the receipt and entry. Then revoke the old trigger with `holon agent trigger revoke --agent "$AGENT" --id <trigger_id>`. Without `--id`, this revokes the default trigger.

See [Deprecated callback compatibility routes](../reference/events-and-timers.md#deprecated-callback-compatibility-routes) for the full compatibility table.

---

## Troubleshooting

### The external service sent a Webhook, but the agent did not resume

- **Verify network ingress and `callback_base_url`**: Run `holon inbox webhook --agent <agent_id> list` and check `callback_base_url_is_loopback`. If Holon listens only on `127.0.0.1`, public services cannot reach it without a reverse proxy or tunnel.
- **Check the HTTP response code**:
  - `403 Forbidden`: Check for an invalid, rotated, or revoked URL. Do not run `url` just to check status.
  - `409 external_event_id_conflict`: The sender reused a deduplication header (`Idempotency-Key`, `Webhook-Id`, `X-GitHub-Delivery`, or `X-Request-Id`) with a different payload.
  - `413 payload_too_large`: The request body exceeded the inbox payload limit (default 256 KB).
  - `429 inbox_backpressure`: The agent's unread inbox reached its quota (10,000 entries or 64 MiB); inspect and acknowledge backlog with `holon inbox read` and `holon inbox ack`.
- For `202`, check `disposition` first. `filtered` means no entry was saved. A retained entry can still be silent: check `--policy quiet`, `--wake-filter`, `X-Holon-Wake-Class: record_only`, and whether the agent is running.

### Why doesn't the agent trust the payload content directly?

- This is an intentional security boundary. Webhook payloads are stored as untrusted external evidence because anyone with the URL could spoof or manipulate the body. Holon treats inbound webhooks as wake and evidence signals; the agent must verify authoritative state via trusted read-only tools before taking action, preventing prompt injection and unauthorized execution.

---

## Related links

- [Connectors and access control](../concepts/connectors-and-access.md) — How webhooks, MCP event sources, HTTP connectors, and access boundaries fit together
- [Events, waits, and wakeups](../concepts/events-and-waits.md) — Event-driven kernel architecture and explicit `WaitFor` semantics
- [Events and timers reference](../reference/events-and-timers.md#inbox-webhooks-and-consumption) — Full HTTP routes, headers, limits, and CLI contracts
- [Connect MCP event sources and tools](connect-mcp-event-sources.md) — Stream or poll structured external events into the built-in Inbox with scoped credentials
- [Connect HTTP APIs as agent tools](connect-http-connectors.md) — Bind OpenAPI, GraphQL, or JSON-RPC APIs so woken agents can verify external state safely
- [Schedule Periodic Agent Work](schedule-agent-work.md) — One-shot, interval, and calendar timers
- [Wake Agents on Web Page Diffs with changedetection.io](changedetection-webhook-setup.md) — Monitoring web pages with webhook wakeups
- [Trust Boundaries and Authorization](../concepts/trust-boundaries.md) — Safe handling of untrusted inputs
