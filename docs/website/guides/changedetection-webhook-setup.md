---
title: Wake Holon Agents on Web Page Changes with Self-Hosted changedetection.io
summary: "Monitor web pages with self-hosted changedetection.io and wake Holon agents via webhook callbacks when changes are detected: Docker deployment, watch and notification configuration, and end-to-end verification."
order: 189
---

# Wake Holon Agents on Web Page Changes with Self-Hosted changedetection.io

changedetection.io is an open-source (Apache-2.0) web page change detection and monitoring tool: you configure a target URL, and when content changes, it alerts you via notification channels including custom webhooks. By connecting it to a Holon agent's external callback ingress, a detected web page change becomes a wake event. The awakened agent can then inspect the updated content, update its tasks, or act according to predefined rules. This guide walks through the complete workflow from deployment to end-to-end verification, fully reproducible on a single machine without third-party cloud accounts.

This scenario implements Holon's [Connect external events](./connect-external-events.md) workflow: the webhook serves as a wake signal (`wake_hint`). The agent resumes, independently verifies external state, and decides its next actions. Note that changedetection.io 0.70+ also introduces a native MCP server interface for tool-plane integration, which is outside the scope of this guide.

## Prerequisites

- A disposable Linux VM with Docker and the changedetection.io image preloaded.
- Before isolating the VM, prepare a local model that runs offline and configure a dedicated Holon test agent to use it. Do not put real credentials in the VM.
- Holon 0.59.0 or higher (with external callback ingress `POST /api/callbacks/wake/:token`; `holon agent trigger` is available from v0.64.0, while `holon agent reset-callback` remains available for compatibility).
- changedetection.io 0.70.3 (verified in November 2026).

## Step 1: Deploy changedetection.io

**Isolate the VM from all external networks before running any commands below and keep it isolated throughout the test.** Run Holon and the test page in the same VM. Host networking lets the container reach both over loopback, but Docker ignores `-p` in this mode. The unauthenticated UI on port 5000 may be reachable on other VM interfaces.

**Isolated local test only, never production.** This example relaxes SSRF protection so the watch can reach the loopback test page. Only after confirming isolation, set `ISOLATED_TEST_ONLY` to `true` in the same Bash session. Otherwise the command will not start the container.

```bash
[[ ${ISOLATED_TEST_ONLY:?Confirm VM isolation first} == true ]] &&
  docker run -d --name changedetection \
    --network host \
    -e "ALLOW_IANA_RESTRICTED_ADDRESSES=$ISOLATED_TEST_ONLY" \
    -v "$PWD/cdet-data:/datastore" \
    dgtlmoon/changedetection.io:0.70.3
```

Two critical operational details verified in testing:

- **The container volume mount point must be `/datastore`, not `/data`**. In the 0.70.3 image, all watch definitions and snapshots live in `/datastore` (each watch under a `<uuid>/watch.json` directory, plus a global `changedetection.json`). Mounting to `/data` produces no warning or error, but all configurations are silently lost upon container restart.
- Enabling `ALLOW_IANA_RESTRICTED_ADDRESSES` relaxes changedetection.io's SSRF protection (GHSA-rph4-96w6-q594) for private IP ranges as well as loopback. Keep the default protection against internal port scanning in production.

Once started, open `http://127.0.0.1:5000` inside the VM to access the web UI. Authentication is disabled by default (passwords can be configured via environment variables), and all management actions can also be driven via the REST API (`/api/v1/...` after generating an API key in Settings).

## Step 2: Prepare a target watch

This walkthrough demonstrates change detection using a local static HTTP server. In production, this can be any accessible endpoint: documentation pages, release notes, pricing matrices, or issue lists.

```bash
mkdir -p /srv/watch-target
printf '<html><body><h1>status page v1</h1></body></html>\n' > /srv/watch-target/page.html
python3 -m http.server 8088 --directory /srv/watch-target --bind 127.0.0.1 &
```

In the changedetection.io web UI, click **Add a watch**, enter `http://127.0.0.1:8088/page.html`, and save. It immediately fetches an initial snapshot as the baseline. The default check interval is 3 hours; for testing, trigger an immediate recheck via **Check now** in the watch list or via `POST /checknow?uuid=<watch-uuid>`.

## Step 3: Obtain the Holon callback capability

Holon provisions each agent's default external callback URL on demand. Fetch or create it with `holon agent trigger url` (or use `holon agent trigger rotate`—or the compatibility command `holon agent reset-callback`—when replacing an existing token for an isolated test):

```bash
(
  callback_file=$(mktemp) || exit 1
  trap 'rm -f -- "$callback_file"' EXIT
  holon agent trigger url --agent '<agent-id>' > "$callback_file" || exit 1
  jq -r '.delivery_mode' "$callback_file" || exit 1  # Expected: wake_hint
  printf 'Private file: %s\n' "$callback_file"
  read -r -p 'Press Enter after Step 4 to delete the file. '
)
```

The callback URL is a capability secret: anyone with the URL can wake the agent. While the prompt waits, open the private file in a local viewer and copy `trigger_url` (`<wake-url>`) only into changedetection.io in Step 4. Do not print it to the terminal or logs. Close the viewer and press Enter to delete the file.

Inside the agent, register an external wait before pausing (this is an agent tool call, not an HTTP setting):

```json
{"wake": "external", "resource": "cdet:watch:<watch-uuid>", "reason": "Check latest content after page change", "delivery": "silent"}
```

## Step 4: Configure webhook notifications on the watch

Edit the watch and configure the **Notifications** section:

| Field | Value | Notes |
|---|---|---|
| Notification URL | `json://127.0.0.1:7878/api/callbacks/wake/<token>` | Apprise JSON channel: replace `http://` with `json://` from `<wake-url>`. Apprise sends an HTTP POST with a JSON payload |
| Notification Title | `changedetection: {{watch_title}} changed` | Variables are rendered by Apprise |
| Notification Body | `watch {{watch_url}} detected a change; event id {{watch_uuid}}` | Sent inside the JSON payload |
| Notification Format | `text` | **Must be strictly lowercase**; entering `Text` causes Apprise to fail with `Invalid notification format: "Text"`, silently aborting delivery |

Valid notification formats are `text`, `html`, `htmlcolor`, `markdown`, and `System default` (which defaults to `htmlcolor`). The `json://` channel dispatches a JSON body structured like:

```json
{"version": "1.0", "title": "...", "message": "...", "attachments": [], "type": "info"}
```

## Step 5: End-to-end verification

1. Update the target page content (v1 → v2) and click **Check now**.
2. The changedetection.io container log should show `Change detected in UUID <uuid>` (typically <1s latency in local tests), followed by `Notifying 1 service(s)`. The `JSON POST URL` entry may contain the full secret; do not share unredacted logs.
3. The agent is resumed: running `holon tail --agent <agent-id> --include-progress` displays the new turn and "external wake arrived" status. The agent inspects the target page, confirms the new content, and delivers its conclusion.

Negative test results verified on changedetection.io 0.70.3 × Holon 0.59.0 (November 10–19, 2026):

| Case | Behavior |
|---|---|
| Invalid callback token | Holon returns HTTP 403 with `{"code":"forbidden","error":"invalid callback token","ok":false}`; agent is not awakened |
| Target returns 404 | Not treated as a diff; no notification is triggered (`checksum ... the same, nothing todo`), avoiding false alarms |
| Notification endpoint timeout | Apprise logs `Connection error ... Read timed out`; watch status reflects the failed dispatch |
| Notification endpoint unreachable (`connection refused`) | Fails in a single attempt with no automatic retry (only 1 delivery observed over a 150s window); `last_notification_error` is set immediately and this change notification is dropped (verified 2026-11-19) |
| Notification endpoint returns non-2xx (`HTTP 500`) | Also single-attempt with no retry (mock endpoint received only 1 POST); failure is recorded in watch status (`Notification error detected, goto notification log.`) and this change notification is dropped (verified 2026-11-19) |

## Delivery semantics: at-most-once, no deduplication, no retry

End-to-end latency observed on changedetection.io 0.70.3 × Holon 0.59.0 (November 18–19, 2026):

| Stage | Observed latency |
|---|---|
| Change detected → notification POST | <30ms |
| Notification POST → Holon admission | ~26ms |
| Admission → agent resumes | 44–125s (Holon scheduler cadence, not an SLA) |

These delivery characteristics dictate how the consumer should be designed:

- **At-most-once, no retry**: Apprise attempts each dispatch once for both unreachable endpoints and non-2xx responses. Failures are recorded immediately on the watch and the change notification is dropped until the next detected change.
- **No sender-side deduplication**: Consecutive changes on the same watch emit separate notifications without batching; on the Holon side, closely spaced wake hints are coalesced so one resumed turn can cover multiple notifications.
- **Idempotent consumer**: On wake, the agent should read the target page's current content and reconcile idempotently (by content hash or its own version tracking), rather than assuming one wake per notification.

In practice, a webhook wake is a best-effort signal—well suited for "come check what changed" workflows, not audit or billing pipelines requiring guaranteed per-event delivery. This workflow naturally tolerates missed intermediate notifications because the awakened agent reads the latest page state directly.

## Known issue: intermittent wake callback response delay

In earlier testing (2026-11-10, Holon 0.59.0), `POST /api/callbacks/wake/:token` intermittently stalled before returning an HTTP response to valid tokens (senders with 4s/30s timeouts received no ack while delivery still succeeded and wake latency could reach minutes). See the historical report [holon-run/holon#4016](https://github.com/holon-run/holon/issues/4016) (closed on 2026-11-19 as `not_planned` and grouped as an instance of [holon-run/holon#4043](https://github.com/holon-run/holon/issues/4043) without a separate fix claim).

During retesting on the same Holon 0.59.0 build (2026-11-18), Holon admission accepted the POST in ~26ms without hanging, and end-to-end latency was dominated by the scheduler cadence noted above. If intermittent client timeouts still occur in your environment:

- changedetection.io (Apprise defaults to a 4s timeout) may log a dispatch as failed even when the wake delivery succeeds—do not reconfigure or cycle URLs based on that error alone.
- To reduce log noise, append timeout parameters supported by Apprise to the notification URL.
- Always verify delivery through `holon tail` and agent execution status rather than HTTP client status codes.

## Troubleshooting

| Symptom | Cause and remedy |
|---|---|
| Watches disappear after container restart | Volume mounted to `/data`; change mount to `/datastore` |
| Adding watch returns HTTP 400 in API automation | Form requires CSRF token: GET the page first to capture `csrf_token` and session cookie before sending the POST |
| Target URL rejected or unreachable | In the isolated test VM only, check the loopback opt-in in Step 1. Never relax SSRF protection in production |
| Notification reports `Invalid notification format: "Text"` | Format parameter must be lowercase (e.g., `text`, `html`, `markdown`) |
| Notification logs `Read timed out` but agent resumes | Known behavior in Holon #4016; see Known Issue above |
| Agent does not resume | Ensure agent registered `WaitFor(wake=external)` and is not stopped. Stopping an agent automatically revokes all its external triggers |
| Notification fails once and does not retry | Expected behavior: Apprise delivers once with no retry, records the error in watch status, and fires again only on the next change (see Delivery Semantics) |

## Cleanup

After verification: remove the watch and container (`docker rm -f changedetection` and volume directories), and terminate test server processes. Revoke the test callback explicitly with `holon agent trigger revoke --agent <agent-id>` (or stop the agent, which revokes its triggers), and confirm the private file from Step 3 was deleted.
