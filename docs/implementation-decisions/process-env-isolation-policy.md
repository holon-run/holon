# Process Environment Isolation Policy

Decision:

- `ProcessRequest` carries an explicit `ProcessEnvPolicy` instead of every
  caller pre-computing a full environment
- three modes: `Inherit` (legacy default), `Exclusive` (only `req.env`), and
  `InheritStripped` (host env minus listed keys)
- the policy runs before `req.env` is overlaid, so explicit entries always win
- ACP harness spawns use `Exclusive` so the harness allowlist plus profile
  overrides are the entire child environment; `ExecCommand` uses
  `InheritStripped` with all host `HOLON_*` keys removed before the current
  agent/turn values are injected; the daemon launch path strips single-turn
  variables (`HOLON_AGENT_HOME`, `HOLON_RUNTIME`, `HOLON_CALLER_*`,
  `HOLON_EXTERNAL_TRIGGER_*`) while keeping `HOLON_CONTROL_TOKEN`,
  `HOLON_CONTROL_AUTH_MODE`, and an explicit `HOLON_AGENT_ID`

Reason:

- a long-lived `holon serve` inherits stale `HOLON_*` variables from the
  environment it was started in, and the previous inherit-then-overlay spawn
  model passed them to every child process (#4937)
- an explicit per-request policy keeps the decision at the spawn site instead
  of relying on each caller to enumerate and scrub the host environment

Preserved boundary:

- `Inherit` remains the default so existing `ProcessRequest` constructors keep
  their behavior; only callers that opt into isolation change
- on Windows, `Exclusive` spawns amend the cleared environment with base
  system variables (`SYSTEMROOT`, `WINDIR`, `COMSPEC`, `PATHEXT`,
  `USERPROFILE`, `LOCALAPPDATA`, `APPDATA`) that child startup paths require
- the Unix PTY backend still writes its own `HOLON_PROCESS_GROUP=1` marker
  after the policy runs; it is an observation flag, not request env
