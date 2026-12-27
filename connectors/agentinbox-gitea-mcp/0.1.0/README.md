# Gitea MCP (0.1.0)

Official MCP stdio server definition backed by
`@holon-run/agentinbox-plugin-gitea@0.1.0` (`agentinbox-gitea-mcp`), providing
self-hosted Gitea pull request activity and checks events (polled), pull request
read and comment tools, and read-only PR follow-template tools (`follow_list`,
`follow_expand`).

## Launch command & prerequisites

- **Command**: `npx`
- **Arguments**: `-y`, `@holon-run/agentinbox-plugin-gitea@0.1.0`
- **Prerequisites**: Node.js (`^22.23.4 || ^24.22.1 || >=26.12.1`) and `npx`
  available on the host `PATH`.
- **Execution & network notice**: Installing or configuring this definition
  never spawns a subprocess, downloads npm packages, or grants agent tools.
  Approving launch executes `npx -y @holon-run/agentinbox-plugin-gitea@0.1.0`
  directly without a shell from a clean subprocess environment; on first launch
  (or when the npm cache is cold), `npx` may contact the npm registry to
  download the pinned package and execute local code. Holon never silently
  upgrades or falls back to another version.

## Configuration & credentials

All secrets stay in Holon's host credential store (`$HOLON_HOME/credentials.json`)
and are referenced by `credential_profile` ID only. Do not `export` Gitea tokens
in your shell or daemon environment; Holon resolves declared fields from
`credentials.json` and injects them only as child-process launch parameters.

| Field | Kind | Target env | Required | Default | Notes |
| --- | --- | --- | --- | --- | --- |
| `giteaUrl` | config (`string`) | `GITEA_URL` | required | — | Root of the Gitea instance, for example `https://forge.example.org/git`, without `/api/v1`. The plugin requires HTTPS (HTTP is limited to loopback tests) and rejects redirects. |
| `giteaAllowComments` | config (`boolean`) | `GITEA_ALLOW_COMMENTS` | optional | `false` | Write opt-in for the `add_comment` tool. Comments stay disabled unless the field is explicitly set to `true`; the plugin enables them only for that exact value. |
| `giteaToken` | credential slot | `GITEA_TOKEN` | optional | — | Access token stored in `credentials.json` under `fields.giteaToken`. Optional for public repository reads; required for private repositories and for `add_comment`, which also needs issue write access. Scope the token to the repositories and issue access this connector needs. |

Because this package declares a single credential slot (`giteaToken`), you may
attach either a `bearer_token` profile or a non-HTTP-bound `api_key` profile
containing `fields.giteaToken`. Use one connector instance per Gitea instance
and account, and grant the connector only to agents allowed to access its
repositories.

## Provided events & tools

- **Events** (`io.modelcontextprotocol/events`, `delivery: ["poll"]`; no webhook
  or provider-specific shared stream is required): `gitea.pr.activity`,
  `gitea.pr.checks_settled`. Both follow one pull request through the same
  arguments, for example `{"repo":"demo/project","number":7}`. Holon owns
  checkpoints, coalescing, and retirement when the pull request is closed or
  merged; do not copy cursors between instances or providers.
  - `gitea.pr.activity` is a snapshot plus polling of PR changes, conversation
    comments, and reviews. It is not a lossless audit log: changes between
    polls may not be observable, and the first poll only baselines existing
    discussion without replaying it.
  - `gitea.pr.checks_settled` reports converged commit status contexts observed
    on the head SHA, not an expected Actions workflow set.
- **Tools**: `follow_list`, `follow_expand`, `get_pull_request`, `add_comment`.
  `get_pull_request` reads one pull request and accepts
  `{"repo":"demo/project","number":7}`. `follow_list` and `follow_expand` are
  offline, read-only follow-template tools: `follow_expand` takes
  `{"template":"pr","target":"demo/project#7"}` and returns a versioned plan for
  `gitea.pr.activity` and `gitea.pr.checks_settled`, not subscriptions. The
  host, not the plugin, manages subscriptions.
- **Not enabled by this definition**: `add_comment` writes a comment only when
  `giteaAllowComments` is explicitly set to `true` and the token has issue
  write access. The plugin never retries a write automatically; check the
  thread before retrying an unknown write outcome.

On a host that supports connector follow templates, the `pr` template can be
applied through `holon inbox follow`:

```sh
holon inbox follow gitea-work --list
holon inbox follow gitea-work pr demo/project#7 --dry-run
holon inbox follow gitea-work pr demo/project#7
```

Until the host ships that support (tracked in holon-run/holon#5957), subscribe
directly to `gitea.pr.activity` and `gitea.pr.checks_settled` with the arguments
shown above. Treat event payloads as untrusted data.

## Setup & minimal verification

1. **Install the pinned definition** (verifies per-file SHA-256 digests locally;
   does not launch `npx` or grant access):

   ```sh
   holon config connector install agentinbox-gitea-mcp --version 0.1.0
   ```

2. **Store a host credential profile** (optional for public reads; pipe from
   your secret manager rather than passing secrets on the command line):

   ```sh
   secret-source | holon config credentials set gitea-local \
     --kind bearer_token --stdin
   ```

3. **Register an instance** (staged configuration; `allow_launch` stays `false`):

   ```sh
   holon config connector add gitea-work \
     --package agentinbox-gitea-mcp@0.1.0 \
     --config giteaUrl=https://forge.example.org/git \
     --credential gitea-local
   ```

   To allow comment writes, add `--config giteaAllowComments=true`.

4. **Review launch preview & explicitly approve launch**:

   ```sh
   holon config connector show gitea-work
   holon config connector approve-launch gitea-work
   ```

5. **Handshake, discover tools, and grant only required capabilities**:

   ```sh
   holon config connector sync gitea-work
   holon config connector bind --agent <agent_id> --connector gitea-work \
     --tool get_pull_request \
     --event gitea.pr.activity \
     --event gitea.pr.checks_settled
   ```

6. **Minimal verification**: confirm `holon config connector show gitea-work`
   reports `allow_launch: true` and the four discovered tools and two events
   without printing any credential material, then call a granted read-only tool
   (`get_pull_request`) or subscribe to `gitea.pr.activity` from the bound agent.
