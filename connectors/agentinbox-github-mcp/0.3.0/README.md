# GitHub MCP (0.3.0)

Official MCP stdio server definition backed by
`@holon-run/agentinbox-plugin-github@0.3.0` (`agentinbox-github-mcp`), providing
GitHub repository/PR/CI event planes (with Holon contract v1 replayable
cursor-replay metadata and deterministic canonical cursors), PR/issue reply
tools, and read-only PR follow-template tools (`follow_list`,
`follow_expand`).

## Launch command & prerequisites

- **Command**: `npx`
- **Arguments**: `-y`, `@holon-run/agentinbox-plugin-github@0.3.0`
- **Prerequisites**: Node.js (`^22.23.4 || ^24.22.1 || >=26.12.1`) and `npx`
  available on the host `PATH`.
- **Execution & network notice**: Installing or configuring this definition
  never spawns a subprocess, downloads npm packages, or grants agent tools.
  Approving launch executes `npx -y @holon-run/agentinbox-plugin-github@0.3.0`
  directly without a shell from a clean subprocess environment; on first launch
  (or when the npm cache is cold), `npx` may contact the npm registry to
  download the pinned package and execute local code. Holon never silently
  upgrades or falls back to another version.

## Configuration & credentials

All secrets stay in Holon's host credential store (`$HOLON_HOME/credentials.json`)
and are referenced by `credential_profile` ID only. Do not `export` business
credentials in your shell or daemon environment; Holon resolves declared fields
from `credentials.json` and injects them only as child-process launch parameters.

| Field | Kind | Target env | Required | Default | Notes |
| --- | --- | --- | --- | --- | --- |
| `githubApiUrl` | config (`string`) | `GITHUB_API_URL` | optional | `https://api.github.com` | Override for GitHub Enterprise Server or isolated test upstreams. |
| `githubToken` | credential slot | `GITHUB_TOKEN` | optional | — | Optional for public repository reads; required for private repos and write/reply tools. |

Because this package declares a single credential slot (`githubToken`), you may
attach either a `bearer_token` profile or a non-HTTP-bound `api_key` profile
containing `fields.githubToken`.

## Provided events & tools

- **Events** (`io.modelcontextprotocol/events`, `poll` delivery, replayable
  `cursor_replay` metadata with deterministic canonical cursors and
  saturated-window `RepoEventsGap` diagnostics on `github.repo.events`):
  `github.repo.events`, `github.pr.activity`, `github.pr.checks_settled`,
  `github.repo.ci_runs`.
- **Tools**: `get_pull_request`, `add_comment`, `reply_to_review_comment`,
  `update_issue_state`, `merge_pull_request`, `follow_list`, `follow_expand`.
  `follow_list` and `follow_expand` are read-only, offline follow-template
  tools added in `0.3.0`: `follow_expand` takes
  `{"template":"pr","target":"owner/repo#42"}` and returns a structured plan
  for `github.pr.activity` and `github.pr.checks_settled`. The host, not the
  plugin, manages subscriptions; event names, cursor formats, and existing
  subscriptions are unchanged from `0.2.0`.
- **Not enabled by this definition**: the plugin ships an optional Streamable
  HTTP proxy for GitHub's official remote MCP server
  (`https://api.githubcopilot.com/mcp/`, configured through
  `GITHUB_REMOTE_MCP_*` variables) that is default-off. This definition does
  not declare or enable it, so the proxy stays off unless it is explicitly
  enabled outside this definition.

## Setup & minimal verification

1. **Install the pinned definition** (verifies per-file SHA-256 digests locally;
   does not launch `npx` or grant access):

   ```sh
   holon config connector install agentinbox-github-mcp --version 0.3.0
   ```

2. **Store a host credential profile** (optional for public reads; pipe from
   your secret manager rather than passing secrets on the command line):

   ```sh
   secret-source | holon config credentials set github-local \
     --kind bearer_token --stdin
   ```

3. **Register an instance** (staged configuration; `allow_launch` stays `false`):

   ```sh
   holon config connector add github-work \
     --package agentinbox-github-mcp@0.3.0 \
     --credential github-local
   ```

   For GitHub Enterprise, add `--config githubApiUrl=https://github.example.com/api/v3`.

4. **Review launch preview & explicitly approve launch**:

   ```sh
   holon config connector show github-work
   holon config connector approve-launch github-work
   ```

5. **Handshake, discover tools, and grant only required capabilities**:

   ```sh
   holon config connector sync github-work
   holon config connector bind --agent <agent_id> --connector github-work \
     --tool get_pull_request \
     --event github.pr.activity \
     --event github.pr.checks_settled
   ```

6. **Minimal verification**: confirm `holon config connector show github-work`
   reports `allow_launch: true` and discovered tools/events without printing any
   credential material, then call a granted read-only tool (`get_pull_request`)
   or subscribe to `github.pr.activity` from the bound agent.
