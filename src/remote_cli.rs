//! Remote profile command matrix, pre-flight argument/path/provenance validation,
//! and server-capability compatibility checks (#5820).

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use clap::error::ErrorKind;
use holon_runtime::{
    client::{profile_auth::is_terminal_auth_error, LocalClient, LocalHttpError},
    config::LOCAL_PROFILE_NAME,
    types::{
        AgentInvocationContext, HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV, HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV, HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
    },
};

use crate::cli::{
    AgentAcpModelCommands, AgentCommands, AgentModelCommands, AgentTimezoneCommands,
    AgentTriggerCommands, Commands, ConfigCommands, ConfigConnectorCommands,
    ConfigCredentialCommands, ConfigModelCommands, ConfigModelProviderCommands,
    ConfigProviderCommands, ConnectorCommands, DaemonCommands, DeadLetterCommands, DebugCommands,
    EventsCommands, InboxCommands, MemoryCommands, QueueCommands, SkillsCommands, TaskCommands,
    TemplateCommands, TimerCommands, WorkItemCommands, WorkspaceCommands, WorktreeCommands,
};

/// Earliest published release tag verified in git history to include #5828
/// (PR #5830: control-plane enqueue provenance metadata & rendering).
pub const CONTROL_ENQUEUE_PROVENANCE_MIN_BETA_DATE: u32 = 20261224;
pub const CONTROL_ENQUEUE_PROVENANCE_BASELINE_LABEL: &str = "v0.64.0-beta.20261224";

/// How a top-level leaf path behaves when `--profile <remote>` is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteLeafPolicy {
    /// Static local output (`docs`, `commands`, `config schema`); stays local without networking.
    StaticLocal,
    /// Profile management or session/TUI lifecycle owned by #5817.
    ProfileManaged,
    /// Backed by an existing daemon HTTP/Control API route.
    RemoteSupported,
    /// Supports remote execution for online branches, while specific flags/modes are local-only.
    RemoteConditional,
    /// Local-only command with no equivalent remote daemon interface; rejected before side effects.
    LocalOnly,
}

/// Exhaustive classification for every reachable leaf command in `tests/snapshots/cli_command_tree.json`.
///
/// Returning `None` marks an unclassified leaf; unit tests assert every leaf in the CLI command
/// tree snapshot has an explicit policy so newly added commands never inherit remote behavior
/// silently.
pub fn classify_leaf_remote_policy(path: &[&str]) -> Option<RemoteLeafPolicy> {
    use RemoteLeafPolicy::{
        LocalOnly, ProfileManaged, RemoteConditional, RemoteSupported, StaticLocal,
    };
    let [head, tail @ ..] = path else {
        return None;
    };
    Some(match (*head, tail) {
        // Purely static outputs stay local and never touch the network.
        ("docs" | "commands", []) | ("config", ["schema"]) => StaticLocal,

        // Profile management, session identity/logout, and TUI connection are owned by #5817.
        ("profile", ["add" | "list" | "show" | "check" | "remove" | "pair"])
        | ("login" | "whoami" | "logout" | "tui", []) => ProfileManaged,

        // Local-only process/DB/file/script entry points.
        ("context" | "serve" | "onboard" | "run" | "solve", [])
        | ("memory-index", ["rebuild"])
        | ("models-dev", ["audit" | "coverage" | "refresh" | "validate"]) => LocalOnly,

        // Core agent read, control, stream, messaging, and prompt commands.
        ("prompt" | "tail" | "transcript" | "control", []) => RemoteSupported,
        ("events", ["stream"]) => RemoteSupported,
        ("events", ["tail"]) => RemoteConditional, // `--offline` is local-only
        ("debug", ["prompt"]) => RemoteConditional, // `--offline` is local-only

        // Agent plane: daemon HTTP/Control APIs with explicit remote targets.
        (
            "agent",
            ["abort" | "create" | "delete" | "deletion-repair" | "deletions" | "enqueue" | "get"
            | "invocation" | "invoke" | "list" | "promote" | "rename" | "repair" | "reset-callback"
            | "send" | "start" | "status" | "stop" | "tree"],
        )
        | ("agent", ["acp-model", "clear" | "get" | "refresh" | "set"])
        | ("agent", ["model", "clear" | "get" | "set"])
        | ("agent", ["timezone", "clear" | "get" | "set"])
        | ("agent", ["trigger", "revoke" | "rotate" | "status" | "url"]) => RemoteSupported,

        // Queue, Task, WorkItem, Timer planes.
        ("queue", ["discard" | "dispositions" | "inject" | "inspect" | "messages" | "promote"])
        | ("queue", ["dead-letter", "ack"]) => RemoteSupported,
        ("task", ["input" | "list" | "status" | "stop"]) => RemoteSupported,
        ("task", ["run"]) => RemoteConditional, // relative `--workdir` rejected on remote
        ("work-item", ["complete" | "create" | "get" | "list" | "pick" | "update"]) => {
            RemoteSupported
        }
        ("timer", ["cancel" | "create" | "edit" | "get" | "list" | "pause" | "resume"]) => {
            RemoteSupported
        }

        // Inbox & Connector runtime planes.
        (
            "inbox",
            ["ack" | "context" | "follow" | "follow-pr" | "lookup" | "read" | "status" | "subscribe"],
        )
        | ("inbox", ["sub", "add" | "doctor" | "list" | "remove" | "status"])
        | ("inbox", ["webhook", "list" | "revoke" | "rotate" | "url"]) => RemoteSupported,
        ("connector", ["call" | "list" | "restart-sessions" | "sessions" | "tools"])
        | ("connector", ["session", "kill"]) => RemoteSupported,

        // Memory (online search/get; index rebuild is local-only above).
        ("memory", ["get" | "search"]) => RemoteSupported,

        // Skills & Templates.
        (
            "skills",
            ["catalog" | "check" | "disable" | "enable" | "list" | "reconcile" | "refresh"
            | "remove" | "uninstall" | "update"],
        ) => RemoteSupported,
        ("skills", ["add" | "install"]) => RemoteConditional, // relative paths rejected on remote
        ("template", ["catalog" | "show"]) => RemoteSupported,

        // Workspace & Worktrees (relative daemon paths rejected on remote).
        ("workspace", ["detach" | "exit" | "list" | "reconcile" | "status"])
        | ("workspace", ["worktree", "list"]) => RemoteSupported,
        ("workspace", ["attach" | "repair" | "switch"])
        | ("workspace", ["worktree", "create" | "remove"]) => RemoteConditional,

        // Daemon: status/stop/quarantine --retry are online; lifecycle/logs/startup-validation are local-only.
        ("daemon", ["status" | "stop"]) => RemoteSupported,
        ("daemon", ["quarantine"]) => RemoteConditional, // bare report is local-only; `--retry` is remote
        ("daemon", ["logs" | "prepare-update" | "restart" | "start" | "validate-startup"]) => {
            LocalOnly
        }

        // Debug: online performance/trace/prompt are remote; runtime-db/latency/scheduler-* are local-only.
        ("debug", ["performance" | "trace"]) => RemoteSupported,
        (
            "debug",
            ["latency"
            | "scheduler-fixture"
            | "scheduler-recovery"
            | "scheduler-recovery-fixture"
            | "scheduler-restart-fixture"],
        )
        | (
            "debug",
            ["runtime-db", "agent-relations"
            | "audit"
            | "compact"
            | "conversation-input-assignment-rollback"
            | "retention"
            | "turn-settlement"
            | "wait-final-brief-publication"
            | "work-item-source-revision"],
        ) => LocalOnly,

        // Config: connector, models/model-providers read, migrate-model-routes, online config/provider/credential mutations.
        (
            "config",
            ["connector", "add" | "approve-launch" | "bind" | "catalog" | "disable" | "enable" | "export"
            | "install" | "installed" | "list" | "normalize" | "remove" | "rollback" | "show"
            | "sync" | "unbind" | "uninstall" | "upgrade"],
        ) => RemoteSupported,
        ("config", ["connector", "import"]) => RemoteConditional, // relative `--file` rejected on remote
        ("config", ["models", "list"])
        | ("config", ["model-providers", "list"])
        | ("config", ["migrate-model-routes" | "set" | "unset"])
        | ("config", ["providers", "get" | "list" | "remove" | "set"])
        | ("config", ["providers", "headers", "set" | "unset"]) => RemoteSupported,
        ("config", ["credentials", "list" | "remove" | "set"]) => RemoteConditional, // `--offline`/`--package` rejected on remote
        ("config", ["credentials", "import"])
        | (
            "config",
            ["credentials", "oauth", "complete" | "login" | "logout" | "refresh" | "start"],
        )
        | ("config", ["doctor" | "get" | "list" | "web-providers"])
        | ("config", ["models", "refresh"])
        | ("config", ["providers", "doctor"]) => LocalOnly,

        _ => return None,
    })
}

/// Execution mode for a parsed CLI invocation given `--profile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteExecutionDisposition {
    /// Local profile (`--profile` omitted or `local`).
    Local,
    /// Pure static output that stays local without touching profiles or network.
    StaticLocal,
    /// Explicit remote profile name to execute against.
    Remote(String),
}

/// Whether `profile` refers to a remote (non-`local`) profile.
pub fn remote_profile_name(profile: Option<&str>) -> Option<&str> {
    profile.filter(|name| !name.eq_ignore_ascii_case(LOCAL_PROFILE_NAME))
}

/// Construct a clap usage/validation error (exits with status code 2, empty stdout, message on stderr).
pub fn usage_error(kind: ErrorKind, message: impl Into<String>) -> anyhow::Error {
    clap::Error::raw(kind, format!("{}\n", message.into())).into()
}

/// Strictly validate ambient `HOLON_CALLER_*` environment variables for remote calls.
/// Returns `Ok(None)` when no caller env vars are set, `Ok(Some(ctx))` when complete and valid,
/// or an exit-2 usage error on malformed/incomplete caller context.
pub fn validate_remote_caller_context_from_env() -> Result<Option<AgentInvocationContext>> {
    use holon_runtime::types::ids::validate_agent_id_format;

    for name in [
        HOLON_CALLER_AGENT_ID_ENV,
        HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV,
        HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV,
    ] {
        if let Some(raw) = std::env::var_os(name) {
            let value = raw
                .to_str()
                .filter(|value| {
                    !value.is_empty()
                        && *value == value.trim()
                        && !value.chars().any(char::is_control)
                })
                .ok_or_else(|| {
                    usage_error(
                        ErrorKind::InvalidValue,
                        format!("invalid control caller context: {name}"),
                    )
                })?;
            if name == HOLON_CALLER_AGENT_ID_ENV {
                validate_agent_id_format(value).map_err(|_| {
                    usage_error(
                        ErrorKind::InvalidValue,
                        format!("invalid control caller context: {name}"),
                    )
                })?;
            }
        }
    }

    let context = AgentInvocationContext::from_env().map_err(|_| {
        usage_error(
            ErrorKind::InvalidValue,
            format!(
                "invalid control caller context: check {HOLON_CALLER_AGENT_ID_ENV} \
                 and {HOLON_CALLER_AUTHORITY_CLASS_ENV}"
            ),
        )
    })?;
    if let Some(ref ctx) = context {
        if ctx.inherited_authority_class.is_none() {
            return Err(usage_error(
                ErrorKind::InvalidValue,
                format!(
                    "agent invocation context is missing {HOLON_CALLER_AUTHORITY_CLASS_ENV}; \
                     refusing to fall back to operator authority"
                ),
            ));
        }
    }
    Ok(context)
}

/// Strip node-local source bindings (turn, task, work item, activation) when forwarding
/// declared caller context to a remote daemon. Preserves `caller_agent_id` (tracing) and
/// `inherited_authority_class` (authority cap).
pub fn sanitize_remote_invocation_context(
    ctx: Option<AgentInvocationContext>,
) -> Option<AgentInvocationContext> {
    ctx.map(|context| AgentInvocationContext {
        caller_agent_id: context.caller_agent_id,
        source_task_id: None,
        source_turn_id: None,
        source_work_item_id: None,
        source_activation_id: None,
        inherited_authority_class: context.inherited_authority_class,
    })
}

/// Validate a remote command BEFORE reading local secrets, opening local files/DB, or making
/// network requests. Returns `RemoteExecutionDisposition` so callers know whether to keep static
/// output local or build a remote profile client.
pub fn validate_remote_command(
    profile_name: &str,
    command: &Commands,
    _caller_context: Option<&AgentInvocationContext>,
) -> Result<RemoteExecutionDisposition> {
    match command {
        Commands::Docs { .. }
        | Commands::Commands
        | Commands::Config {
            command: ConfigCommands::Schema,
        } => return Ok(RemoteExecutionDisposition::StaticLocal),
        Commands::Profile { .. }
        | Commands::Login { .. }
        | Commands::Whoami
        | Commands::Logout
        | Commands::Tui { .. } => {
            return Ok(RemoteExecutionDisposition::Remote(profile_name.to_string()));
        }
        _ => {}
    }

    reject_local_only_branch(profile_name, command)?;
    validate_remote_targets_and_inputs(profile_name, command)?;

    Ok(RemoteExecutionDisposition::Remote(profile_name.to_string()))
}

fn reject_local_only(
    profile_name: &str,
    command_label: &str,
    reason: &str,
    hint: &str,
) -> Result<()> {
    Err(usage_error(
        ErrorKind::InvalidValue,
        format!(
            "remote profile `{profile_name}` does not support `{command_label}`: {reason}. {hint}"
        ),
    ))
}

fn reject_local_only_branch(profile_name: &str, command: &Commands) -> Result<()> {
    match command {
        Commands::Context => reject_local_only(
            profile_name,
            "holon context",
            "inspects local process HOLON_CALLER_* environment variables only",
            "Omit `--profile` (or use `--profile local`) for local caller context, or use `holon --profile <NAME> whoami` for remote identity.",
        ),
        Commands::Serve { .. } => reject_local_only(
            profile_name,
            "holon serve",
            "starts a local daemon process",
            "Run `holon serve` locally on the target host without a remote `--profile`.",
        ),
        Commands::Onboard => reject_local_only(
            profile_name,
            "holon onboard",
            "edits local host configuration and local credentials interactively",
            "Use `--profile local` or omit `--profile`.",
        ),
        Commands::Run { .. } => reject_local_only(
            profile_name,
            "holon run",
            "executes an embedded local one-shot runtime",
            "Use `--profile local`, or send a prompt to a remote agent with `holon --profile <NAME> prompt --agent <ID> <TEXT>`.",
        ),
        Commands::Solve { .. } => reject_local_only(
            profile_name,
            "holon solve",
            "runs a local repository/worktree solve harness",
            "Use `--profile local` or omit `--profile`.",
        ),
        Commands::MemoryIndex { .. } => reject_local_only(
            profile_name,
            "holon memory-index rebuild",
            "opens the local runtime database directly and has no remote daemon endpoint",
            "Use `--profile local` on the host running that daemon.",
        ),
        Commands::ModelsDev { .. } => reject_local_only(
            profile_name,
            "holon models-dev",
            "operates on local repository catalog files",
            "Use `--profile local` or omit `--profile`.",
        ),
        Commands::Events {
            command: EventsCommands::Tail { offline: true, .. },
        } => reject_local_only(
            profile_name,
            "holon events tail --offline",
            "reads the local runtime database file directly",
            "Drop `--offline` to query the remote daemon online (`holon --profile <NAME> events tail --agent <ID>`), or use `--profile local`.",
        ),
        Commands::Daemon { command } => match command {
            DaemonCommands::Start { .. } => reject_local_only(
                profile_name,
                "holon daemon start",
                "spawns a local daemon process",
                "Run `holon daemon start` locally on the target host.",
            ),
            DaemonCommands::Restart { .. } => reject_local_only(
                profile_name,
                "holon daemon restart",
                "restarts a local daemon process",
                "Run `holon daemon restart` locally on the target host, or use `daemon stop` remotely when appropriate.",
            ),
            DaemonCommands::PrepareUpdate => reject_local_only(
                profile_name,
                "holon daemon prepare-update",
                "manages local OS service handoff files",
                "Run `holon daemon prepare-update` locally on the target host.",
            ),
            DaemonCommands::Logs { .. } => reject_local_only(
                profile_name,
                "holon daemon logs",
                "reads local daemon log files directly and has no remote log endpoint",
                "Use `--profile local` on the target host, or query remote events with `holon --profile <NAME> events tail --agent <ID>`.",
            ),
            DaemonCommands::ValidateStartup { .. } => reject_local_only(
                profile_name,
                "holon daemon validate-startup",
                "validates or migrates the local runtime database on disk",
                "Run `holon daemon validate-startup` locally on the target host.",
            ),
            DaemonCommands::Quarantine { retry: None } => reject_local_only(
                profile_name,
                "holon daemon quarantine",
                "reads the local persisted boot quarantine report file directly",
                "Use `holon --profile <NAME> daemon status` to inspect live quarantined agents, or `holon --profile <NAME> daemon quarantine --retry <AGENT_ID>` to retry one remotely.",
            ),
            DaemonCommands::Status
            | DaemonCommands::Stop
            | DaemonCommands::Quarantine { retry: Some(_) } => Ok(()),
        },
        Commands::Debug { command } => match command {
            DebugCommands::Prompt { offline: true, .. } => reject_local_only(
                profile_name,
                "holon debug prompt --offline",
                "previews the prompt in-process against local disk state",
                "Drop `--offline` to query the remote daemon online (`holon --profile <NAME> debug prompt --agent <ID> <TEXT>`), or use `--profile local`.",
            ),
            DebugCommands::Performance | DebugCommands::Trace { .. } | DebugCommands::Prompt { .. } => {
                Ok(())
            }
            DebugCommands::Latency { .. } => reject_local_only(
                profile_name,
                "holon debug latency",
                "reads local runtime database and event ledger files directly",
                "Use `--profile local` on the target host, or use `holon --profile <NAME> debug performance|trace`.",
            ),
            DebugCommands::RuntimeDb { .. } => reject_local_only(
                profile_name,
                "holon debug runtime-db",
                "operates directly on the local SQLite runtime database",
                "Run `holon debug runtime-db` locally on the target host.",
            ),
            DebugCommands::SchedulerFixture { .. }
            | DebugCommands::SchedulerRecovery { .. }
            | DebugCommands::SchedulerRecoveryFixture { .. }
            | DebugCommands::SchedulerRestartFixture { .. } => reject_local_only(
                profile_name,
                "holon debug scheduler-*",
                "operates directly on the local SQLite runtime database",
                "Run scheduler debug/recovery commands locally on the target host.",
            ),
        },
        Commands::Config { command } => match command {
            ConfigCommands::Get { .. } => reject_local_only(
                profile_name,
                "holon config get",
                "reads raw persisted config.json keys from local disk (daemon HTTP only exposes sanitized runtime config surface)",
                "Use `--profile local` for local config files, or `holon --profile <NAME> daemon status` / `config providers list` for remote runtime settings.",
            ),
            ConfigCommands::List => reject_local_only(
                profile_name,
                "holon config list",
                "reads raw persisted config.json from local disk",
                "Use `--profile local` for local config files, or `holon --profile <NAME> daemon status` / `config providers list` for remote runtime settings.",
            ),
            ConfigCommands::Doctor => reject_local_only(
                profile_name,
                "holon config doctor",
                "inspects local configuration and local provider environment directly",
                "Use `--profile local` or omit `--profile`.",
            ),
            ConfigCommands::WebProviders => reject_local_only(
                profile_name,
                "holon config web-providers",
                "inspects local persisted web provider config directly",
                "Use `--profile local`, or inspect remote web search config via `holon --profile <NAME> daemon status`.",
            ),
            ConfigCommands::Models {
                command: ConfigModelCommands::Refresh { .. },
            } => reject_local_only(
                profile_name,
                "holon config models refresh",
                "writes a single-provider discovery cache locally and has no single-provider remote refresh endpoint",
                "Use `--profile local` on the target host, or read remote models with `holon --profile <NAME> config models list`.",
            ),
            ConfigCommands::Providers {
                command: ConfigProviderCommands::Doctor { .. },
            } => reject_local_only(
                profile_name,
                "holon config providers doctor",
                "probes local provider configuration and local discovery directly",
                "Use `--profile local` on the target host.",
            ),
            ConfigCommands::Credentials { offline, command } => {
                if *offline {
                    return reject_local_only(
                        profile_name,
                        "holon config credentials --offline",
                        "edits local credentials.json under a local maintenance lock",
                        "Drop `--offline` to target the remote daemon online, or use `--profile local`.",
                    );
                }
                match command {
                    ConfigCredentialCommands::Oauth { .. } => reject_local_only(
                        profile_name,
                        "holon config credentials oauth",
                        "performs local browser/PKCE OAuth login and writes local credentials.json",
                        "Run OAuth credential management locally on the target host.",
                    ),
                    ConfigCredentialCommands::Import { .. } => reject_local_only(
                        profile_name,
                        "holon config credentials import",
                        "reads credentials from the local `gh` CLI and must not implicitly upload local host credentials to a remote daemon",
                        "Use `--profile local`, or pass explicit material to `holon --profile <NAME> config credentials set <PROFILE> --kind bearer_token --stdin`.",
                    ),
                    ConfigCredentialCommands::Set {
                        package: Some(_), ..
                    } => reject_local_only(
                        profile_name,
                        "holon config credentials set --package",
                        "requires local --offline package inspection and binding confirmation",
                        "Run package-bound credential setup locally on the target host.",
                    ),
                    ConfigCredentialCommands::List
                    | ConfigCredentialCommands::Set { package: None, .. }
                    | ConfigCredentialCommands::Remove { .. } => Ok(()),
                }
            }
            ConfigCommands::Set { .. }
            | ConfigCommands::Unset { .. }
            | ConfigCommands::Providers {
                command:
                    ConfigProviderCommands::List
                    | ConfigProviderCommands::Get { .. }
                    | ConfigProviderCommands::Set { .. }
                    | ConfigProviderCommands::Remove { .. }
                    | ConfigProviderCommands::Headers { .. },
            }
            | ConfigCommands::Connector { .. }
            | ConfigCommands::Models {
                command: ConfigModelCommands::List { .. },
            }
            | ConfigCommands::ModelProviders {
                command: ConfigModelProviderCommands::List { .. },
            }
            | ConfigCommands::MigrateModelRoutes { .. }
            | ConfigCommands::Schema => Ok(()),
        },
        _ => Ok(()),
    }
}

fn require_remote_agent_flag(profile_name: &str, command: &str, agent: Option<&str>) -> Result<()> {
    let Some(agent_id) = agent else {
        return Err(usage_error(
            ErrorKind::MissingRequiredArgument,
            format!(
                "remote profile `{profile_name}` requires an explicit `--agent <AGENT_ID>` for `{command}`; \
                 local default agent and caller context are never mapped to a remote node"
            ),
        ));
    };
    validate_remote_agent_id("--agent", agent_id)
}

fn require_remote_agent_positional(
    profile_name: &str,
    command: &str,
    agent_id: Option<&str>,
) -> Result<()> {
    let Some(agent_id) = agent_id else {
        return Err(usage_error(
            ErrorKind::MissingRequiredArgument,
            format!(
                "remote profile `{profile_name}` requires an explicit `<AGENT_ID>` for `{command}`; \
                 local default agent and caller context are never mapped to a remote node"
            ),
        ));
    };
    if agent_id == "self" {
        return Err(usage_error(
            ErrorKind::InvalidValue,
            format!(
                "remote profile `{profile_name}` does not resolve `self` for `{command}`; \
                 specify the explicit target agent ID on profile `{profile_name}`"
            ),
        ));
    }
    validate_remote_agent_id("agent_id", agent_id)
}

fn validate_remote_agent_id(label: &str, agent_id: &str) -> Result<()> {
    holon_runtime::types::ids::validate_agent_id_format(agent_id).map_err(|error| {
        usage_error(
            ErrorKind::InvalidValue,
            format!("invalid {label} `{agent_id}`: {error}"),
        )
    })
}

/// Reject relative paths for daemon-interpreted path arguments on remote profiles so the client
/// never expands local `cwd` or probes the local filesystem.
pub fn validate_remote_daemon_path(
    profile_name: &str,
    command: &str,
    label: &str,
    path: &Path,
) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Err(usage_error(
            ErrorKind::InvalidValue,
            format!("{label} for `{command}` must not be empty"),
        ));
    }
    if !path.is_absolute() {
        return Err(usage_error(
            ErrorKind::InvalidValue,
            format!(
                "remote profile `{profile_name}` requires an absolute remote path for {label} in `{command}` \
                 (got `{}`); relative paths are rejected to avoid ambiguity with the local working directory",
                path.display()
            ),
        ));
    }
    Ok(())
}

/// How a non-`--remote` skill source argument is interpreted for a remote profile without ever
/// probing the local filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteSkillSource {
    AbsoluteRemotePath(PathBuf),
    Named(String),
}

pub fn classify_remote_skill_source(
    profile_name: &str,
    command: &str,
    source: &str,
    allow_named: bool,
) -> Result<RemoteSkillSource> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err(usage_error(
            ErrorKind::InvalidValue,
            format!("skill source for `{command}` must not be empty"),
        ));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Ok(RemoteSkillSource::AbsoluteRemotePath(path.to_path_buf()));
    }
    let looks_like_relative_path = trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('~')
        || trimmed.contains('/')
        || trimmed.contains('\\');
    if looks_like_relative_path || !allow_named {
        return Err(usage_error(
            ErrorKind::InvalidValue,
            format!(
                "remote profile `{profile_name}` cannot resolve local/relative skill path `{trimmed}` for `{command}`; \
                 pass an absolute path on the remote host or use `--remote <PACKAGE>`"
            ),
        ));
    }
    Ok(RemoteSkillSource::Named(trimmed.to_string()))
}

fn validate_remote_targets_and_inputs(profile_name: &str, command: &Commands) -> Result<()> {
    match command {
        Commands::Prompt { agent, .. } => {
            require_remote_agent_flag(profile_name, "holon prompt", agent.as_deref())?;
        }
        Commands::Tail { agent, .. } => {
            require_remote_agent_flag(profile_name, "holon tail", agent.as_deref())?;
        }
        Commands::Transcript { agent, .. } => {
            require_remote_agent_flag(profile_name, "holon transcript", agent.as_deref())?;
        }
        Commands::Control { agent, .. } => {
            require_remote_agent_flag(profile_name, "holon control", agent.as_deref())?;
        }
        Commands::Events { command } => match command {
            EventsCommands::Tail { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon events tail", agent.as_deref())?;
            }
            EventsCommands::Stream { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon events stream", agent.as_deref())?;
            }
        },
        Commands::Task { command } => match command {
            TaskCommands::List { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon task list", agent.as_deref())?;
            }
            TaskCommands::Status { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon task status", agent.as_deref())?;
            }
            TaskCommands::Input { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon task input", agent.as_deref())?;
            }
            TaskCommands::Stop { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon task stop", agent.as_deref())?;
            }
            TaskCommands::Run { agent, workdir, .. } => {
                require_remote_agent_flag(profile_name, "holon task run", agent.as_deref())?;
                if let Some(dir) = workdir.as_deref() {
                    validate_remote_daemon_path(
                        profile_name,
                        "holon task run",
                        "--workdir",
                        Path::new(dir),
                    )?;
                }
            }
        },
        Commands::WorkItem { command } => match command {
            WorkItemCommands::List { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon work-item list", agent.as_deref())?;
            }
            WorkItemCommands::Get { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon work-item get", agent.as_deref())?;
            }
            WorkItemCommands::Create { agent, .. } => {
                require_remote_agent_flag(
                    profile_name,
                    "holon work-item create",
                    agent.as_deref(),
                )?;
            }
            WorkItemCommands::Pick { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon work-item pick", agent.as_deref())?;
            }
            WorkItemCommands::Update { agent, .. } => {
                require_remote_agent_flag(
                    profile_name,
                    "holon work-item update",
                    agent.as_deref(),
                )?;
            }
            WorkItemCommands::Complete { agent, .. } => {
                require_remote_agent_flag(
                    profile_name,
                    "holon work-item complete",
                    agent.as_deref(),
                )?;
            }
        },
        Commands::Timer { command, legacy } => match command {
            Some(TimerCommands::Create { options }) => {
                require_remote_agent_flag(
                    profile_name,
                    "holon timer create",
                    options.agent.as_deref(),
                )?;
            }
            Some(TimerCommands::List { agent, .. }) => {
                require_remote_agent_flag(profile_name, "holon timer list", agent.as_deref())?;
            }
            Some(TimerCommands::Get { agent, .. }) => {
                require_remote_agent_flag(profile_name, "holon timer get", agent.as_deref())?;
            }
            Some(TimerCommands::Pause { agent, .. }) => {
                require_remote_agent_flag(profile_name, "holon timer pause", agent.as_deref())?;
            }
            Some(TimerCommands::Resume { agent, .. }) => {
                require_remote_agent_flag(profile_name, "holon timer resume", agent.as_deref())?;
            }
            Some(TimerCommands::Edit { agent, .. }) => {
                require_remote_agent_flag(profile_name, "holon timer edit", agent.as_deref())?;
            }
            Some(TimerCommands::Cancel { agent, .. }) => {
                require_remote_agent_flag(profile_name, "holon timer cancel", agent.as_deref())?;
            }
            None => {
                require_remote_agent_flag(profile_name, "holon timer", legacy.agent.as_deref())?;
            }
        },
        Commands::Memory { command } => match command {
            MemoryCommands::Search { agent, .. } => {
                for id in agent {
                    if id == "self" {
                        return Err(usage_error(
                            ErrorKind::InvalidValue,
                            format!(
                                "remote profile `{profile_name}` does not resolve `--agent self` for `holon memory search`; \
                                 pass explicit remote agent IDs or omit `--agent` to search all remote agents"
                            ),
                        ));
                    }
                    validate_remote_agent_id("--agent", id)?;
                }
            }
            MemoryCommands::Get { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon memory get", agent.as_deref())?;
            }
        },
        Commands::Inbox { command } => {
            let agent = match command {
                InboxCommands::Status { agent }
                | InboxCommands::Read { agent, .. }
                | InboxCommands::Context { agent, .. }
                | InboxCommands::Lookup { agent, .. }
                | InboxCommands::Ack { agent, .. }
                | InboxCommands::Webhook { agent, .. }
                | InboxCommands::Subscribe { agent, .. }
                | InboxCommands::Follow { agent, .. }
                | InboxCommands::FollowPr { agent, .. }
                | InboxCommands::Sub { agent, .. } => agent.as_deref(),
            };
            require_remote_agent_flag(profile_name, "holon inbox", agent)?;
        }
        Commands::Connector { command } => match command {
            ConnectorCommands::List { agent } => {
                require_remote_agent_flag(profile_name, "holon connector list", agent.as_deref())?;
            }
            ConnectorCommands::Tools { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon connector tools", agent.as_deref())?;
            }
            ConnectorCommands::Call { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon connector call", agent.as_deref())?;
            }
            ConnectorCommands::Sessions { agent, .. } => {
                if let Some(id) = agent.as_deref() {
                    if id == "self" {
                        return Err(usage_error(
                            ErrorKind::InvalidValue,
                            format!(
                                "remote profile `{profile_name}` does not resolve `--agent self` for `holon connector sessions`"
                            ),
                        ));
                    }
                    validate_remote_agent_id("--agent", id)?;
                }
            }
            ConnectorCommands::Session { .. } | ConnectorCommands::RestartSessions { .. } => {}
        },
        Commands::Skills { command } => match command {
            SkillsCommands::List { agent } => {
                require_remote_agent_flag(profile_name, "holon skills list", agent.as_deref())?;
            }
            SkillsCommands::Enable { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon skills enable", agent.as_deref())?;
            }
            SkillsCommands::Disable { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon skills disable", agent.as_deref())?;
            }
            SkillsCommands::Uninstall { agent, .. } => {
                require_remote_agent_flag(
                    profile_name,
                    "holon skills uninstall",
                    agent.as_deref(),
                )?;
            }
            SkillsCommands::Add { source, remote, .. } => {
                if !remote {
                    classify_remote_skill_source(profile_name, "holon skills add", source, false)?;
                }
            }
            SkillsCommands::Install {
                name_or_path,
                remote,
                agent,
                ..
            } => {
                require_remote_agent_flag(profile_name, "holon skills install", agent.as_deref())?;
                if !remote {
                    classify_remote_skill_source(
                        profile_name,
                        "holon skills install",
                        name_or_path,
                        true,
                    )?;
                }
            }
            SkillsCommands::Catalog
            | SkillsCommands::Remove { .. }
            | SkillsCommands::Reconcile { .. }
            | SkillsCommands::Refresh
            | SkillsCommands::Update { .. }
            | SkillsCommands::Check { .. } => {}
        },
        Commands::Template {
            command: TemplateCommands::Catalog | TemplateCommands::Show { .. },
        } => {}
        Commands::Workspace { command } => match command {
            WorkspaceCommands::List { agent, all } => match (agent.as_deref(), *all) {
                (Some(_), true) => {
                    return Err(usage_error(
                        ErrorKind::ArgumentConflict,
                        "`--agent` and `--all` are mutually exclusive",
                    ));
                }
                (None, false) => {
                    return Err(usage_error(
                        ErrorKind::MissingRequiredArgument,
                        format!(
                            "remote profile `{profile_name}` requires `--agent <AGENT_ID>` or `--all` for `holon workspace list`"
                        ),
                    ));
                }
                (Some(id), false) => {
                    if id == "self" {
                        return Err(usage_error(
                            ErrorKind::InvalidValue,
                            format!(
                                "remote profile `{profile_name}` does not resolve `--agent self` for `holon workspace list`"
                            ),
                        ));
                    }
                    validate_remote_agent_id("--agent", id)?;
                }
                (None, true) => {}
            },
            WorkspaceCommands::Repair { path } => {
                validate_remote_daemon_path(
                    profile_name,
                    "holon workspace repair",
                    "<PATH>",
                    path,
                )?;
            }
            WorkspaceCommands::Attach { agent, path } => {
                require_remote_agent_flag(
                    profile_name,
                    "holon workspace attach",
                    agent.as_deref(),
                )?;
                validate_remote_daemon_path(
                    profile_name,
                    "holon workspace attach",
                    "<PATH>",
                    path,
                )?;
            }
            WorkspaceCommands::Exit { agent, .. } => {
                require_remote_agent_flag(profile_name, "holon workspace exit", agent.as_deref())?;
            }
            WorkspaceCommands::Detach { agent, .. } => {
                require_remote_agent_flag(
                    profile_name,
                    "holon workspace detach",
                    agent.as_deref(),
                )?;
            }
            WorkspaceCommands::Status { agent, .. } => {
                require_remote_agent_flag(
                    profile_name,
                    "holon workspace status",
                    agent.as_deref(),
                )?;
            }
            WorkspaceCommands::Switch { agent, path, .. } => {
                require_remote_agent_flag(
                    profile_name,
                    "holon workspace switch",
                    agent.as_deref(),
                )?;
                if let Some(path) = path.as_deref() {
                    validate_remote_daemon_path(
                        profile_name,
                        "holon workspace switch",
                        "--path",
                        path,
                    )?;
                }
            }
            WorkspaceCommands::Reconcile { .. } => {}
            WorkspaceCommands::Worktree { command } => match command {
                WorktreeCommands::List { agent, .. } => {
                    require_remote_agent_flag(
                        profile_name,
                        "holon workspace worktree list",
                        agent.as_deref(),
                    )?;
                }
                WorktreeCommands::Create { agent, path, .. } => {
                    require_remote_agent_flag(
                        profile_name,
                        "holon workspace worktree create",
                        agent.as_deref(),
                    )?;
                    if let Some(path) = path.as_deref() {
                        validate_remote_daemon_path(
                            profile_name,
                            "holon workspace worktree create",
                            "--path",
                            path,
                        )?;
                    }
                }
                WorktreeCommands::Remove { agent, path, .. } => {
                    require_remote_agent_flag(
                        profile_name,
                        "holon workspace worktree remove",
                        agent.as_deref(),
                    )?;
                    if let Some(path) = path.as_deref() {
                        validate_remote_daemon_path(
                            profile_name,
                            "holon workspace worktree remove",
                            "--path",
                            path,
                        )?;
                    }
                }
            },
        },
        Commands::Agent { command } => match command {
            None | Some(AgentCommands::Tree { .. }) | Some(AgentCommands::Deletions { .. }) => {}
            Some(AgentCommands::List {
                parent, supervisor, ..
            }) => {
                if let Some(value) = parent.as_deref() {
                    if value == "self" {
                        return Err(usage_error(
                            ErrorKind::InvalidValue,
                            format!(
                                "remote profile `{profile_name}` does not resolve `--parent self`; \
                                 pass an explicit remote agent ID"
                            ),
                        ));
                    }
                    validate_remote_agent_id("--parent", value)?;
                }
                if let Some(value) = supervisor.as_deref() {
                    if value == "self" {
                        return Err(usage_error(
                            ErrorKind::InvalidValue,
                            format!(
                                "remote profile `{profile_name}` does not resolve `--supervisor self`; \
                                 pass an explicit remote agent ID"
                            ),
                        ));
                    }
                    validate_remote_agent_id("--supervisor", value)?;
                }
            }
            Some(AgentCommands::Get { agent_id, .. }) => {
                require_remote_agent_positional(
                    profile_name,
                    "holon agent get",
                    agent_id.as_deref(),
                )?;
            }
            Some(AgentCommands::Status { agent_id, .. }) => {
                require_remote_agent_positional(
                    profile_name,
                    "holon agent status",
                    agent_id.as_deref(),
                )?;
            }
            Some(AgentCommands::Rename { agent_id, .. }) => {
                require_remote_agent_positional(
                    profile_name,
                    "holon agent rename",
                    agent_id.as_deref(),
                )?;
            }
            Some(AgentCommands::Start { agent_id }) => {
                require_remote_agent_positional(
                    profile_name,
                    "holon agent start",
                    agent_id.as_deref(),
                )?;
            }
            Some(AgentCommands::Stop { agent_id }) => {
                require_remote_agent_positional(
                    profile_name,
                    "holon agent stop",
                    agent_id.as_deref(),
                )?;
            }
            Some(AgentCommands::Abort { agent_id }) => {
                require_remote_agent_positional(
                    profile_name,
                    "holon agent abort",
                    agent_id.as_deref(),
                )?;
            }
            Some(AgentCommands::Model { command }) => match command {
                AgentModelCommands::Get { agent_id } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent model get",
                        agent_id.as_deref(),
                    )?;
                }
                AgentModelCommands::Set { agent_id, .. } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent model set",
                        agent_id.as_deref(),
                    )?;
                }
                AgentModelCommands::Clear { agent_id } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent model clear",
                        agent_id.as_deref(),
                    )?;
                }
            },
            Some(AgentCommands::AcpModel { command }) => match command {
                AgentAcpModelCommands::Get { agent_id } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent acp-model get",
                        agent_id.as_deref(),
                    )?;
                }
                AgentAcpModelCommands::Set { agent_id, .. } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent acp-model set",
                        agent_id.as_deref(),
                    )?;
                }
                AgentAcpModelCommands::Clear { agent_id, .. } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent acp-model clear",
                        agent_id.as_deref(),
                    )?;
                }
                AgentAcpModelCommands::Refresh { agent_id } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent acp-model refresh",
                        agent_id.as_deref(),
                    )?;
                }
            },
            Some(AgentCommands::Timezone { command }) => match command {
                AgentTimezoneCommands::Get { agent_id } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent timezone get",
                        agent_id.as_deref(),
                    )?;
                }
                AgentTimezoneCommands::Set { agent_id, .. } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent timezone set",
                        agent_id.as_deref(),
                    )?;
                }
                AgentTimezoneCommands::Clear { agent_id } => {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent timezone clear",
                        agent_id.as_deref(),
                    )?;
                }
            },
            Some(AgentCommands::Trigger { command }) => match command {
                AgentTriggerCommands::Url { agent }
                | AgentTriggerCommands::Status { agent }
                | AgentTriggerCommands::Rotate { agent }
                | AgentTriggerCommands::Revoke { agent, .. } => {
                    require_remote_agent_flag(
                        profile_name,
                        "holon agent trigger",
                        agent.as_deref(),
                    )?;
                }
            },
            Some(AgentCommands::ResetCallback { agent }) => {
                require_remote_agent_flag(
                    profile_name,
                    "holon agent reset-callback",
                    agent.as_deref(),
                )?;
            }
            // Omitting --from selects cross-node delivery, never an implicit prompt.
            Some(AgentCommands::Send {
                target_agent_id,
                from,
                forward,
                reply_context_id,
                correlation_id,
                idempotency_key,
                ..
            }) => {
                if from.as_deref() == Some("self") {
                    return Err(usage_error(
                        ErrorKind::InvalidValue,
                        format!(
                            "remote profile `{profile_name}` does not resolve `--from self` for `holon agent send`; \
                             specify `--from <SENDER_AGENT_ID>` on the remote, or use `prompt --agent <target>` for an operator instruction"
                        ),
                    ));
                }
                if let Some(sender) = from {
                    validate_remote_agent_id("--from", sender)?;
                } else if *forward
                    || reply_context_id.is_some()
                    || correlation_id.is_some()
                    || idempotency_key.is_some()
                    || target_agent_id == "self"
                {
                    return Err(usage_error(ErrorKind::InvalidValue, "cross-node send requires an existing target and does not accept peer routing, correlation or idempotency options"));
                }
                validate_remote_agent_id("target_agent_id", target_agent_id)?;
            }
            Some(AgentCommands::Invocation { invocation_id, .. }) => {
                if invocation_id.is_empty()
                    || !invocation_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Err(usage_error(
                        ErrorKind::InvalidValue,
                        "invalid invocation ID",
                    ));
                }
            }
            Some(AgentCommands::Invoke {
                from,
                agent,
                new_subagent,
                reply_timeout_ms,
                ..
            }) => {
                if from.is_none() && *new_subagent {
                    return Err(usage_error(
                        ErrorKind::MissingRequiredArgument,
                        format!(
                            "remote profile `{profile_name}` requires explicit `--from <CALLER_AGENT_ID>` for `holon agent invoke`; \
                             for an operator instruction use `holon --profile {profile_name} prompt --agent <target> <text>`"
                        ),
                    ));
                }
                if from.as_deref() == Some("self") {
                    return Err(usage_error(
                        ErrorKind::InvalidValue,
                        format!(
                            "remote profile `{profile_name}` does not resolve `--from self` for `holon agent invoke`; \
                             specify `--from <CALLER_AGENT_ID>` on the remote, or use `prompt --agent <target>` for an operator instruction"
                        ),
                    ));
                }
                if let Some(delegator) = from {
                    validate_remote_agent_id("--from", delegator)?;
                } else if reply_timeout_ms.is_some() || agent.as_deref() == Some("self") {
                    return Err(usage_error(ErrorKind::InvalidValue, "cross-node invoke requires an existing target; wait separately with `agent invocation <ID> --wait-ms <MS>`"));
                }
                if !*new_subagent {
                    let Some(target) = agent.as_deref() else {
                        return Err(usage_error(
                            ErrorKind::MissingRequiredArgument,
                            "provide `--agent <TARGET_AGENT_ID>` or `--new-subagent` for `holon agent invoke`",
                        ));
                    };
                    validate_remote_agent_id("--agent", target)?;
                }
            }
            Some(AgentCommands::Enqueue { agent, .. }) => {
                let Some(target) = agent.as_deref() else {
                    return Err(usage_error(
                        ErrorKind::MissingRequiredArgument,
                        format!(
                            "remote profile `{profile_name}` requires explicit `--agent <TARGET_AGENT_ID>` for `holon agent enqueue`; \
                             even with a local caller context, remote follow-up targets are resolved on profile `{profile_name}`"
                        ),
                    ));
                };
                if target == "self" {
                    return Err(usage_error(
                        ErrorKind::InvalidValue,
                        format!(
                            "remote profile `{profile_name}` does not resolve `--agent self` for `holon agent enqueue`"
                        ),
                    ));
                }
                validate_remote_agent_id("--agent", target)?;
            }
            Some(AgentCommands::DeletionRepair {
                agent_id,
                all_stopped,
                ..
            }) => {
                if !*all_stopped {
                    require_remote_agent_positional(
                        profile_name,
                        "holon agent deletion-repair",
                        agent_id.as_deref(),
                    )?;
                }
            }
            Some(
                AgentCommands::Create { .. }
                | AgentCommands::Delete { .. }
                | AgentCommands::Repair { .. }
                | AgentCommands::Promote { .. },
            ) => {}
        },
        Commands::Debug {
            command: DebugCommands::Prompt { agent, .. },
        } => {
            require_remote_agent_flag(profile_name, "holon debug prompt", agent.as_deref())?;
        }
        Commands::Config {
            command:
                ConfigCommands::Connector {
                    command:
                        ConfigConnectorCommands::Import {
                            file: Some(file), ..
                        },
                },
        } => {
            validate_remote_daemon_path(
                profile_name,
                "holon config connector import",
                "--file",
                Path::new(file),
            )?;
        }
        Commands::Queue { command } => {
            let (label, agent) = match command {
                QueueCommands::Messages { agent, .. } => ("holon queue messages", agent.as_str()),
                QueueCommands::Inspect { agent, .. } => ("holon queue inspect", agent.as_str()),
                QueueCommands::Promote { agent, .. } => ("holon queue promote", agent.as_str()),
                QueueCommands::Inject { agent, .. } => ("holon queue inject", agent.as_str()),
                QueueCommands::Discard { agent, .. } => ("holon queue discard", agent.as_str()),
                QueueCommands::Dispositions { agent, .. } => {
                    ("holon queue dispositions", agent.as_str())
                }
                QueueCommands::DeadLetter {
                    command: DeadLetterCommands::Ack { agent, .. },
                } => ("holon queue dead-letter ack", agent.as_str()),
            };
            if agent == "self" {
                return Err(usage_error(
                    ErrorKind::InvalidValue,
                    format!(
                        "remote profile `{profile_name}` does not resolve `--agent self` for `{label}`; \
                         specify an explicit target agent ID on profile `{profile_name}`"
                    ),
                ));
            }
            validate_remote_agent_id("--agent", agent)?;
        }
        Commands::Daemon { .. }
        | Commands::Debug { .. }
        | Commands::Config { .. }
        | Commands::Profile { .. }
        | Commands::Login { .. }
        | Commands::Whoami
        | Commands::Logout
        | Commands::Tui { .. }
        | Commands::Docs { .. }
        | Commands::Commands
        | Commands::Context
        | Commands::Serve { .. }
        | Commands::Onboard
        | Commands::MemoryIndex { .. }
        | Commands::Run { .. }
        | Commands::Solve { .. }
        | Commands::ModelsDev { .. } => {}
    }
    Ok(())
}

/// Older servers silently ignore the tracing header. Never probe with a write.
pub async fn verify_remote_prompt_provenance(client: &LocalClient) -> Result<()> {
    let status = client.runtime_status().await.map_err(|error| error.context(
        "cannot verify prompt provenance; check profile credentials and permissions or upgrade the remote daemon"
    ))?;
    if !status.ok
        || status.control_protocol_version == 0
        || !supports_prompt_provenance(&status.product_version, env!("HOLON_VERSION"))
    {
        return Err(anyhow!(
            "remote daemon cannot confirm prompt provenance; upgrade to the same clean Git build or a stable remote daemon >= 0.66.0 before sending a prompt with a declared caller"
        ));
    }
    Ok(())
}

fn supports_prompt_provenance(version: &str, client: &str) -> bool {
    // build.rs appends the Git revision when available. Identical bare
    // manifest versions alone do not distinguish pre- and post-fix builds.
    let release = if let Some((release, suffix)) = version.split_once(" (") {
        let Some(sha) = suffix.strip_suffix(')') else {
            return false;
        };
        // Different uncommitted changes can produce the same `-dirty` ID.
        if !(7..=64).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        if version == client {
            return true;
        }
        release
    } else {
        version
    };
    let mut parts = release.strip_prefix('v').unwrap_or(release).split('.');
    let mut core = [0_u64; 3];
    for component in &mut core {
        let Some(part) = parts.next() else {
            return false;
        };
        if !part.bytes().all(|b| b.is_ascii_digit()) || (part.starts_with('0') && part.len() > 1) {
            return false;
        }
        let Ok(value) = part.parse() else {
            return false;
        };
        *component = value;
    }
    parts.next().is_none() && core >= [0, 66, 0]
}

/// Verify via read-only `/api/control/runtime/status` that the remote daemon includes the #5828
/// control-plane enqueue provenance fix before sending `POST /api/control/agents/{id}/enqueue`.
///
/// Older daemons accept the write with HTTP 200 but omit `enqueue_surface = "control_plane"`,
/// causing the target agent to misclassify the follow-up as self-generated text.
pub async fn verify_remote_control_enqueue_compatibility(client: &LocalClient) -> Result<()> {
    if !client.is_remote() {
        return Ok(());
    }
    let status = client.runtime_status().await.map_err(|error| {
        anyhow!(
            "cannot verify remote daemon compatibility for `agent enqueue` via GET /api/control/runtime/status: {error:#}. \
             Refusing to enqueue without provenance guarantee; upgrade the remote daemon to >= {CONTROL_ENQUEUE_PROVENANCE_BASELINE_LABEL} \
             (or use `agent send --from <sender> <target>`)"
        )
    })?;
    parse_control_enqueue_compatibility(
        &status.product_version,
        status.control_protocol_version,
        env!("HOLON_VERSION"),
    )
    .map_err(|reason| {
        anyhow!(
            "remote daemon is not proven to support control-plane enqueue provenance (#5828): {reason}. \
             Refusing `agent enqueue` without sending a write request; upgrade the remote daemon to >= {CONTROL_ENQUEUE_PROVENANCE_BASELINE_LABEL}"
        )
    })
}

/// Pure compatibility predicate over `/api/control/runtime/status` fields.
///
/// Never relies solely on route existence, health, or `control_protocol_version == 1`.
/// Proven baseline from git history: PR #5830 (#5828) shipped in `v0.64.0-beta.20261224`
/// (absent in `v0.64.0-beta.20261223`). Untagged `0.64.0` builds with a different build
/// string than `client_version` are indistinguishable from pre-#5830 `0.64.0` dev builds and
/// are rejected conservatively.
pub fn parse_control_enqueue_compatibility(
    product_version: &str,
    control_protocol_version: u32,
    client_version: &str,
) -> std::result::Result<(), String> {
    if control_protocol_version == 0 {
        return Err("missing or zero control_protocol_version".to_string());
    }
    let version = product_version.trim();
    if version.is_empty() {
        return Err("missing product_version in runtime status".to_string());
    }

    // Exact build match with this post-#5820 binary is provably post-#5830.
    let client_trimmed = client_version.trim();
    if !client_trimmed.is_empty() && version == client_trimmed {
        return Ok(());
    }

    let token = version
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_start_matches('v');
    let (core, pre) = match token.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (token, None),
    };
    let mut parts = core.split('.');
    let (Some(major), Some(minor), Some(patch), None) = (
        parts.next().and_then(|p| p.parse::<u64>().ok()),
        parts.next().and_then(|p| p.parse::<u64>().ok()),
        parts.next().and_then(|p| p.parse::<u64>().ok()),
        parts.next(),
    ) else {
        return Err(format!("unrecognized product_version `{version}`"));
    };

    if (major, minor, patch) > (0, 64, 0) {
        return Ok(());
    }
    if (major, minor, patch) < (0, 64, 0) {
        return Err(format!(
            "product_version `{version}` predates {CONTROL_ENQUEUE_PROVENANCE_BASELINE_LABEL}"
        ));
    }

    // (0, 64, 0): only tagged beta releases >= 20261224 are provably post-#5830.
    let Some(pre) = pre else {
        return Err(format!(
            "product_version `{version}` is an untagged 0.64.0 build that cannot be distinguished from pre-#5828 builds"
        ));
    };
    if let Some(beta_rest) = pre.strip_prefix("beta.") {
        let date_str = beta_rest.split('.').next().unwrap_or("");
        if date_str.len() == 8 && date_str.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(date) = date_str.parse::<u32>() {
                if date >= CONTROL_ENQUEUE_PROVENANCE_MIN_BETA_DATE {
                    return Ok(());
                }
                return Err(format!(
                    "product_version `{version}` predates {CONTROL_ENQUEUE_PROVENANCE_BASELINE_LABEL}"
                ));
            }
        }
    }
    Err(format!(
        "product_version `{version}` cannot be verified against {CONTROL_ENQUEUE_PROVENANCE_BASELINE_LABEL}"
    ))
}

/// Returns true when a streaming read failure looks like a transient disconnect/EOF rather than
/// a terminal auth, client-error, cursor/reset, or protocol violation.
pub fn is_transient_stream_disconnect(error: &anyhow::Error) -> bool {
    if is_terminal_auth_error(error) {
        return false;
    }
    if let Some(http_error) = error.downcast_ref::<LocalHttpError>() {
        return http_error.status_code >= 500 || http_error.status_code == 429;
    }
    let text = format!("{error:#}");
    let lower = text.to_ascii_lowercase();
    lower.contains("sse stream ended")
        || lower.contains("projected stream ended")
        || lower.contains("failed to read http event stream chunk")
        || lower.contains("event stream idle timeout")
        || lower.contains("projected stream idle timeout")
        || lower.contains("connection reset")
        || lower.contains("unexpected eof")
        || lower.contains("broken pipe")
        || lower.contains("connection closed")
        || lower.contains("timed out")
}

#[cfg(test)]
mod tests;
