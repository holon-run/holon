# Process Environment Isolation Policy

Decision:

- `ProcessRequest` carries an explicit `ProcessEnvPolicy` instead of every
  caller pre-computing a full environment
- three modes: `Inherit` (legacy default), `Exclusive` (only `req.env`), and
  `InheritStripped` (host env minus listed keys)
- the policy runs before `req.env` is overlaid, so explicit entries always win
- ACP harness spawns use `Exclusive` so the harness allowlist plus profile
  overrides (with any stray or profile-forged `HOLON_*` keys stripped) and the
  runtime-injected non-sensitive identity/deployment variables (#5267) are the
  entire child environment; `ExecCommand` uses `InheritStripped` with all host
  `HOLON_*` keys removed before the current agent/turn values are injected; the
  daemon launch path strips single-turn variables (`HOLON_AGENT_HOME`,
  `HOLON_RUNTIME`, `HOLON_CALLER_*`, `HOLON_EXTERNAL_TRIGGER_*`) while keeping
  `HOLON_CONTROL_TOKEN`, `HOLON_CONTROL_AUTH_MODE`, and an explicit
  `HOLON_AGENT_ID`
- command tasks re-inject the runtime's effective deployment keys
  (`HOLON_HOME`, `HOLON_SOCKET_PATH`, `HOLON_HTTP_ADDR`) after stripping:
  they describe where this runtime stores state and listens, so a nested
  `holon` CLI targets this runtime instead of falling back to a default
  home and silently acting on another instance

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
  `USERPROFILE`, `LOCALAPPDATA`, `APPDATA`, `PATH`) that child startup paths
  require; `PATH` is included because Windows commonly spells it `Path`,
  which case-sensitive allowlist matching drops
- `HOLON_*` stripping matches Windows environment names
  case-insensitively (a case-variant spelling of a control key is stripped
  there too) and scans via `vars_os()` so a non-UTF-8 environment value
  cannot panic the scan; Unix keeps exact-case matching
- ACP harness launches strip all host and profile `HOLON_*` variables before
  injecting only the current agent's scoped non-sensitive identity and
  deployment keys (`HOLON_RUNTIME=1`, non-empty `HOLON_HOME` /
  `HOLON_SOCKET_PATH` / `HOLON_HTTP_ADDR`, `HOLON_AGENT_ID`, `HOLON_AGENT_HOME`,
  `HOLON_CALLER_AGENT_ID`, `HOLON_CALLER_AUTHORITY_CLASS` from effective
  authority, and an already-active `HOLON_EXTERNAL_TRIGGER_URL` capability) per
  #5267; control-plane secrets (`HOLON_CONTROL_TOKEN`,
  `HOLON_CONTROL_AUTH_MODE`), trigger metadata
  (`HOLON_EXTERNAL_TRIGGER_{SCOPE,DELIVERY_MODE}`), and per-turn
  `HOLON_CALLER_SOURCE_*` keys remain strictly excluded
- the harness allowlist stays the single source of truth for harness
  networking; variables that previously leaked in only through full
  inheritance (lowercase `http_proxy`/`https_proxy`/`all_proxy`,
  `NODE_EXTRA_CA_CERTS`) are now genuinely absent and must be allowlisted
  by profile config or a tracked follow-up if corporate-proxy deployments
  need them
- the Unix PTY backend still writes its own `HOLON_PROCESS_GROUP=1` marker
  after the policy runs; it is an observation flag, not request env
