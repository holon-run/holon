//! CLI command tree definition for `holon`.
//!
//! This module owns the clap-derived types so that integration tests can
//! introspect the full command tree for snapshot / contract testing.

use std::path::PathBuf;

use clap::{ArgGroup, Args, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::types::AuthorityClass;
use crate::types::MediaOperation;

fn parse_positive_usize(value: &str) -> Result<usize, String> {
    match value.parse::<usize>() {
        Ok(parsed) if parsed > 0 => Ok(parsed),
        Ok(_) => Err("value must be greater than zero".to_string()),
        Err(err) => Err(err.to_string()),
    }
}

pub fn parse_positive_duration_ms(raw: &str, flag: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{flag} must not be empty"));
    }
    let (num_str, multiplier) = if let Some(s) = trimmed.strip_suffix("ms") {
        (s, 1u64)
    } else if let Some(s) = trimmed.strip_suffix('s') {
        (s, 1_000u64)
    } else if let Some(s) = trimmed.strip_suffix('m') {
        (s, 60_000u64)
    } else if let Some(s) = trimmed.strip_suffix('h') {
        (s, 3_600_000u64)
    } else if let Some(s) = trimmed.strip_suffix('d') {
        (s, 86_400_000u64)
    } else {
        (trimmed, 1_000u64)
    };
    let value: u64 = num_str.trim().parse().map_err(|_| {
        format!("invalid {flag} duration '{raw}'; expected e.g. 30s, 15m, 2h, 500ms")
    })?;
    let ms = value
        .checked_mul(multiplier)
        .ok_or_else(|| format!("{flag} duration '{raw}' overflowed"))?;
    if ms == 0 {
        return Err(format!("{flag} duration must be greater than zero"));
    }
    Ok(ms)
}

fn parse_connector_call_timeout(raw: &str) -> Result<std::time::Duration, String> {
    parse_positive_duration_ms(raw, "--timeout").map(std::time::Duration::from_millis)
}

const MEMORY_GET_MAX_CHARS: usize = 50_000;

fn parse_max_chars(value: &str) -> Result<usize, String> {
    match value.parse::<usize>() {
        Ok(parsed) if (1..=MEMORY_GET_MAX_CHARS).contains(&parsed) => Ok(parsed),
        Ok(_) => Err(format!(
            "value must be between 1 and {MEMORY_GET_MAX_CHARS}"
        )),
        Err(err) => Err(err.to_string()),
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum ConnectorSessionScope {
    PerAgent,
    Shared,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("binding_agent").required(true).args(["agent", "agent_id"])))]
#[command(group(ArgGroup::new("binding_connector").required(true).args(["connector", "installation_id"])))]
pub struct ConnectorBindingTarget {
    #[arg(long, requires = "connector", value_name = "AGENT_ID")]
    pub agent: Option<String>,
    #[arg(long, requires = "agent", value_name = "CONNECTOR_ID")]
    pub connector: Option<String>,
    /// Legacy positional agent selector.
    pub agent_id: Option<String>,
    /// Legacy positional connector ID.
    pub installation_id: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCredentialOauthCommands {
    /// Begin a headless PKCE login and print the authorization URL.
    Start {
        profile: String,
        #[arg(long)]
        redirect_uri: String,
        #[command(flatten)]
        options: ConfigCredentialOauthOptions,
    },
    /// Complete a one-time headless PKCE session.
    Complete {
        profile: String,
        #[arg(long)]
        session_id: String,
        #[arg(
            long,
            help = "Callback URL or code; omit to read from stdin (recommended)"
        )]
        authorization_response: Option<String>,
    },
    /// Log in via a browser, a device code, or client credentials.
    Login {
        profile: String,
        #[arg(long, value_enum, default_value = "authorization_code")]
        flow: ConfigCredentialOauthFlow,
        #[arg(long)]
        redirect_uri: Option<String>,
        #[arg(
            long,
            value_name = "URI",
            help = "Redirect URI sent only with dynamic client registration (device_code flow); the login itself never uses a callback"
        )]
        registration_redirect_uri: Option<String>,
        #[command(flatten)]
        options: ConfigCredentialOauthOptions,
    },
    /// Force a token refresh for an OAuth2 profile.
    Refresh { profile: String },
    /// Remove local OAuth2 credentials and outstanding login sessions.
    Logout { profile: String },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum ConfigCredentialOauthFlow {
    AuthorizationCode,
    DeviceCode,
    ClientCredentials,
}

#[derive(Debug, Args)]
pub struct ConfigCredentialOauthOptions {
    #[arg(long)]
    pub endpoint: String,
    #[arg(
        long,
        num_args = 1..,
        help = "OAuth scopes to request (when omitted, defaults to protected-resource metadata scopes_supported, falling back to authorization-server metadata; pass explicitly to restrict scopes on shared authorization servers, especially for non-interactive client_credentials)"
    )]
    pub scope: Vec<String>,
    #[arg(long)]
    pub client_id: Option<String>,
    #[arg(
        long,
        requires = "client_id",
        conflicts_with = "client_secret_stdin",
        help = "Prefer --client-secret-stdin to keep secrets out of process arguments"
    )]
    pub client_secret: Option<String>,
    #[arg(long, requires = "client_id")]
    pub client_secret_stdin: bool,
    #[arg(long)]
    pub issuer: Option<String>,
    #[arg(long)]
    pub authorization_endpoint: Option<String>,
    #[arg(long)]
    pub token_endpoint: Option<String>,
    #[arg(long)]
    pub registration_endpoint: Option<String>,
    #[arg(long)]
    pub resource_metadata_url: Option<String>,
    #[arg(long)]
    pub device_authorization_endpoint: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum InboxCommands {
    /// Show inbox watermarks, unread totals, available connector access, and active subscriptions
    Status {
        #[arg(long)]
        agent: Option<String>,
    },
    /// Read one entry or page. Self-reads acknowledge returned entries by default; operator and peer reads do not
    Read {
        #[arg(conflicts_with_all = [
            "binding_id", "group_key", "group_by_key", "after_position",
            "ack_through", "limit", "include_acked", "include_payload"
        ])]
        entry_id: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long, value_name = "POSITION")]
        ack_through: Option<u64>,
        /// Acknowledge only the entries returned by this read
        #[arg(long, conflicts_with_all = ["no_ack", "include_acked", "ack_through"])]
        ack: bool,
        /// Peek without acknowledging returned entries
        #[arg(long, visible_alias = "peek")]
        no_ack: bool,
        #[command(flatten)]
        query: InboxReadOptions,
    },
    /// Read entries around a position in the same recorded conversation, without acknowledging them
    Context {
        #[arg(long)]
        agent: Option<String>,
        #[arg(value_name = "POSITION")]
        position: u64,
        /// Maximum entries preceding the anchor (0–50, default 10).
        #[arg(long, value_name = "N")]
        before: Option<u64>,
        /// Maximum entries following the anchor (0–50, default 10).
        #[arg(long, value_name = "N")]
        after: Option<u64>,
    },
    /// Look up retained deliveries by one exact business key (read-only)
    #[command(group(ArgGroup::new("business_key").required(true).args(["entity_key", "operation_key"])))]
    Lookup {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long, value_name = "KEY")]
        entity_key: Option<String>,
        #[arg(long, value_name = "KEY")]
        operation_key: Option<String>,
        #[arg(long = "after", value_name = "POSITION")]
        after_position: Option<u64>,
        #[arg(long, value_name = "N")]
        limit: Option<u64>,
    },
    /// Acknowledge explicit entry IDs or all entries through a position
    #[command(group(ArgGroup::new("ack_target").required(true).args(["entry_ids", "through"])))]
    Ack {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long = "id", value_name = "ENTRY_ID", num_args = 1..)]
        entry_ids: Vec<String>,
        #[arg(long, value_name = "POSITION")]
        through: Option<u64>,
    },
    /// Manage dedicated inbox webhook capability bindings
    Webhook {
        #[arg(long)]
        agent: Option<String>,
        #[command(subcommand)]
        command: InboxWebhookCommands,
    },
    /// Manage MCP event subscriptions feeding this agent's inbox (connector access alone does not deliver events)
    Sub {
        #[arg(long, global = true)]
        agent: Option<String>,
        #[command(subcommand)]
        command: InboxSubCommands,
    },
    /// Open or idempotently resume an MCP event subscription
    Subscribe {
        #[arg(long)]
        agent: Option<String>,
        #[command(flatten)]
        subscription: InboxSubscribeArgs,
    },
    /// List a connector's follow templates or expand one into inbox subscriptions
    Follow {
        connector: String,
        #[arg(required_unless_present = "list", conflicts_with = "list")]
        template: Option<String>,
        #[arg(required_unless_present = "list", conflicts_with = "list")]
        target: Option<String>,
        #[arg(long)]
        list: bool,
        /// Preview the plan and conflicts without changing subscriptions
        #[arg(long, conflicts_with = "list")]
        dry_run: bool,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Follow a GitHub pull request by creating or resuming narrow PR subscriptions (requires connector access)
    #[command(name = "follow-pr")]
    FollowPr {
        #[arg(value_name = "OWNER/REPO#NUMBER")]
        pr_ref: String,
        #[arg(long, visible_alias = "installation", value_name = "CONNECTOR_ID")]
        connector: Option<String>,
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum InboxSubCommands {
    /// Open or idempotently resume an MCP event subscription
    Add(InboxSubscribeArgs),
    /// List MCP event subscriptions for this agent
    List,
    /// Show status and health for one MCP event subscription
    Status { binding_id: String },
    /// Diagnose MCP event subscription health (read-only)
    Doctor { binding_id: Option<String> },
    /// Remove an MCP event subscription (fences generation before stopping worker)
    Remove { binding_id: String },
}

#[derive(Debug, Args)]
pub struct InboxSubscribeArgs {
    pub event_name: String,
    #[arg(long, visible_alias = "installation", value_name = "ID")]
    pub connector: Option<String>,
    #[arg(long = "arg", value_name = "KEY=VALUE")]
    pub args: Vec<String>,
    #[arg(long = "args-json", value_name = "JSON")]
    pub args_json: Option<String>,
    #[arg(long = "policy")]
    pub policy: Option<InboxWebhookPolicy>,
    #[arg(long, value_name = "MS")]
    pub quiet_window_ms: Option<u64>,
    #[arg(long, value_name = "MS")]
    pub max_hold_ms: Option<u64>,
    #[arg(long, value_enum)]
    pub delivery: Option<InboxSubDelivery>,
    #[arg(long)]
    pub retire_on_terminal: Option<bool>,
    #[arg(long, value_name = "DURATION")]
    pub ttl: Option<String>,
    #[command(flatten)]
    pub filters: InboxFilterArgs,
}

#[derive(Debug, Args)]
pub struct InboxFilterArgs {
    /// Retain only events matching this include/exclude rule
    #[arg(long, value_name = "JSON", value_parser = parse_inbox_filter_rule)]
    pub receive_filter: Option<serde_json::Map<String, serde_json::Value>>,
    /// Allow retained events matching this include/exclude rule to trigger an unsolicited wake
    #[arg(long, value_name = "JSON", value_parser = parse_inbox_filter_rule)]
    pub wake_filter: Option<serde_json::Map<String, serde_json::Value>>,
}

fn parse_inbox_filter_rule(
    value: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    serde_json::from_str(value).map_err(|_| "expected a JSON object".to_owned())
}

#[derive(Debug, Clone, Copy, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxSubDelivery {
    Auto,
    Poll,
    #[value(alias = "push")]
    Stream,
}

#[derive(Debug, Subcommand)]
pub enum ConnectorCommands {
    /// List connector instances bound to an agent
    List {
        #[arg(long)]
        agent: Option<String>,
    },
    /// List exposed tools on a connector
    Tools {
        connector_id: String,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Invoke an exposed tool on a bound connector through the runtime host
    ///
    /// By default, waits synchronously for the server connector `request_timeout_ms`
    /// instead of the 10s local control read-idle timeout. Pass `--timeout <DURATION>`
    /// to cap client wait time for this call only. Failures before request write/flush
    /// report `control_request_not_sent`. Client timeout, EOF, or connection errors
    /// after the request is written cancel the in-flight daemon request on disconnect
    /// and report `connector_call_result_unknown`; do not retry automatically without
    /// checking upstream state.
    Call {
        connector_id: String,
        tool_name: String,
        #[arg(long = "arg", value_name = "KEY=VALUE")]
        args: Vec<String>,
        #[arg(long = "args-json", value_name = "JSON")]
        args_json: Option<String>,
        /// Read one JSON object from standard input
        #[arg(long, conflicts_with_all = ["args", "args_json"])]
        args_stdin: bool,
        /// Optional client-side timeout for this call only (e.g. 500ms, 30s, 2m); omit to wait for server connector `request_timeout_ms`
        #[arg(long, value_name = "DURATION", value_parser = parse_connector_call_timeout)]
        timeout: Option<std::time::Duration>,
        #[arg(long)]
        agent: Option<String>,
    },
    /// List active pooled MCP sessions for a connector
    Sessions {
        connector_id: String,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Manage an individual connector MCP session
    Session {
        #[command(subcommand)]
        command: ConnectorSessionCommands,
    },
    /// Evict pooled MCP sessions and restart active subscription workers for a connector
    RestartSessions { connector_id: String },
}

#[derive(Debug, Subcommand)]
pub enum ConnectorSessionCommands {
    /// Terminate one active pooled MCP session by session key
    Kill {
        connector_id: String,
        session_key: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum InboxWebhookCommands {
    /// Print the capability webhook URL (idempotent ensure)
    Url {
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long = "policy")]
        policy: Option<InboxWebhookPolicy>,
        #[arg(long, value_name = "MS")]
        quiet_window_ms: Option<u64>,
        #[arg(long, value_name = "MS")]
        max_hold_ms: Option<u64>,
        #[command(flatten)]
        filters: InboxFilterArgs,
    },
    /// List webhook bindings (sanitized; no tokens)
    List,
    /// Rotate a webhook token and print the new URL
    Rotate {
        #[arg(long, default_value = "default")]
        name: String,
    },
    /// Revoke a webhook binding
    Revoke {
        #[arg(long, default_value = "default")]
        name: String,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum, serde::Serialize)]
pub enum InboxWebhookPolicy {
    Coalesced,
    Quiet,
}

#[derive(Debug, Args, serde::Serialize)]
pub struct InboxReadOptions {
    #[arg(long = "binding", value_name = "ID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    #[arg(long = "group", value_name = "KEY")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_key: Option<String>,
    #[arg(long)]
    pub group_by_key: bool,
    #[arg(long = "after", value_name = "POSITION")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_position: Option<u64>,
    #[arg(long, value_name = "N")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[arg(long)]
    pub include_acked: bool,
    /// Include up to 16 KiB of the latest payload per summary (metadata only for binary)
    #[arg(long)]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub include_payload: bool,
}

/// Sentinel accepted by `holon agent model set` override flags to remove the
/// existing override instead of replacing it.
pub const MODEL_OVERRIDE_CLEAR: &str = "clear";

/// Parse a `--service-tier` flag value into a [`crate::config::ServiceTier`].
pub fn parse_service_tier_flag(value: &str) -> Result<crate::config::ServiceTier, String> {
    match value {
        "default" => Ok(crate::config::ServiceTier::Default),
        "fast" | "priority" => Ok(crate::config::ServiceTier::Fast),
        "ultrafast" => Ok(crate::config::ServiceTier::Ultrafast),
        _ => Err(format!(
            "invalid service_tier '{value}'; supported values: default, fast (alias: priority), \
             ultrafast, or '{MODEL_OVERRIDE_CLEAR}' to remove the override"
        )),
    }
}

/// Resolve the tri-state meaning of `--reasoning-effort` against the current
/// override: omitted keeps the current value, `clear` removes it, and any
/// other value replaces it. Returns the value to submit and whether an
/// explicit clear happened (for the user-visible confirmation).
pub fn resolve_effort_override(
    flag: Option<&str>,
    current: Option<&str>,
) -> (Option<String>, bool) {
    match flag {
        None => (current.map(str::to_string), false),
        Some(MODEL_OVERRIDE_CLEAR) => (None, true),
        Some(value) => (Some(value.to_string()), false),
    }
}

/// Resolve the tri-state meaning of `--service-tier` against the current
/// override, with the same semantics as [`resolve_effort_override`].
pub fn resolve_tier_override(
    flag: Option<&str>,
    current: Option<crate::config::ServiceTier>,
) -> Result<(Option<crate::config::ServiceTier>, bool), String> {
    match flag {
        None => Ok((current, false)),
        Some(MODEL_OVERRIDE_CLEAR) => Ok((None, true)),
        Some(value) => Ok((Some(parse_service_tier_flag(value)?), false)),
    }
}

/// Response detail level for `agent status` / `agent get`.
///
/// `full` is deprecated (#5336): it is unbounded on agents with large history
/// queues. It keeps returning the complete `AgentSummary` read model during
/// the deprecation window and will be removed in a future breaking release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[allow(deprecated)]
pub enum AgentDetailArg {
    /// Lightweight status projection; the default and recommended level
    Compact,
    /// Deprecated (#5336): full AgentSummary read model; use compact plus
    /// dedicated detail queries instead
    #[deprecated = "detail=full is deprecated (#5336); use compact plus dedicated queries"]
    Full,
}

/// Explicit operator decision for a stopped agent-deletion job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DeletionResolveDecision {
    /// Give up on the stopped deletion and return the identity to active.
    Abandon,
    /// Resolve a registration with a durable owner, authorization or occupancy link.
    QuarantineWorktree,
    /// Resume one verified Workspace stop without reclaiming the registration.
    ResumeWorkspace,
    /// Isolate a conflicting root registration untouched without mutating Git/disk
    /// and release only proven stopped-target references so the original job continues.
    RetainConflictingRoot,
    /// Re-verify a stopped Workspace occupancy conflict / legacy occupancy timestamp
    /// false-positive on the original job without skipping phases or resetting budget.
    ReverifyWorkspace,
    /// Explicitly migrate a paused pre-handoff Workspace job from policy v1 to v2
    /// after read-only preflight confirmation (--dry-run, then --reason + --confirmation-token).
    MigrateHandoffPolicy,
    /// Retry a failed Archive phase on the original job without changing its destination.
    RetryArchive,
    /// Explicitly retry a force-delete job parked in quarantine.
    RetryQuarantined,
}

/// Status filter for listing agent-deletion jobs (#4711).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DeletionStatusFilter {
    /// Deletion jobs parked in needs_attention for operator triage.
    NeedsAttention,
    /// Force-delete jobs parked in quarantine.
    Quarantined,
}

#[derive(Debug, Subcommand)]
pub enum TimerCommands {
    Create {
        #[command(flatten)]
        options: TimerCreateArgs,
    },
    List {
        #[arg(long, default_value_t = 50, value_parser = parse_positive_usize)]
        limit: usize,
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(about = "Show one timer by id")]
    Get {
        timer_id: String,
        #[arg(long)]
        agent: Option<String>,
        /// Output format (`auto`, `json`, or `text`)
        #[arg(long, value_enum, default_value_t = TimerOutputFormat::Auto)]
        output: TimerOutputFormat,
    },
    #[command(about = "Pause a timer")]
    Pause {
        timer_id: String,
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(about = "Resume a paused timer")]
    Resume {
        timer_id: String,
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(about = "Edit a timer's title or instruction without changing its schedule")]
    Edit {
        timer_id: String,
        #[arg(long)]
        agent: Option<String>,
        #[command(flatten)]
        content: TimerEditArgs,
    },
    Cancel {
        timer_id: String,
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum TimerOutputFormat {
    /// Compact JSON for non-TTY or agent-mode invocations; human text otherwise
    Auto,
    /// JSON matching the HTTP `TimerRecord` payload
    Json,
    /// Human-readable summary
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum MemoryOutputFormat {
    /// Compact JSON for non-TTY or agent-mode invocations; human text otherwise
    Auto,
    /// JSON matching the HTTP search or memory-get payload
    Json,
    /// Human-readable summary
    Text,
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("timer_content")
        .required(true)
        .multiple(true)
        .args(["title", "clear_title", "instruction", "clear_instruction"])
))]
pub struct TimerEditArgs {
    #[arg(long, conflicts_with = "clear_title")]
    pub title: Option<String>,
    #[arg(long)]
    pub clear_title: bool,
    #[arg(long, visible_alias = "summary", conflicts_with = "clear_instruction")]
    pub instruction: Option<String>,
    #[arg(long, visible_alias = "clear-summary")]
    pub clear_instruction: bool,
}

impl TimerEditArgs {
    pub fn into_patch(self) -> crate::types::TimerContentPatch {
        crate::types::TimerContentPatch {
            title: if self.clear_title {
                Some(None)
            } else {
                self.title.map(Some)
            },
            instruction: if self.clear_instruction {
                Some(None)
            } else {
                self.instruction.map(Some)
            },
        }
    }
}

fn parse_rfc3339_utc(raw: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .map_err(|err| format!("invalid RFC3339 timestamp for --at: {err}"))
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("schedule")
        .required(true)
        .args(["after_ms", "at", "calendar_expression"])
))]
pub struct TimerCreateArgs {
    #[arg(long, visible_alias = "duration-ms")]
    pub after_ms: Option<u64>,
    #[arg(long, visible_alias = "interval-ms")]
    pub every_ms: Option<u64>,
    #[arg(
        long,
        value_name = "RFC3339",
        value_parser = parse_rfc3339_utc,
        conflicts_with_all = ["every_ms", "timezone"],
        help = "One-shot fire time as an RFC3339 timestamp (UTC or with offset)"
    )]
    pub at: Option<chrono::DateTime<chrono::Utc>>,
    #[arg(long)]
    pub calendar_expression: Option<String>,
    #[arg(long)]
    pub timezone: Option<String>,
    #[arg(long, help = "Optional display title")]
    pub title: Option<String>,
    #[arg(
        long,
        visible_alias = "reason",
        conflicts_with = "summary",
        help = "Text for each new timer wake"
    )]
    pub instruction: Option<String>,
    #[arg(long, help = "Legacy alias for --instruction")]
    pub summary: Option<String>,
    #[arg(long)]
    pub agent: Option<String>,
}

impl TimerCreateArgs {
    pub fn resolve_duration_ms(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<u64>, clap::Error> {
        if let Some(target) = self.at {
            if target <= now {
                return Err(clap::Error::raw(
                    clap::error::ErrorKind::InvalidValue,
                    "--at timestamp must be in the future",
                ));
            }
            return Ok(Some((target - now).num_milliseconds().max(1) as u64));
        }
        Ok(self.after_ms)
    }
}

#[derive(Debug, Args)]
pub struct LegacyTimerCreateArgs {
    #[arg(long)]
    pub after_ms: Option<u64>,
    #[arg(long)]
    pub every_ms: Option<u64>,
    #[arg(long)]
    pub calendar_expression: Option<String>,
    #[arg(long)]
    pub timezone: Option<String>,
    #[arg(long)]
    pub summary: Option<String>,
    #[arg(long)]
    pub agent: Option<String>,
}

// ---------------------------------------------------------------------------
// Top-level CLI
// ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(name = "holon")]
#[command(about = "A headless, event-driven runtime for long-lived agents")]
#[command(version = env!("HOLON_VERSION"))]
#[command(after_help = "\
Connection profiles:
  Use `--profile NAME` before a subcommand to target a configured profile or built-in `local`.
  Manage profiles with `holon profile add|list|show|check|remove|pair`.
  Profiles are stored in `$HOLON_HOME/profiles.toml` (connection metadata and optional `credentials.json` references only; no secrets).
  Shared Holon Sessions prefer system secure storage by default; opt in to the restricted 0600 file store explicitly (`--session-store file` during `pair`, `[session_store] backend = \"file\"`, or `HOLON_SESSION_STORE=file`).
  Same-user operators and agents with access to the session store share login per profile without copying secrets to env, AgentHome, or workspace.
  Remote examples:
    holon --profile lab agent list
    holon --profile lab agent get <AGENT_ID>
    holon --profile lab tail --agent <AGENT_ID> --include-progress --follow
    holon --profile lab events stream --agent <AGENT_ID> --after-seq 0
    holon --profile lab prompt --agent <AGENT_ID> \"Summarize status\"
    holon --profile lab agent send --from <SENDER> <TARGET> \"Check status\"
    holon --profile lab agent invoke --from <CALLER> --agent <TARGET> \"Run checks\"
    holon --profile lab agent enqueue --agent <TARGET> \"Continue\"
  Single-agent remote commands require an explicit target (`--agent` / `<AGENT_ID>` / `--from`) and never map local defaults or `self`. Local-only modes (`serve`, `daemon start|logs`, `events tail --offline`, `debug prompt --offline`, `debug runtime-db`, `memory-index rebuild`) are rejected before side effects.")]
pub struct Cli {
    /// Request machine-readable JSON output for the selected command
    #[arg(long, global = true)]
    pub json: bool,
    /// Target connection profile from $HOLON_HOME/profiles.toml (or built-in `local`). Must appear before the subcommand.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,
    #[command(subcommand)]
    pub command: Commands,
}

/// How a leaf command relates to the top-level `--json` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonOutputSupport {
    /// The command already writes one JSON/NDJSON payload; `--json` names that intent.
    Native,
    /// The command has `--output auto|json|text`; `--json` selects JSON.
    OutputFormat,
    /// The command has an established `--json` envelope or JSON-versus-human contract.
    Contract,
    /// No JSON contract in this phase; `--json` is a usage error.
    Unsupported,
}

impl JsonOutputSupport {
    pub fn accepts_json(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// Explicit classification for every leaf that is reachable at runtime.
///
/// `None` marks a leaf without a recorded decision. The fallback rejects `--json`,
/// and the completeness test keeps new commands from inheriting it silently.
fn classified_json_output_support(path: &[&str]) -> Option<JsonOutputSupport> {
    use JsonOutputSupport::{Contract, Native, OutputFormat, Unsupported};
    let [head, tail @ ..] = path else {
        return None;
    };
    Some(match (*head, tail) {
        // Interactive or long-running entry points never produce one JSON result.
        ("serve" | "tui", []) => Unsupported,
        // Text-first command; a JSON schema is defined in a later phase.
        ("memory-index", _) => Unsupported,
        ("debug", ["latency" | "prompt"]) => Unsupported,
        ("config", ["credentials", "oauth", ..]) => Unsupported,
        // `--output auto|json|text` families.
        ("docs", _) => OutputFormat,
        ("work-item", ["list"]) => OutputFormat,
        ("agent", ["list" | "tree" | "send" | "invoke" | "invocation" | "enqueue"]) => OutputFormat,
        ("memory", ["search" | "get"]) => OutputFormat,
        ("timer", ["get"]) => OutputFormat,
        ("workspace", ["status" | "switch"]) => OutputFormat,
        ("workspace", ["worktree", "list" | "create" | "remove"]) => OutputFormat,
        ("config", ["connector", "catalog"]) => OutputFormat,
        // Established local `--json` envelopes and JSON-versus-human contracts.
        ("daemon" | "onboard" | "run" | "solve", _) => Contract,
        ("profile", ["add" | "list" | "show" | "check" | "remove" | "pair"]) => Contract,
        ("login" | "whoami" | "logout", []) => Contract,
        ("agent", ["delete" | "deletions"]) => Contract,
        ("inbox", ["sub", "doctor"]) => Contract,
        ("debug", ["runtime-db", ..]) => Contract,
        (
            "debug",
            ["performance"
            | "trace"
            | "scheduler-fixture"
            | "scheduler-recovery"
            | "scheduler-recovery-fixture"
            | "scheduler-restart-fixture"],
        ) => Contract,
        ("models-dev", _) => Contract,
        // Everything else already writes JSON/NDJSON by default.
        (
            "context" | "commands" | "events" | "queue" | "task" | "skills" | "template" | "inbox"
            | "connector" | "config" | "agent" | "timer" | "workspace" | "work-item" | "prompt"
            | "tail" | "transcript" | "control",
            _,
        ) => Native,
        _ => return None,
    })
}

/// Classify the selected leaf command; unclassified leaves reject `--json`.
pub fn json_output_support(path: &[&str]) -> JsonOutputSupport {
    classified_json_output_support(path).unwrap_or(JsonOutputSupport::Unsupported)
}

/// Path of the selected leaf command, for example `["agent", "timezone", "set"]`.
pub fn command_path(matches: &clap::ArgMatches) -> Vec<&str> {
    let mut path = Vec::new();
    let mut current = matches;
    while let Some((name, subcommand)) = current.subcommand() {
        path.push(name);
        current = subcommand;
    }
    path
}

/// Whether the caller passed `--output` on the command line, as opposed to a
/// leaf default such as `--output auto`. Commands that do not declare
/// `--output` at all report `false`.
pub fn output_is_explicit(matches: &clap::ArgMatches) -> bool {
    let mut current = matches;
    loop {
        // `value_source` panics on an id the command never declared, so the
        // lookup is guarded by the non-panicking presence probe.
        if current.try_contains_id("output").unwrap_or(false)
            && current.value_source("output") == Some(clap::parser::ValueSource::CommandLine)
        {
            return true;
        }
        match current.subcommand() {
            Some((_, subcommand)) => current = subcommand,
            None => return false,
        }
    }
}

/// Reject a `--json` request before any handler runs or writes output.
pub fn reject_unsupported_json(path: &[&str], json: bool) -> Result<(), clap::Error> {
    if !json || json_output_support(path).accepts_json() {
        return Ok(());
    }
    Err(clap::Error::raw(
        clap::error::ErrorKind::ArgumentConflict,
        format!(
            "--json is not supported for `{}`; omit --json",
            path.join(" ")
        ),
    ))
}

/// Usage error for `--json` combined with an explicit `--output text`.
pub fn json_output_conflict_error() -> clap::Error {
    clap::Error::raw(
        clap::error::ErrorKind::ArgumentConflict,
        "--json conflicts with `--output text`; use one output format",
    )
}

impl OutputFormatChoice for AgentOutputFormat {
    const JSON: Self = Self::Json;
    const TEXT: Self = Self::Text;
}

impl OutputFormatChoice for DocsOutputFormat {
    const JSON: Self = Self::Json;
    const TEXT: Self = Self::Text;
}

impl OutputFormatChoice for MemoryOutputFormat {
    const JSON: Self = Self::Json;
    const TEXT: Self = Self::Text;
}

impl OutputFormatChoice for TimerOutputFormat {
    const JSON: Self = Self::Json;
    const TEXT: Self = Self::Text;
}

impl OutputFormatChoice for WorkspaceOutputFormat {
    const JSON: Self = Self::Json;
    const TEXT: Self = Self::Text;
}

impl OutputFormatChoice for ConnectorCatalogOutputFormat {
    const JSON: Self = Self::Json;
    const TEXT: Self = Self::Text;
}

/// A `--output auto|json|text` choice shared by the format-selectable commands.
pub trait OutputFormatChoice: Copy + PartialEq {
    const JSON: Self;
    const TEXT: Self;
}

/// Resolve `--output` against a `--json` request.
///
/// `--json` selects JSON unless the caller explicitly asked for text, which is
/// a usage error rather than a silent format change.
pub fn resolve_json_output<F: OutputFormatChoice>(json: bool, output: F) -> Result<F, clap::Error> {
    if !json {
        return Ok(output);
    }
    if output == F::TEXT {
        return Err(json_output_conflict_error());
    }
    Ok(F::JSON)
}

// ---------------------------------------------------------------------------
// Top-level commands
// ---------------------------------------------------------------------------

#[derive(Debug, Subcommand)]
pub enum Commands {
    #[command(about = "Show the declared caller context for this CLI invocation")]
    Context,
    #[command(about = "Show machine-readable CLI command metadata")]
    Commands,
    #[command(
        about = "Manage local connection profiles and device pairing for CLI and TUI",
        after_help = "\
Examples:
  holon profile add server https://server.example.com --credential server-token
  holon profile pair lab
  holon profile check lab
  holon profile list
  holon profile show lab
  holon profile remove lab

Shared session permissions:
  Pairing and OIDC sessions share one user-scoped session store isolated by profile and normalized origin.
  System secure storage is used by default (no silent fallback). Explicit restricted 0600 file fallback is enabled via `--session-store file` on `pair`, `[session_store] backend = \"file\"` in profiles.toml, or `HOLON_SESSION_STORE=file`.
  Same-user operators and agents able to read that session store share login for each profile; credentials are never copied into env vars, AgentHome, or workspace."
    )]
    Profile {
        #[command(subcommand)]
        command: ProfileCommands,
    },
    #[command(
        about = "Sign in to a remote OIDC profile and save a shared Holon Session",
        after_help = "\
Examples:
  holon --profile cloud login
  holon --profile cloud login --device
  holon --profile cloud login --session-store file

Login modes:
  Default (`login`): starts an exclusive 127.0.0.1 ephemeral callback listener and opens the node's Native OIDC login flow in your browser.
  Cross-device (`login --device`): for SSH or headless terminals; displays a same-origin `/device` verification URL and user code to approve in another browser.

Shared session permissions:
  Saved Holon Sessions are isolated per `(profile, normalized_origin, profile_instance_id)` in one user-scoped session store.
  System secure storage is used by default (no silent fallback). Explicit restricted 0600 file storage is enabled via `--session-store file`, `[session_store] backend = \"file\"` in profiles.toml, or `HOLON_SESSION_STORE=file`.
  Same-user CLI, TUI, and agents that can read this session store share login for the selected profile; secrets are never copied into env vars, AgentHome, or workspace.
  `holon --profile <NAME> logout` revokes and clears only the selected profile and does not affect other profiles or static tokens."
    )]
    Login {
        /// Use Holon cross-device browser authorization (for SSH or headless terminals; does not open a browser or bind a port)
        #[arg(long)]
        device: bool,
        /// Explicitly select session storage backend (`system` default; `file` enables restricted 0600 file fallback)
        #[arg(long, value_enum)]
        session_store: Option<SessionStoreArg>,
    },
    #[command(about = "Query the real server identity for the selected profile (default: local)")]
    Whoami,
    #[command(
        about = "Revoke the selected profile's Holon Session remotely and clear its local copy (does not modify static tokens)"
    )]
    Logout,
    #[command(about = "Read versioned embedded Holon operational manuals offline")]
    Docs {
        /// Topic slug (cli, skills, apps, agents, workspace, agent-home, models). Omit to list topics.
        topic: Option<String>,
        /// Output format (`text` or `json`)
        #[arg(long, value_enum, default_value_t = DocsOutputFormat::Text)]
        output: DocsOutputFormat,
    },
    #[command(about = "Interactively set up Holon or print secret-safe onboarding diagnostics")]
    Onboard,
    Serve {
        #[command(flatten)]
        options: ServeOptions,
    },
    Daemon {
        #[command(subcommand)]
        command: DaemonCommands,
    },
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },
    Prompt {
        text: String,
        #[arg(long)]
        agent: Option<String>,
    },
    Tail {
        #[command(flatten)]
        options: crate::tail::TailOptions,
        #[arg(long)]
        agent: Option<String>,
    },
    Transcript {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(about = "Read stable runtime event envelopes")]
    Events {
        #[command(subcommand)]
        command: EventsCommands,
    },
    #[command(about = "Inspect current-incarnation queue dispositions for the target agent")]
    Queue {
        #[command(subcommand)]
        command: QueueCommands,
    },
    Task {
        #[command(subcommand)]
        command: TaskCommands,
    },
    #[command(name = "work-item")]
    WorkItem {
        #[command(subcommand)]
        command: WorkItemCommands,
    },
    #[command(about = "Search runtime memory sources and fetch bounded content (read-only)")]
    Memory {
        #[command(subcommand)]
        command: MemoryCommands,
    },
    #[command(name = "memory-index", about = "Manage the local memory search index")]
    MemoryIndex {
        #[command(subcommand)]
        command: MemoryIndexCommands,
    },
    #[command(
        about = "Create, list, get, edit, pause, resume, or cancel timers",
        args_conflicts_with_subcommands = true
    )]
    Timer {
        #[command(subcommand)]
        command: Option<TimerCommands>,
        #[command(flatten)]
        legacy: LegacyTimerCreateArgs,
    },
    #[command(about = "Deprecated: use `holon agent start|stop|abort [agent-id]`")]
    Control {
        action: ControlCommandAction,
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(alias = "agents")]
    Agent {
        #[command(subcommand)]
        command: Option<AgentCommands>,
    },
    #[command(about = "Read and acknowledge an agent's inbox")]
    Inbox {
        #[command(subcommand)]
        command: InboxCommands,
    },
    #[command(
        visible_alias = "mcp",
        about = "Discover and invoke host-managed connector tools"
    )]
    Connector {
        #[command(subcommand)]
        command: ConnectorCommands,
    },
    Skills {
        #[command(subcommand)]
        command: SkillsCommands,
    },
    #[command(about = "Read-only Agent template catalog queries")]
    Template {
        #[command(subcommand)]
        command: TemplateCommands,
    },
    Run {
        text: String,
        #[arg(
            long = "authority-class",
            alias = "trust",
            default_value = "operator-instruction"
        )]
        authority_class: AuthorityClass,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long, requires = "agent")]
        create_agent: bool,
        #[arg(long, requires = "create_agent")]
        template: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        max_turns: Option<u64>,
        #[arg(long)]
        no_wait_for_tasks: bool,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        workspace_root: Option<PathBuf>,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    Solve {
        #[arg(value_name = "REF")]
        target_ref: String,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        template: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        max_turns: Option<u64>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        timeout_seconds: Option<u64>,
        #[arg(
            long = "authority-class",
            alias = "trust",
            default_value = "operator-instruction"
        )]
        authority_class: AuthorityClass,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        workspace_root: Option<PathBuf>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommands,
    },
    #[command(
        about = "Launch the terminal operator console for local or remote Holon runtimes",
        after_help = "\
Examples:
  holon tui
  holon --profile local tui
  holon --profile lab tui
  holon tui --connect http://127.0.0.1:7878 --token-file ~/.config/holon/remote.token   # SSH tunnel / legacy direct

Compatibility:
  Explicit `--profile NAME` (including `local`) is mutually exclusive with `--connect`, `--token`, `--token-file`, and `--token-profile`.
  Legacy direct mode (`--connect`) accepts exactly one of `--token`, `--token-file`, or `--token-profile`."
    )]
    Tui {
        /// Select an agent for this session only (including later switches); do not update remembered selection.
        #[arg(long, value_name = "AGENT_ID")]
        agent: Option<String>,
        #[arg(long)]
        no_alt_screen: bool,
        #[arg(long)]
        connect: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        token_profile: Option<String>,
    },
    Debug {
        #[command(subcommand)]
        command: DebugCommands,
    },
    #[command(
        name = "models-dev",
        about = "models.dev snapshot refresh, validation, and audit"
    )]
    ModelsDev {
        #[command(subcommand)]
        command: ModelsDevCommands,
    },
}

// ---------------------------------------------------------------------------
// Shared enums / args structs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SessionStoreArg {
    /// System secure storage (macOS Keychain / Linux Secret Service; default).
    System,
    /// Explicitly opt in to restricted 0600 file storage (`$HOLON_HOME/sessions.json`).
    File,
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommands {
    /// Add a named remote connection profile (stores connection metadata and optional credential reference only)
    Add {
        /// Profile name (built-in `local` cannot be overwritten)
        name: String,
        /// Target origin URL (`https://host[:port]` or `http://host[:port]`; no path prefix, userinfo, query, or fragment)
        url: String,
        /// Optional static token credential profile name in `$HOLON_HOME/credentials.json`
        #[arg(long, value_name = "CREDENTIAL_PROFILE")]
        credential: Option<String>,
    },
    /// List built-in `local` and configured connection profiles offline
    List,
    /// Show metadata for one connection profile offline (never prints secrets)
    Show {
        /// Profile name (including built-in `local`)
        name: String,
    },
    /// Probe the selected target's connectivity, authentication, and capabilities without starting a local daemon
    Check {
        /// Profile name (including built-in `local`)
        name: String,
    },
    /// Remove a configured connection profile and clear its local session (never deletes shared credentials)
    Remove {
        /// Profile name (built-in `local` cannot be removed)
        name: String,
    },
    /// Pair a new connection profile from a hidden pairing link (`<origin>/login#pair=<ticket>`)
    Pair {
        /// New profile name (must not already exist; built-in `local` is reserved)
        name: String,
        /// Explicitly select session storage backend (`system` default; `file` enables restricted 0600 file fallback)
        #[arg(long, value_enum)]
        session_store: Option<SessionStoreArg>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DocsOutputFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq, ValueEnum)]
pub enum ControlCommandAction {
    /// Start the agent.
    Start,
    /// Stop the agent.
    Stop,
    /// Abort the agent.
    Abort,
}

impl ControlCommandAction {
    /// Convert to a `ControlAction`, returning `None` for `Abort`.
    pub fn as_control_action(&self) -> Option<crate::types::ControlAction> {
        match self {
            Self::Start => Some(crate::types::ControlAction::Start),
            Self::Stop => Some(crate::types::ControlAction::Stop),
            Self::Abort => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ServeAccess {
    Local,
    Tunnel,
    /// Run a preconfigured Cloudflare Named Tunnel (not Quick Tunnels).
    Cloudflare,
    Lan,
    Tailnet,
}

#[derive(Debug, Clone, Args)]
pub struct ServeOptions {
    /// Discard all inherited serve options before applying explicit inputs.
    #[arg(long)]
    pub reset_serve_options: bool,
    #[arg(long, value_enum)]
    pub access: Option<ServeAccess>,
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long)]
    pub listen: Option<String>,
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    pub port: Option<u16>,
    #[arg(long)]
    pub advertise: Option<String>,
    /// Connector token file for a preconfigured Cloudflare Named Tunnel.
    #[arg(long)]
    pub cloudflare_token_file: Option<PathBuf>,
    #[arg(long)]
    pub token: Option<String>,
    #[arg(long)]
    pub token_file: Option<PathBuf>,
    #[arg(long)]
    pub web_dist: Option<PathBuf>,
    /// Enable authorized Finder operations on the macOS daemon host.
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub desktop_integration: Option<bool>,
    /// Enable desktop integration only when no saved or legacy serve options exist.
    #[arg(long, conflicts_with = "reset_serve_options")]
    pub desktop_integration_if_unconfigured: bool,
}

// ---------------------------------------------------------------------------
// Subcommand enums
// ---------------------------------------------------------------------------

#[derive(Debug, Subcommand)]
pub enum DaemonCommands {
    Start {
        #[command(flatten)]
        options: ServeOptions,
        #[arg(long, env = "HOLON_DAEMON_START_TIMEOUT_SECS", value_parser = clap::value_parser!(u64).range(1..=86400))]
        start_timeout: Option<u64>,
    },
    Stop,
    #[command(hide = true)]
    PrepareUpdate,
    Status,
    /// Read the last startup quarantine report, or explicitly retry one quarantined agent.
    Quarantine {
        /// Contact the running daemon to retry this agent's normal constructor.
        #[arg(long, value_name = "AGENT")]
        retry: Option<String>,
    },
    /// Validate that this binary can start against the existing runtime library.
    ///
    /// Read-only by default: it parses configuration, resolves effective paths,
    /// opens the existing runtime database with `SQLITE_OPEN_READ_ONLY` and
    /// `PRAGMA query_only=1`, and verifies the schema ledger, storage domains,
    /// agent registry, quarantine report, and persisted input-evidence snapshot
    /// metadata. It never creates a missing database, migrates, initializes
    /// storage domains, materializes workspace/identity rows, normalizes wakes
    /// or queues, or appends audit events.
    ///
    /// `--migrate` performs the real schema migration and backfills on an
    /// explicitly selected copy or maintenance window. It refuses before
    /// opening the database unless it holds the maintenance lease and the
    /// control socket is not live, then runs the same read-only validation.
    ValidateStartup {
        /// Apply the real migration and backfills (requires the daemon stopped).
        #[arg(long)]
        migrate: bool,
    },
    Restart {
        #[command(flatten)]
        options: ServeOptions,
        #[arg(long, env = "HOLON_DAEMON_START_TIMEOUT_SECS", value_parser = clap::value_parser!(u64).range(1..=86400))]
        start_timeout: Option<u64>,
    },
    Logs {
        #[arg(long, default_value_t = 80)]
        tail: usize,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommands {
    Get {
        key: String,
    },
    Set {
        key: String,
        /// New value for the key; omit it only when using `--file` with the
        /// `auth` key.
        #[arg(required_unless_present = "file")]
        value: Option<String>,
        /// Path to a JSON file holding a complete, valid `auth` section
        /// (`mode` + `oidc` + optional `session`); only the `auth` key
        /// supports this atomic migration form.
        #[arg(long, value_name = "PATH", conflicts_with = "value")]
        file: Option<PathBuf>,
    },
    Unset {
        key: String,
    },
    Providers {
        #[command(subcommand)]
        command: ConfigProviderCommands,
    },
    /// Manage credential profiles through the local daemon (except local OAuth).
    Credentials {
        /// Maintain the local store only, with the daemon stopped. Not valid for OAuth.
        #[arg(long)]
        offline: bool,
        #[command(subcommand)]
        command: ConfigCredentialCommands,
    },
    /// Manage connector instances and bindings through the running daemon.
    ///
    /// JSON responses identify connectors by `connector_id`.
    #[command(visible_alias = "mcp")]
    Connector {
        #[command(subcommand)]
        command: ConfigConnectorCommands,
    },
    Models {
        #[command(subcommand)]
        command: ConfigModelCommands,
    },
    #[command(
        name = "model-providers",
        about = "List resolved model providers with availability and media capability"
    )]
    ModelProviders {
        #[command(subcommand)]
        command: ConfigModelProviderCommands,
    },
    #[command(about = "Inspect or rewrite legacy model selections as canonical route refs")]
    MigrateModelRoutes {
        #[arg(
            long,
            help = "Persist the migration after a complete successful preflight"
        )]
        write: bool,
    },
    List,
    Schema,
    #[command(
        name = "web-providers",
        about = "List effective WebSearch and WebFetch providers as JSON"
    )]
    WebProviders,
    Doctor,
}

#[derive(Debug, Subcommand)]
pub enum ConfigProviderCommands {
    /// Manage non-sensitive static headers without replacing provider settings.
    Headers {
        #[command(subcommand)]
        command: ConfigProviderHeaderCommands,
    },
    Set {
        provider: String,
        #[arg(long)]
        transport: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long, default_value = "none")]
        credential_source: String,
        #[arg(long, default_value = "none")]
        credential_kind: String,
        #[arg(long)]
        credential_env: Option<String>,
        #[arg(long)]
        credential_profile: Option<String>,
        #[arg(long)]
        credential_external: Option<String>,
    },
    Get {
        provider: String,
    },
    List,
    Remove {
        provider: String,
    },
    Doctor {
        provider: String,
    },
}

#[derive(Subcommand)]
pub enum ConfigProviderHeaderCommands {
    Set {
        provider: String,
        #[arg(long)]
        endpoint: Option<String>,
        #[arg(
            long = "header",
            required = true,
            help = "Non-sensitive NAME=VALUE (repeatable; visible in shell history/process args)"
        )]
        headers: Vec<String>,
    },
    Unset {
        provider: String,
        #[arg(long)]
        endpoint: Option<String>,
        #[arg(long = "name", required = true)]
        names: Vec<String>,
    },
}

impl std::fmt::Debug for ConfigProviderHeaderCommands {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Set {
                provider,
                endpoint,
                headers,
            } => f
                .debug_struct("SetProviderHeaders")
                .field("provider", provider)
                .field("endpoint", endpoint)
                .field("header_count", &headers.len())
                .finish(),
            Self::Unset {
                provider,
                endpoint,
                names,
            } => f
                .debug_struct("UnsetProviderHeaders")
                .field("provider", provider)
                .field("endpoint", endpoint)
                .field("header_count", &names.len())
                .finish(),
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ConfigConnectorCommands {
    /// Register or update an instance without changing its bindings.
    #[command(group(
        ArgGroup::new("transport")
            .required(true)
            .args(["mcp_stdio", "mcp_http", "openapi", "graphql", "jsonrpc", "package"])
    ))]
    Add {
        connector_id: String,
        #[arg(long, visible_alias = "stdio", value_name = "PROGRAM")]
        mcp_stdio: Option<String>,
        #[arg(long, visible_alias = "http", value_name = "URL")]
        mcp_http: Option<String>,
        /// Install from a catalog package pinned as ID@VERSION (stage 2 of #5351).
        #[arg(long, value_name = "ID@VERSION")]
        package: Option<String>,
        /// Package store the --package reference lives in (custom imports use custom).
        #[arg(long, value_enum, requires = "package", default_value = "official")]
        source: ConnectorPackageSourceArg,
        /// Typed configuration key=value for an MCP stdio package (validated against the package manifest).
        #[arg(long = "config", requires = "package", value_name = "KEY=VALUE")]
        config: Vec<String>,
        #[arg(long, value_name = "URL")]
        openapi: Option<String>,
        #[arg(long, value_name = "URL")]
        graphql: Option<String>,
        #[arg(long, value_name = "URL")]
        jsonrpc: Option<String>,
        #[arg(long, value_name = "URL_OR_PATH", conflicts_with_all = ["mcp_stdio", "mcp_http", "graphql", "package"])]
        schema_url: Option<String>,
        /// Non-sensitive static HTTP header (OpenAPI only).
        #[arg(long = "header", requires = "openapi", value_name = "KEY=VALUE")]
        headers: Vec<String>,
        /// Save the connector without enabling it.
        #[arg(long)]
        disabled: bool,
        /// A short description for the connector catalog.
        #[arg(long)]
        description: Option<String>,
        #[arg(long = "arg", requires = "mcp_stdio", allow_hyphen_values = true)]
        args: Vec<String>,
        #[arg(long, requires = "mcp_stdio", value_name = "KEY=TEMPLATE")]
        env: Vec<String>,
        #[arg(long)]
        credential: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        min_poll_interval_ms: Option<u64>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        connect_timeout_ms: Option<u64>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        request_timeout_ms: Option<u64>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        close_timeout_ms: Option<u64>,
        #[arg(long, value_name = "SECONDS", conflicts_with_all = ["openapi", "graphql", "jsonrpc"])]
        idle_ttl_secs: Option<u64>,
        #[arg(long, value_enum, conflicts_with_all = ["openapi", "graphql", "jsonrpc"])]
        session_scope: Option<ConnectorSessionScope>,
        #[arg(long = "exclusive-key", value_name = "KEY", conflicts_with_all = ["openapi", "graphql", "jsonrpc"])]
        exclusive_keys: Vec<String>,
    },
    /// Ask the daemon to refresh connector schemas outside the session pool.
    Sync {
        connector_id: Option<String>,
    },
    /// List connector instances without credentials, arguments or environment values.
    List,
    /// Show a connector instance and its bindings.
    Show {
        connector_id: String,
    },
    Enable {
        connector_id: String,
    },
    Disable {
        connector_id: String,
    },
    /// Explicitly approve (or revoke) launching the declared command of an MCP stdio package instance.
    ApproveLaunch {
        connector_id: String,
        /// Revoke launch approval and evict active pooled sessions.
        #[arg(long)]
        revoke: bool,
    },
    /// Delete an instance and all of its bindings.
    Remove {
        connector_id: String,
    },
    /// Grant connector-wide access for an agent (access allows using declared tools/events; subscriptions are managed separately via `holon inbox sub`).
    Bind {
        #[command(flatten)]
        target: ConnectorBindingTarget,
        /// Deprecated compatibility flag; connector access is connector-wide and no longer filters individual tools.
        #[arg(long = "tool")]
        tools: Vec<String>,
        /// Deprecated compatibility flag; connector access is connector-wide and no longer filters individual events.
        #[arg(long = "event")]
        events: Vec<String>,
        /// Deprecated compatibility flag; advisory event hints do not gate subscriptions.
        #[arg(
            long = "allow-arg",
            requires = "events",
            value_name = "KEY=JSON_OR_STRING"
        )]
        allow_args: Vec<String>,
        /// Deprecated compatibility flag; event delivery modes are negotiated from the MCP server descriptor.
        #[arg(long = "delivery", requires = "events", value_parser = ["poll", "stream", "push"])]
        delivery: Vec<String>,
    },
    /// Revoke connector-wide access for an agent; fail if wildcard ('*') access still covers the agent.
    Unbind {
        #[command(flatten)]
        target: ConnectorBindingTarget,
        /// Deprecated; connector access is connector-wide, so passing --tool is rejected (omit to revoke access).
        #[arg(long = "tool")]
        tools: Vec<String>,
        /// Deprecated; connector access is connector-wide, so passing --event is rejected (omit to revoke access).
        #[arg(long = "event")]
        events: Vec<String>,
    },
    /// Materialize legacy connector bindings into canonical connectors.access on disk (idempotent).
    Normalize,
    /// List connector packages published in the catalog (reads the catalog origin).
    Catalog {
        /// Restrict the listing to one connector package id.
        #[arg(long)]
        id: Option<String>,
        /// Restrict the listing to connectors tagged with an exact category slug.
        #[arg(long, value_name = "SLUG")]
        category: Option<String>,
        /// Output format (`auto`, `json`, or `text`).
        #[arg(long, value_enum, default_value_t = ConnectorCatalogOutputFormat::Auto)]
        output: ConnectorCatalogOutputFormat,
    },
    /// Download and verify a catalog package into the local package store.
    Install {
        /// Connector package id from the catalog.
        id: String,
        /// Exact package version; defaults to the latest catalog version.
        #[arg(long)]
        version: Option<String>,
    },
    /// Import a custom OpenAPI 3 document into the custom package store (stage 3 of #5351).
    #[command(group(
        ArgGroup::new("import_input")
            .required(true)
            .args(["file", "stdin", "url"])
    ))]
    Import {
        /// Package id to register the imported copy under.
        id: String,
        /// Exact package version for the imported copy.
        #[arg(long)]
        version: String,
        /// Base URL the connector targets; must match the document's first server when present.
        #[arg(long, value_name = "BASE_URL")]
        base_url: String,
        /// Import the OpenAPI document from a local file.
        #[arg(long, value_name = "PATH")]
        file: Option<String>,
        /// Import an OpenAPI document pasted on stdin.
        #[arg(long)]
        stdin: bool,
        /// Import the OpenAPI document from an anonymous HTTPS URL (no redirects, no credentials).
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Display name recorded in the package; defaults to the document's info.title.
        #[arg(long)]
        name: Option<String>,
        /// Short summary recorded in the package; defaults to info.description.
        #[arg(long)]
        summary: Option<String>,
        /// Authentication the package requires (custom packages: none or bearer).
        #[arg(long, value_parser = ["none", "bearer"], default_value = "none")]
        auth: String,
    },
    /// Export an installed package's secret-free definition files for contribution.
    Export {
        /// Installed connector package id.
        id: String,
        /// Exact installed package version.
        #[arg(long)]
        version: String,
        /// Package store the version lives in (contribution exports come from custom).
        #[arg(long, value_enum, default_value = "custom")]
        source: ConnectorPackageSourceArg,
        /// Directory to write the exported files into; must not exist yet.
        #[arg(long, value_name = "DIR")]
        out: String,
    },
    /// List locally installed connector packages (no network access).
    Installed,
    /// Remove an installed package once no instance references it.
    Uninstall {
        id: String,
        /// Exact installed package version.
        #[arg(long)]
        version: String,
        /// Package store the version lives in.
        #[arg(long, value_enum, default_value = "official")]
        source: ConnectorPackageSourceArg,
    },
    /// Show the upgrade diff for a package-backed instance; commit with --confirm.
    Upgrade {
        connector_id: String,
        /// Target package version; omit with --latest to use the newest catalog version.
        #[arg(long)]
        to: Option<String>,
        /// Switch to the latest catalog version.
        #[arg(long)]
        latest: bool,
        /// Commit the switch (without it, the request only stages, verifies, and shows the diff).
        #[arg(long)]
        confirm: bool,
        /// Optional assertion of the destination base URL.
        #[arg(long, value_name = "BASE_URL")]
        confirm_target: Option<String>,
        /// Optional assertion of the destination auth type.
        #[arg(long, value_name = "AUTH_TYPE")]
        confirm_auth: Option<String>,
        /// Credential profile to attach (required when the target needs bearer auth and none is set).
        #[arg(long)]
        credential: Option<String>,
        /// Confirm one new operation an existing binding would cover; repeat per operation.
        #[arg(long = "allow-operation", value_name = "OPERATION_ID")]
        allow_operations: Vec<String>,
        /// Required for MCP packages when the declared command or args change.
        #[arg(long, value_name = "COMMAND")]
        confirm_command: Option<String>,
        /// Required for MCP packages when the declared command or args change; repeat once per target argument in exact order.
        #[arg(
            long = "confirm-arg",
            requires = "confirm_command",
            allow_hyphen_values = true,
            value_name = "ARG"
        )]
        confirm_args: Vec<String>,
        /// Required for MCP packages when requested permissions change; repeat per target permission.
        #[arg(long = "confirm-permission", value_name = "PERMISSION")]
        confirm_permissions: Vec<String>,
        /// Required for MCP packages when credential slots or env mappings change.
        #[arg(long)]
        confirm_credentials: bool,
        /// Required for MCP packages when command/args, credential mapping, or permissions change with active bindings; repeat per agent_id.
        #[arg(long = "confirm-binding", value_name = "AGENT_ID")]
        confirm_bindings: Vec<String>,
        /// Optional updated typed config KEY=VALUE for MCP stdio packages.
        #[arg(long = "config", value_name = "KEY=VALUE")]
        config: Vec<String>,
    },
    /// Switch a package-backed instance back to an installed older version.
    Rollback {
        connector_id: String,
        /// Installed package version to switch back to.
        #[arg(long)]
        to: String,
        /// Commit the switch (without it, the request only verifies and shows the diff).
        #[arg(long)]
        confirm: bool,
        /// Optional assertion of the destination base URL.
        #[arg(long, value_name = "BASE_URL")]
        confirm_target: Option<String>,
        /// Optional assertion of the destination auth type.
        #[arg(long, value_name = "AUTH_TYPE")]
        confirm_auth: Option<String>,
        /// Credential profile to attach (required when the target needs bearer auth and none is set).
        #[arg(long)]
        credential: Option<String>,
        /// Confirm one new operation an existing binding would cover; repeat per operation.
        #[arg(long = "allow-operation", value_name = "OPERATION_ID")]
        allow_operations: Vec<String>,
        /// Required for MCP packages when the declared command or args change.
        #[arg(long, value_name = "COMMAND")]
        confirm_command: Option<String>,
        /// Required for MCP packages when the declared command or args change; repeat once per target argument in exact order.
        #[arg(
            long = "confirm-arg",
            requires = "confirm_command",
            allow_hyphen_values = true,
            value_name = "ARG"
        )]
        confirm_args: Vec<String>,
        /// Required for MCP packages when requested permissions change; repeat per target permission.
        #[arg(long = "confirm-permission", value_name = "PERMISSION")]
        confirm_permissions: Vec<String>,
        /// Required for MCP packages when credential slots or env mappings change.
        #[arg(long)]
        confirm_credentials: bool,
        /// Required for MCP packages when command/args, credential mapping, or permissions change with active bindings; repeat per agent_id.
        #[arg(long = "confirm-binding", value_name = "AGENT_ID")]
        confirm_bindings: Vec<String>,
        /// Optional updated typed config KEY=VALUE for MCP stdio packages.
        #[arg(long = "config", value_name = "KEY=VALUE")]
        config: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum ConnectorCatalogOutputFormat {
    Auto,
    Json,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum ConnectorPackageSourceArg {
    Official,
    Custom,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCredentialCommands {
    Set {
        profile: String,
        #[arg(long)]
        kind: String,
        #[arg(long, conflicts_with = "material")]
        stdin: bool,
        #[arg(
            long,
            help = "Raw credential material (not recommended for secrets; prefer --stdin to avoid shell history/process args leakage)."
        )]
        material: Option<String>,
        #[arg(long)]
        username: Option<String>,
        #[arg(long, help = "Prefer --fields-json-stdin for secrets")]
        password: Option<String>,
        #[arg(long = "field", value_name = "NAME=VALUE")]
        fields: Vec<String>,
        #[arg(long, conflicts_with_all = ["stdin", "material", "username", "password", "fields", "headers"])]
        fields_json_stdin: bool,
        /// Validate Basic or named fields against an installed official package; store values only (requires --offline and piped --fields-json-stdin).
        #[arg(long, value_name = "ID@VERSION", requires = "fields_json_stdin")]
        package: Option<String>,
        /// Confirm a legacy manual HTTP mapping without a controlling terminal prompt (replaces the interactive prompt only; not an authorization or identity grant).
        #[arg(long, requires = "fields_json_stdin")]
        confirm_binding: bool,
        #[arg(long = "header", value_name = "NAME=TEMPLATE")]
        headers: Vec<String>,
    },
    /// Explicitly import a token from GitHub CLI into the Holon credential store.
    Import {
        profile: String,
        #[arg(long, value_parser = ["gh"])]
        from: String,
        #[arg(long, default_value = "github.com")]
        hostname: String,
    },
    /// Authorize a Holon credential profile for an MCP server using OAuth2.
    Oauth {
        #[command(subcommand)]
        command: ConfigCredentialOauthCommands,
    },
    List,
    Remove {
        profile: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigModelCommands {
    /// List resolved models (JSON array of ProviderModelEntry)
    List {
        /// Restrict to one provider id from `config model-providers list`
        #[arg(long)]
        provider: Option<String>,
        /// Restrict to models callable for this media operation
        #[arg(long, value_name = "view_image|generate_image")]
        operation: Option<ModelOperationArg>,
        /// Include models that are not selectable (diagnostic view)
        #[arg(
            long,
            help = "Include non-selectable models (equivalent to include_unavailable=true)"
        )]
        all: bool,
    },
    Refresh {
        #[arg(long)]
        provider: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigModelProviderCommands {
    /// List resolved model providers (mirrors the ListModelProviders tool)
    List {
        /// Restrict to providers with a selectable model for this media operation
        #[arg(long, value_name = "view_image|generate_image")]
        operation: Option<ModelOperationArg>,
        /// Include unavailable providers (equivalent to include_unavailable=true)
        #[arg(
            long,
            help = "Include unavailable providers (equivalent to include_unavailable=true)"
        )]
        all: bool,
    },
}

/// `--operation` values shared by the model listing commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ModelOperationArg {
    #[value(name = "view_image")]
    ViewImage,
    #[value(name = "generate_image")]
    GenerateImage,
}

impl ModelOperationArg {
    pub fn into_media_operation(self) -> MediaOperation {
        match self {
            Self::ViewImage => MediaOperation::ViewImage,
            Self::GenerateImage => MediaOperation::GenerateImage,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum WorkspaceCommands {
    /// Repair a single unreferenced legacy workspace registration through the daemon.
    Repair { path: PathBuf },
    /// List workspace bindings or the visible daemon registry without changing state
    List {
        /// Show this agent's bindings and active workspace (default: current agent)
        #[arg(long, value_name = "ID", conflicts_with = "all")]
        agent: Option<String>,
        /// Show all visible registrations, including unbound workspaces
        #[arg(long)]
        all: bool,
    },
    Attach {
        #[arg(long)]
        agent: Option<String>,
        path: PathBuf,
    },
    Exit {
        #[arg(long)]
        agent: Option<String>,
        /// Resume control turns in verified AgentHome without resuming pending project work.
        #[arg(long)]
        confirm_agent_home_recovery: bool,
    },
    Detach {
        #[arg(long)]
        agent: Option<String>,
        workspace_id: String,
    },
    /// Preview or archive stale worktree registrations for one workspace.
    Reconcile {
        workspace_id: String,
        /// Recheck live evidence and archive eligible registrations.
        #[arg(long)]
        apply: bool,
    },
    /// Show the target agent's workspace state (bindings, active projection, worktrees, non-exclusive usage)
    Status {
        /// Target agent (agent mode: defaults to the caller itself)
        #[arg(long, value_name = "ID")]
        agent: Option<String>,
        /// Include historical soft-deleted (`removed`) execution-root tombstones
        #[arg(long)]
        include_removed: bool,
        /// Inspect live per-worktree working-tree dirty state (`git status`)
        #[arg(long)]
        git_status: bool,
        /// Bypass the host's short-lived read-only Git display cache
        #[arg(long)]
        refresh: bool,
        /// Output format
        #[arg(long, value_enum, default_value_t = WorkspaceOutputFormat::Auto)]
        output: WorkspaceOutputFormat,
    },
    /// Switch the target agent's active workspace projection (writes are non-exclusive; concurrent writers can interfere, use `holon workspace worktree create` for isolation)
    Switch {
        /// Target agent (agent mode: defaults to the caller itself)
        #[arg(long, value_name = "ID")]
        agent: Option<String>,
        /// Switch by workspace id (use `agent_home` for the agent home workspace)
        #[arg(
            long,
            value_name = "ID",
            conflicts_with_all = &["execution_root_id", "path"]
        )]
        workspace_id: Option<String>,
        /// Switch by registered execution root id
        #[arg(
            long,
            value_name = "ID",
            conflicts_with_all = &["workspace_id", "path"]
        )]
        execution_root_id: Option<String>,
        /// Switch by absolute path inside an attached workspace or registered worktree
        #[arg(
            long,
            value_name = "DIR",
            conflicts_with_all = &["workspace_id", "execution_root_id"]
        )]
        path: Option<PathBuf>,
        /// Optional working directory inside the selected execution root
        #[arg(long, value_name = "DIR")]
        cwd: Option<PathBuf>,
        /// Non-exclusive usage intent (`read` or `write`); concurrent writers share the root and can interfere—create a separate worktree when isolation matters
        #[arg(long, value_enum)]
        intent: Option<crate::types::WorkspaceUsageIntent>,
        /// Exclusivity flag (`false` explicitly requests non-exclusive semantics; `true` is rejected before mutation)
        #[arg(long, value_name = "BOOL")]
        exclusive: Option<bool>,
        /// Legacy compatibility option (`shared_read` stays read-only; `exclusive_write` is rejected before mutation)
        #[arg(long, value_enum, hide = true)]
        access_mode: Option<crate::types::execution_types::WorkspaceAccessMode>,
        /// Output format
        #[arg(long, value_enum, default_value_t = WorkspaceOutputFormat::Auto)]
        output: WorkspaceOutputFormat,
    },
    /// Managed worktree operations for the target agent (use separate worktrees when filesystem isolation from concurrent writers matters)
    Worktree {
        #[command(subcommand)]
        command: WorktreeCommands,
    },
}

#[derive(Debug, Subcommand)]
pub enum WorktreeCommands {
    /// Show the worktree task summary for the target agent
    List {
        /// Target agent (agent mode: defaults to the caller itself)
        #[arg(long, value_name = "ID")]
        agent: Option<String>,
        /// Output format
        #[arg(long, value_enum, default_value_t = WorkspaceOutputFormat::Auto)]
        output: WorkspaceOutputFormat,
    },
    /// Create or safely reuse a managed worktree
    Create {
        /// Target agent (agent mode: defaults to the caller itself)
        #[arg(long, value_name = "ID")]
        agent: Option<String>,
        /// Attached workspace that owns the worktree
        #[arg(long, value_name = "ID")]
        workspace_id: String,
        /// Branch to check out in the new worktree
        #[arg(long, value_name = "NAME")]
        branch: String,
        /// Starting ref for the new worktree
        #[arg(long, value_name = "REF")]
        base_ref: String,
        /// Descriptive label for the worktree registration
        #[arg(long, value_name = "LABEL")]
        label: Option<String>,
        /// Explicit absolute worktree path
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,
        /// Do not activate the new worktree after creation
        #[arg(long)]
        no_activate: bool,
        /// Policy when the branch already has a live worktree
        #[arg(long, value_enum)]
        on_existing: Option<CreateWorktreeOnExistingArg>,
        /// Output format
        #[arg(long, value_enum, default_value_t = WorkspaceOutputFormat::Auto)]
        output: WorkspaceOutputFormat,
    },
    /// Remove a registered worktree for the target agent
    Remove {
        /// Target agent (agent mode: defaults to the caller itself)
        #[arg(long, value_name = "ID")]
        agent: Option<String>,
        /// Remove by registered execution root id
        #[arg(long, value_name = "ID", conflicts_with = "path")]
        execution_root_id: Option<String>,
        /// Remove by registered worktree path; relative paths resolve from the CLI working directory
        #[arg(long, value_name = "DIR", conflicts_with = "execution_root_id")]
        path: Option<PathBuf>,
        /// Return target when removing the active root (id, `canonical`, `agent_home`, or path)
        #[arg(long, value_name = "ID|PATH")]
        return_to: Option<String>,
        /// Branch policy after removal
        #[arg(long, value_enum)]
        branch_policy: Option<RemoveWorktreeBranchPolicyArg>,
        /// Comparison ref for `delete-if-merged`
        #[arg(long, value_name = "REF")]
        merged_into: Option<String>,
        /// Output format
        #[arg(long, value_enum, default_value_t = WorkspaceOutputFormat::Auto)]
        output: WorkspaceOutputFormat,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum WorkspaceOutputFormat {
    /// Compact JSON for non-TTY or agent-mode invocations; human text otherwise
    Auto,
    /// JSON matching the HTTP control-plane payloads
    Json,
    /// Human-readable summary
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CreateWorktreeOnExistingArg {
    /// Reuse the one unambiguous live worktree without resetting it
    Reuse,
    /// Reject creation when a live worktree already exists
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RemoveWorktreeBranchPolicyArg {
    /// Keep the branch after worktree removal
    Keep,
    /// Delete the branch only when its commits are merged
    DeleteIfMerged,
}

#[derive(Debug, Subcommand)]
pub enum TaskCommands {
    List {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        agent: Option<String>,
    },
    Run {
        summary: String,
        #[arg(long)]
        cmd: String,
        #[arg(long)]
        workdir: Option<String>,
        #[arg(long)]
        shell: Option<String>,
        #[arg(long)]
        login: Option<bool>,
        #[arg(long)]
        tty: bool,
        #[arg(long)]
        yield_time_ms: Option<u64>,
        #[arg(long)]
        max_output_tokens: Option<u64>,
        #[arg(long)]
        agent: Option<String>,
    },
    Status {
        task_id: String,
        #[arg(long)]
        agent: Option<String>,
    },
    Input {
        task_id: String,
        #[arg(long)]
        text: String,
        #[arg(long)]
        agent: Option<String>,
    },
    Stop {
        task_id: String,
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EventPageOrderCli {
    Asc,
    Desc,
}

impl std::fmt::Display for EventPageOrderCli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Asc => f.write_str("asc"),
            Self::Desc => f.write_str("desc"),
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum QueueCommands {
    /// List pending queue entries in dispatch order (metadata only).
    Messages {
        #[arg(long)]
        agent: String,
        #[arg(long, value_enum)]
        priority: Option<PriorityFilter>,
        #[arg(long)]
        origin_kind: Option<String>,
        #[arg(long)]
        created_before: Option<String>,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u16>,
    },
    /// Inspect one pending queue message with diagnostics.
    Inspect {
        #[arg(long)]
        agent: String,
        message_id: String,
    },
    /// Promote a pending message to the head of the `next` class.
    Promote {
        #[arg(long)]
        agent: String,
        message_id: String,
    },
    /// Request safe-point injection into the currently open turn.
    Inject {
        #[arg(long)]
        agent: String,
        message_id: String,
        #[arg(long)]
        expected_turn_id: Option<String>,
    },
    /// Discard a pending message (operator input requires --confirm).
    Discard {
        #[arg(long)]
        agent: String,
        message_id: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        confirm: bool,
    },
    Dispositions {
        #[arg(long)]
        agent: String,
        #[arg(long, value_enum)]
        disposition: Option<QueueDispositionFilter>,
        #[arg(long)]
        include_acknowledged: bool,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u16>,
    },
    DeadLetter {
        #[command(subcommand)]
        command: DeadLetterCommands,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum QueueDispositionFilter {
    Degraded,
    DeadLettered,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PriorityFilter {
    Interject,
    Next,
    Normal,
    Background,
}

#[derive(Debug, Subcommand)]
pub enum DeadLetterCommands {
    Ack {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        incarnation: u64,
        message_id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum EventsCommands {
    #[command(
        about = "Fetch a bounded page of stable event envelopes",
        long_about = "Fetch a bounded page of stable runtime event envelopes.\n\nThe stable fields are the event envelope fields emitted by the API, including sequence, identity, timestamps, provenance metadata, and full event payloads. Display-level filtering belongs in clients; this command returns raw event envelopes."
    )]
    Tail {
        #[arg(long)]
        before_seq: Option<u64>,
        #[arg(long)]
        after_seq: Option<u64>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long, value_enum, default_value_t = EventPageOrderCli::Desc)]
        order: EventPageOrderCli,
        #[arg(long)]
        agent: Option<String>,
        #[arg(
            long,
            help = "Read directly from the local runtime database without requiring a running daemon"
        )]
        offline: bool,
    },
    #[command(
        about = "Stream stable event envelopes as newline-delimited JSON",
        long_about = "Stream stable runtime event envelopes as newline-delimited JSON.\n\nThe stream is the raw event feed. Filtering is supported on `holon events tail`, not on the live stream."
    )]
    Stream {
        #[arg(long)]
        after_seq: Option<u64>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, value_parser = parse_positive_usize)]
        max_events: Option<usize>,
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum WorkItemCommands {
    List {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, value_enum, default_value = "all")]
        filter: WorkItemListFilter,
        #[arg(long, value_enum, default_value = "auto")]
        output: AgentOutputFormat,
        #[arg(long)]
        agent: Option<String>,
    },
    Get {
        work_item_id: String,
        #[arg(long)]
        agent: Option<String>,
    },
    Create {
        objective: String,
        #[arg(long)]
        agent: Option<String>,
    },
    Pick {
        work_item_id: String,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        clear_blocker: bool,
        #[arg(long)]
        agent: Option<String>,
    },
    Update {
        work_item_id: String,
        #[arg(long)]
        objective: Option<String>,
        #[arg(long)]
        plan_status: Option<String>,
        #[arg(long)]
        todo_json: Option<String>,
        #[arg(long)]
        blocked_by_json: Option<String>,
        #[arg(long)]
        recheck_after: Option<u64>,
        #[arg(long)]
        agent: Option<String>,
    },
    Complete {
        work_item_id: String,
        #[arg(long, conflicts_with = "report_file")]
        report: Option<String>,
        #[arg(long, conflicts_with = "report")]
        report_file: Option<PathBuf>,
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum WorkItemListFilter {
    All,
    Current,
    Open,
    Completing,
    Completed,
    Queued,
    Yielded,
    Blocked,
    WaitingForOperator,
    Runnable,
}

#[derive(Debug, Subcommand)]
pub enum MemoryIndexCommands {
    #[command(about = "Request a full rebuild of the local memory search index")]
    Rebuild {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(
            long,
            help = "Run the rebuild directly instead of submitting it to the background indexer"
        )]
        offline: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MemoryCommands {
    #[command(about = "Search runtime memory sources (read-only)")]
    Search {
        #[arg(value_name = "QUERY")]
        query: String,
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        #[arg(long)]
        include_all_workspaces: bool,
        #[arg(long = "agent", value_name = "AGENT_ID")]
        agent: Vec<String>,
        #[arg(long = "type", value_name = "SOURCE_KIND")]
        types: Vec<String>,
        #[arg(long, value_enum, default_value_t = MemoryOutputFormat::Auto)]
        output: MemoryOutputFormat,
    },
    #[command(about = "Fetch bounded memory content by source_ref (read-only)")]
    Get {
        #[arg(value_name = "SOURCE_REF")]
        source_ref: String,
        #[arg(long = "agent", value_name = "AGENT_ID")]
        agent: Option<String>,
        #[arg(long, value_name = "N", value_parser = parse_max_chars)]
        max_chars: Option<usize>,
        #[arg(long, value_enum, default_value_t = MemoryOutputFormat::Auto)]
        output: MemoryOutputFormat,
    },
}

#[derive(Debug, Subcommand)]
pub enum DebugCommands {
    Prompt {
        text: String,
        #[arg(
            long,
            help = "Target agent. When omitted: online mode uses the declared caller agent (HOLON_CALLER_AGENT_ID), --offline uses the configured default agent; pass the same --agent to compare both modes"
        )]
        agent: Option<String>,
        #[arg(
            long,
            help = "Preview prompt in-process against local disk state without connecting to the daemon"
        )]
        offline: bool,
        #[arg(
            long = "authority-class",
            alias = "trust",
            default_value = "operator-instruction"
        )]
        authority_class: AuthorityClass,
        #[arg(
            long,
            help = "Output canonical ProjectionManifest JSON instead of the text dump"
        )]
        manifest: bool,
        #[arg(
            long,
            help = "Override the prompt budget (estimated tokens) for this debug prompt"
        )]
        budget: Option<usize>,
    },
    Latency {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long, default_value_t = 5000)]
        events_limit: usize,
    },
    Performance,
    Trace {
        #[arg(conflicts_with = "search")]
        trace_id: Option<String>,
        #[arg(long, conflicts_with = "trace_id")]
        search: Option<String>,
    },
    RuntimeDb {
        #[command(subcommand)]
        command: RuntimeDbDebugCommands,
    },
    SchedulerFixture {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        output: PathBuf,
    },
    #[command(about = "Inspect scheduler bootstrap recovery candidates without applying repairs")]
    SchedulerRecovery {
        #[arg(long, conflicts_with = "all_affected")]
        agent: Option<String>,
        #[arg(long, conflicts_with = "all_affected")]
        message_id: Option<String>,
        #[arg(long)]
        all_affected: bool,
        #[arg(long)]
        apply: bool,
        /// Explicitly start a new recovery epoch for one paused task result (requires --apply, --agent, and stopped daemon).
        #[arg(
            long,
            requires_all = ["apply", "agent"],
            conflicts_with_all = ["all_affected", "message_id"]
        )]
        rearm_task_result: Option<String>,
        #[arg(long, requires = "apply")]
        no_backup: bool,
    },
    #[command(hide = true)]
    SchedulerRecoveryFixture {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        objective: String,
    },
    #[command(hide = true)]
    SchedulerRestartFixture {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        checkpoint: String,
        #[arg(long, default_value = "prepare")]
        stage: String,
        #[arg(long)]
        objective: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModelsDevCommands {
    #[command(
        about = "Fetch the models.dev snapshot, generate artifact, and write to models.dev/"
    )]
    Refresh {
        #[arg(long, default_value = "https://models.dev/api.json")]
        url: String,
        #[arg(long, default_value = "models.dev")]
        output_dir: PathBuf,
        /// Read and write the supplement at this path instead of under the output directory.
        #[arg(long)]
        supplement_path: Option<PathBuf>,
    },
    #[command(about = "Validate the checked-in models.dev snapshot and artifact")]
    Validate {
        #[arg(long, default_value = "models.dev")]
        input_dir: PathBuf,
        /// Validate a supplement outside the input directory.
        #[arg(long)]
        supplement_path: Option<PathBuf>,
    },
    #[command(about = "Audit provider mappings against a snapshot")]
    Audit {
        #[arg(long, default_value = "models.dev/snapshot.json")]
        snapshot: PathBuf,
    },
    #[command(
        about = "Report checked-in route metadata and exact-endpoint upstream review candidates (offline)"
    )]
    Coverage {
        #[arg(long, default_value = "models.dev/snapshot.json")]
        snapshot: PathBuf,
        #[arg(long, default_value = "models.dev/metadata-review.json")]
        baseline: PathBuf,
        #[arg(long)]
        check: bool,
    },
}

/// `holon debug runtime-db work-item-source-revision` arguments.
///
/// The `apply_target` group keeps `--batch` and `--work-item` mutually
/// exclusive while `--apply` must pick one of them. The single-item path
/// still needs `--agent`, which clap cannot express while `--batch`
/// legitimately omits it; [`Self::validate`] enforces that before locks
/// are taken.
#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("apply_target").args(["work_item", "batch"])
))]
pub struct WorkItemSourceRevisionArgs {
    #[arg(long, requires = "apply_target")]
    pub apply: bool,
    #[arg(long, requires = "apply")]
    pub no_backup: bool,
    #[arg(long)]
    pub agent: Option<String>,
    #[arg(long)]
    pub work_item: Option<String>,
    #[arg(long, requires = "apply")]
    pub batch: bool,
}

impl WorkItemSourceRevisionArgs {
    /// Parse-level rules cover the batch/single split; this enforces the
    /// remaining single-apply requirements.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.apply && !self.batch {
            if self.agent.is_none() {
                anyhow::bail!("--apply without --batch requires --agent");
            }
            if self.work_item.is_none() {
                anyhow::bail!("--apply without --batch requires --work-item");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Subcommand)]
pub enum RuntimeDbDebugCommands {
    #[command(
        about = "Report or backfill canonical agent relation and policy records from durable legacy evidence"
    )]
    AgentRelations {
        #[arg(long)]
        apply: bool,
        #[arg(long, requires = "apply")]
        no_backup: bool,
        #[arg(long, default_value_t = 20, value_parser = parse_positive_usize)]
        diagnostic_sample_limit: usize,
    },
    Audit {
        #[arg(long, value_enum, default_value_t = RuntimeDbAuditCheckArg::All)]
        check: RuntimeDbAuditCheckArg,
        #[arg(long, value_name = "RFC3339")]
        baseline_through: Option<String>,
        #[arg(long, default_value_t = 5, value_parser = parse_positive_usize)]
        sample_limit: usize,
    },
    Retention {
        #[arg(long)]
        dry_run: bool,
    },
    Compact,
    #[command(
        about = "Preflight or remove the data-only v66 conversation input assignment repair marker"
    )]
    ConversationInputAssignmentRollback {
        #[arg(long)]
        apply: bool,
    },
    #[command(
        about = "Prepare or apply a resumable repair for WaitFor final Brief publication linkage"
    )]
    WaitFinalBriefPublication {
        #[arg(long, requires = "plan", conflicts_with = "resume")]
        apply: bool,
        #[arg(long, requires = "apply")]
        no_backup: bool,
        #[arg(long, value_name = "PATH")]
        plan: Option<PathBuf>,
        #[arg(long, requires = "plan", conflicts_with = "apply")]
        resume: bool,
        #[arg(long, conflicts_with_all = ["apply", "resume"])]
        agent: Option<String>,
        #[arg(long, default_value_t = 20, value_parser = parse_positive_usize)]
        diagnostic_sample_limit: usize,
    },
    #[command(
        about = "Audit or apply an offline, fingerprint-fenced repair for orphaned terminal Turn settlements"
    )]
    TurnSettlement {
        #[arg(long, requires = "plan", conflicts_with_all = ["agent", "turn"])]
        apply: bool,
        #[arg(long, requires = "apply")]
        no_backup: bool,
        #[arg(long, value_name = "PATH")]
        plan: Option<PathBuf>,
        #[arg(long, conflicts_with = "apply")]
        agent: Option<String>,
        #[arg(long, conflicts_with = "apply")]
        turn: Option<String>,
        #[arg(long, default_value_t = 20, value_parser = parse_positive_usize)]
        diagnostic_sample_limit: usize,
    },
    #[command(
        about = "Audit or apply an offline, evidence-fenced repair for WorkItem execution source revision drift"
    )]
    WorkItemSourceRevision(WorkItemSourceRevisionArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RuntimeDbAuditCheckArg {
    ProjectionEffects,
    BriefIntegrity,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AgentDriverArg {
    Native,
    Acp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum AgentOutputFormat {
    Auto,
    Json,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum AgentWorkspaceModeArg {
    Inherit,
    Worktree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum AgentEnqueuePriorityArg {
    Interject,
    Next,
    Normal,
    Background,
}

#[derive(Debug, Args)]
pub struct AgentCreateOptions {
    #[arg(long)]
    pub template: Option<String>,
    /// Select the agent's execution driver.
    #[arg(long, value_enum)]
    pub driver: Option<AgentDriverArg>,
    /// ACP harness profile (requires --driver acp).
    #[arg(long, value_name = "PROFILE")]
    pub harness_profile: Option<String>,
    /// Role text for the ACP harness (requires --driver acp).
    #[arg(long, value_name = "ROLE")]
    pub acp_role: Option<String>,
    /// Model for the ACP harness (requires --driver acp).
    #[arg(long, value_name = "MODEL")]
    pub acp_model: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum AgentCommands {
    /// List visible agents with optional canonical lineage or direct supervision filters
    List {
        /// Filter to direct canonical lineage children of this parent agent
        /// (same lineage source as `holon agent tree`; never returns supervision-only children).
        /// `self` means the current caller in agent mode.
        #[arg(long, value_name = "AGENT_ID")]
        parent: Option<String>,
        /// Filter to direct supervision children of this supervisor
        /// (non-recursive; includes alive non-hot/idle supervised children).
        /// `self` means the current caller in agent mode.
        #[arg(long, value_name = "AGENT_ID")]
        supervisor: Option<String>,
        /// Include still-alive visible entries outside the default hot roster
        /// (excludes deleted/retired agents and never expands authorization)
        #[arg(long)]
        all: bool,
        /// Output format (`auto`, `json`, or `text`)
        #[arg(long, value_enum, default_value_t = AgentOutputFormat::Auto)]
        output: AgentOutputFormat,
    },
    /// Show the canonical lineage tree across all active agents (operator mode only)
    #[command(name = "tree")]
    Tree {
        /// Output format (`auto`, `json`, or `text`)
        #[arg(long, value_enum, default_value_t = AgentOutputFormat::Auto)]
        output: AgentOutputFormat,
    },
    Get {
        agent_id: Option<String>,
        #[arg(long, value_enum, default_value_t = AgentDetailArg::Compact)]
        detail: AgentDetailArg,
    },
    Status {
        agent_id: Option<String>,
        #[arg(long, value_enum, default_value_t = AgentDetailArg::Compact)]
        detail: AgentDetailArg,
    },
    Create {
        agent_id: String,
        #[command(flatten)]
        options: AgentCreateOptions,
    },
    /// Rename an active agent's display name (the agent id is permanent)
    #[command(name = "rename")]
    Rename {
        /// Target agent ID; in an Agent shell, omit it or use `self` to rename the current Agent
        agent_id: Option<String>,
        /// New display name (trimmed, 1-64 chars, no control characters)
        #[arg(long = "name", value_name = "NAME")]
        name: String,
    },
    /// Promote a supervised subagent in place to an independent persistent agent
    #[command(name = "promote")]
    Promote {
        /// Explicit target subagent ID to promote
        agent_id: String,
        /// Optional new display name (trimmed, 1-64 chars, no control characters); omit to keep current name
        #[arg(long = "name", value_name = "NAME")]
        name: Option<String>,
    },
    /// Retry incomplete post-create bootstrap steps
    Repair {
        agent_id: String,
    },
    /// Inspect or explicitly repair historical deletion limbo (default dry-run;
    /// --apply requires the full evidence snapshot and confirmation token, or
    /// --all-stopped --confirmation-token for short-transaction batch repair).
    /// finish_deleted_cleanup clears all local cursors, notifications, inbox
    /// entries, and target-scoped deletion_quiesce / agent_recreated audit rows
    /// for the sealed ID across observers and incarnations (unrecoverable once applied).
    #[command(name = "deletion-repair")]
    DeletionRepair {
        #[arg(
            required_unless_present = "all_stopped",
            conflicts_with = "all_stopped"
        )]
        agent_id: Option<String>,
        /// Scan and repair all stopped deletion jobs (`needs_attention` and `quarantined`)
        /// using independent per-agent short transactions
        #[arg(
            long,
            conflicts_with_all = [
                "expected_incarnation",
                "deletion_id",
                "observed_phase",
                "identity_revision",
                "job_revision",
                "evidence_revision",
                "evidence_hash"
            ]
        )]
        all_stopped: bool,
        /// Optional case-insensitive substring filter over stopped job `last_error`, `phase`, or `required_input`
        #[arg(
            long,
            requires = "all_stopped",
            conflicts_with = "agent_id",
            value_name = "SUBSTR"
        )]
        reason_filter: Option<String>,
        /// Apply the repair using the exact evidence printed by dry-run
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        expected_incarnation: Option<u64>,
        #[arg(long)]
        deletion_id: Option<String>,
        #[arg(long)]
        observed_phase: Option<String>,
        #[arg(long)]
        identity_revision: Option<u64>,
        #[arg(long)]
        job_revision: Option<u64>,
        #[arg(long)]
        evidence_revision: Option<u64>,
        #[arg(long)]
        evidence_hash: Option<String>,
        #[arg(long)]
        confirmation_token: Option<String>,
    },
    Start {
        agent_id: Option<String>,
    },
    Stop {
        agent_id: Option<String>,
    },
    /// Permanently delete an agent, run a read-only safe cleanup preflight (--dry-run),
    /// or preview/execute explicit control-plane force delete (--force) for a currently
    /// supervised private ephemeral child
    #[command(name = "delete")]
    Delete {
        agent_id: String,
        /// Skip interactive confirmation (required in non-interactive mode; unnecessary with --dry-run)
        #[arg(short = 'y', long)]
        yes: bool,
        /// Run a read-only preview without writing, fencing, or waking the target
        /// (safe cleanup preflight by default; force-delete impact preview with --force;
        /// policy-migration preflight with --resolve migrate-handoff-policy)
        #[arg(
            long,
            conflicts_with_all = ["wait", "timeout"]
        )]
        dry_run: bool,
        /// Explicitly force-delete a currently supervised private ephemeral child via
        /// control-plane admission: cancels unexpired sleep, timers, queued wakes/inputs,
        /// and waits, archives user deliverables by default, and writes a durable
        /// agent_force_delete_requested audit record. Owned commands stop after the fence.
        #[arg(long, conflicts_with = "resolve")]
        force: bool,
        /// Explicit reason required when executing --force delete or --resolve migrate-handoff-policy
        #[arg(long, value_name = "REASON")]
        reason: Option<String>,
        /// Preview-scope binding token from `--force --dry-run` or `--resolve migrate-handoff-policy --dry-run`
        #[arg(long, value_name = "TOKEN")]
        confirmation_token: Option<String>,
        /// Source handoff policy version expected for --resolve migrate-handoff-policy (default: 1)
        #[arg(long, value_name = "V", requires = "resolve")]
        from_policy_version: Option<u32>,
        /// Target handoff policy version for --resolve migrate-handoff-policy (default: 2)
        #[arg(long, value_name = "V", requires = "resolve")]
        target_policy_version: Option<u32>,
        /// Opt out of default deliverable archival for --force delete
        #[arg(long, requires = "force", conflicts_with = "archive")]
        no_archive: bool,
        /// Target incarnation for safe cleanup, --force delete (required in non-interactive
        /// mode), or --resolve resume-workspace / retain-conflicting-root / reverify-workspace /
        /// migrate-handoff-policy / retry-archive / retry-quarantined
        #[arg(
            long,
            value_name = "N",
            required_if_eq("resolve", "resume-workspace"),
            required_if_eq("resolve", "retain-conflicting-root"),
            required_if_eq("resolve", "reverify-workspace"),
            required_if_eq("resolve", "migrate-handoff-policy"),
            required_if_eq("resolve", "retry-archive"),
            required_if_eq("resolve", "retry-quarantined")
        )]
        expected_incarnation: Option<u64>,
        /// Also delete actively supervised, supervision-attached direct children
        #[arg(long, alias = "cascade-private-children")]
        cascade_supervised_children: bool,
        /// Export private history and AgentHome under the server's archives directory before cleanup
        #[arg(long)]
        archive: bool,
        /// Wait for the deletion job to complete
        #[arg(long)]
        wait: bool,
        /// Timeout in seconds for --wait (default: 300)
        #[arg(long)]
        timeout: Option<u64>,
        /// Explicitly resolve a stopped deletion instead of starting a new one
        #[arg(long, value_enum, value_name = "DECISION")]
        resolve: Option<DeletionResolveDecision>,
        /// Original deletion job for --resolve resume-workspace, retain-conflicting-root,
        /// reverify-workspace, migrate-handoff-policy, retry-archive, or retry-quarantined.
        #[arg(
            long,
            requires = "resolve",
            required_if_eq("resolve", "resume-workspace"),
            required_if_eq("resolve", "retain-conflicting-root"),
            required_if_eq("resolve", "reverify-workspace"),
            required_if_eq("resolve", "migrate-handoff-policy"),
            required_if_eq("resolve", "retry-archive"),
            required_if_eq("resolve", "retry-quarantined")
        )]
        deletion_id: Option<String>,
        /// Exact registration for quarantine-worktree, resume-workspace, or retain-conflicting-root.
        #[arg(
            long,
            requires = "resolve",
            required_if_eq("resolve", "quarantine-worktree"),
            required_if_eq("resolve", "resume-workspace"),
            required_if_eq("resolve", "retain-conflicting-root")
        )]
        execution_root_id: Option<String>,
    },
    /// List stopped identity jobs, inspect a durable deletion record (--deletion-id),
    /// or inspect external resources after identity deletion (--resources)
    #[command(name = "deletions")]
    Deletions {
        /// List unresolved resources, or select a historical deletion by id and incarnation
        #[arg(long, conflicts_with = "status")]
        resources: bool,
        /// Explicit read-only filter to include handed-off resources whose identity deletion
        /// has not yet completed (never enables disposal before identity completion)
        #[arg(long, requires = "resources")]
        include_incomplete: bool,
        /// Optional exact execution_root_id filter when inspecting `--resources`
        #[arg(long, requires = "resources", value_name = "ROOT")]
        execution_root_id: Option<String>,
        /// Inspect one durable deletion record (including force-delete audit), or filter
        /// `--resources` history when combined with `--resources --incarnation`
        #[arg(long)]
        deletion_id: Option<String>,
        #[arg(long, requires_all = ["resources", "deletion_id"])]
        incarnation: Option<u64>,
        /// Retry one retained execution root; never forces Git cleanup
        #[arg(long,requires_all=["resources","deletion_id","incarnation","expected_version"])]
        retry_root: Option<String>,
        #[arg(long, requires = "retry_root")]
        expected_version: Option<u64>,
        /// Deletion job status filter; only needs_attention is supported
        #[arg(long, value_enum, default_value_t = DeletionStatusFilter::NeedsAttention)]
        status: DeletionStatusFilter,
    },
    Abort {
        agent_id: Option<String>,
    },
    Model {
        #[command(subcommand)]
        command: AgentModelCommands,
    },
    /// Inspect or configure an ACP agent's harness model and thinking level
    #[command(name = "acp-model")]
    AcpModel {
        #[command(subcommand)]
        command: AgentAcpModelCommands,
    },
    /// Manage an agent's timezone override (defaults to caller, then configured agent)
    Timezone {
        #[command(subcommand)]
        command: AgentTimezoneCommands,
    },
    /// [deprecated] Reset the external trigger callback for an agent; use `holon inbox webhook rotate` instead
    ResetCallback {
        #[arg(long)]
        agent: Option<String>,
    },
    /// [deprecated] Manage legacy external trigger ingress; use `holon inbox webhook` instead
    Trigger {
        #[command(subcommand)]
        command: AgentTriggerCommands,
    },
    /// Send a direct message to another agent as the caller agent (mirrors SendAgentMessage)
    #[command(
        name = "send",
        group(
            ArgGroup::new("send_message_input")
                .required(true)
                .args(["message", "stdin"])
        )
    )]
    Send {
        /// Target agent ID to receive the message
        target_agent_id: String,
        /// Message text to send (mutually exclusive with --stdin)
        message: Option<String>,
        /// Read the message body from stdin
        #[arg(long)]
        stdin: bool,
        /// Sender agent ID (local: defaults to caller, required outside agent mode; remote: omit for a cross-node message)
        #[arg(long, value_name = "AGENT_ID")]
        from: Option<String>,
        /// Forward the currently active admitted agent message route
        #[arg(long)]
        forward: bool,
        /// Explicit admitted message ID to reply to or forward
        #[arg(long, value_name = "ID")]
        reply_context_id: Option<String>,
        /// Optional correlation ID for tracing across messages
        #[arg(long, value_name = "ID")]
        correlation_id: Option<String>,
        /// Optional client idempotency key for safe retries
        #[arg(long, value_name = "KEY")]
        idempotency_key: Option<String>,
        /// Output format (`auto`, `json`, or `text`)
        #[arg(long, value_enum, default_value_t = AgentOutputFormat::Auto)]
        output: AgentOutputFormat,
    },
    /// Query a cross-node invocation on the same nonlocal profile
    Invocation {
        invocation_id: String,
        /// Wait in the foreground up to this many milliseconds for a reply
        #[arg(long, default_value_t = 0)]
        wait_ms: u64,
        #[arg(long, value_enum, default_value_t = AgentOutputFormat::Auto)]
        output: AgentOutputFormat,
    },
    /// Invoke an existing agent or spawn and invoke a supervised subagent (mirrors InvokeAgent)
    #[command(
        name = "invoke",
        group(
            ArgGroup::new("invoke_target")
                .required(true)
                .args(["agent", "new_subagent"])
        ),
        group(
            ArgGroup::new("invoke_message_input")
                .required(true)
                .args(["message", "stdin"])
        )
    )]
    Invoke {
        /// Initial message text for the invocation (mutually exclusive with --stdin)
        message: Option<String>,
        /// Read the initial message from stdin
        #[arg(long)]
        stdin: bool,
        /// Caller agent ID (local: defaults to caller, required outside agent mode; remote: omit for a cross-node invocation)
        #[arg(long, value_name = "AGENT_ID")]
        from: Option<String>,
        /// Existing target agent ID to invoke
        #[arg(long, value_name = "AGENT_ID")]
        agent: Option<String>,
        /// Create and invoke a new supervised subagent
        #[arg(long)]
        new_subagent: bool,
        /// Reply timeout in milliseconds when invoking an existing agent (0 = unlimited)
        #[arg(
            long,
            value_name = "MS",
            requires = "agent",
            conflicts_with = "new_subagent"
        )]
        reply_timeout_ms: Option<u64>,
        /// Agent template ID for a new subagent
        #[arg(
            long,
            value_name = "TEMPLATE",
            requires = "new_subagent",
            conflicts_with = "agent"
        )]
        template: Option<String>,
        /// Optional display name for a new subagent
        #[arg(
            long,
            value_name = "NAME",
            requires = "new_subagent",
            conflicts_with = "agent"
        )]
        name: Option<String>,
        /// Workspace projection mode for a new subagent (`inherit` or `worktree`)
        #[arg(long, value_enum, requires = "new_subagent", conflicts_with = "agent")]
        workspace_mode: Option<AgentWorkspaceModeArg>,
        /// Native model spec (`provider/model`) for a new subagent
        #[arg(
            long,
            value_name = "SPEC",
            requires = "new_subagent",
            conflicts_with = "agent"
        )]
        model: Option<String>,
        /// Execution driver for a new subagent (`native` or `acp`)
        #[arg(long, value_enum, requires = "new_subagent", conflicts_with = "agent")]
        driver: Option<AgentDriverArg>,
        /// ACP harness profile for a new subagent (requires --driver acp)
        #[arg(
            long,
            value_name = "PROFILE",
            requires = "new_subagent",
            conflicts_with = "agent"
        )]
        acp_profile: Option<String>,
        /// Role text for the ACP harness (requires --driver acp)
        #[arg(
            long,
            value_name = "ROLE",
            requires = "new_subagent",
            conflicts_with = "agent"
        )]
        acp_role: Option<String>,
        /// Model for the ACP harness (requires --driver acp)
        #[arg(
            long,
            value_name = "MODEL",
            requires = "new_subagent",
            conflicts_with = "agent"
        )]
        acp_model: Option<String>,
        /// Output format (`auto`, `json`, or `text`)
        #[arg(long, value_enum, default_value_t = AgentOutputFormat::Auto)]
        output: AgentOutputFormat,
    },
    /// Enqueue an internal follow-up message for an agent (mirrors Enqueue)
    #[command(
        name = "enqueue",
        group(
            ArgGroup::new("enqueue_text_input")
                .required(true)
                .args(["text", "stdin"])
        )
    )]
    Enqueue {
        /// Follow-up text to enqueue (mutually exclusive with --stdin)
        text: Option<String>,
        /// Read the follow-up text from stdin
        #[arg(long)]
        stdin: bool,
        /// Target agent ID; defaults to HOLON_CALLER_AGENT_ID in agent mode or the configured default agent in operator mode
        #[arg(long, value_name = "AGENT_ID")]
        agent: Option<String>,
        /// Queue priority (`interject`, `next`, `normal`, or `background`)
        #[arg(long, value_enum, default_value_t = AgentEnqueuePriorityArg::Next)]
        priority: AgentEnqueuePriorityArg,
        /// Output format (`auto`, `json`, or `text`)
        #[arg(long, value_enum, default_value_t = AgentOutputFormat::Auto)]
        output: AgentOutputFormat,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentTriggerCommands {
    /// Ensure the default external trigger exists and print its wake URL
    #[command(name = "url")]
    Url {
        /// Target agent; defaults to the ambient caller agent or the
        /// configured default agent
        #[arg(long)]
        agent: Option<String>,
    },
    /// Print the sanitized external trigger status (never the token or URL)
    Status {
        /// Target agent; defaults to the ambient caller agent or the
        /// configured default agent
        #[arg(long)]
        agent: Option<String>,
    },
    /// Rotate the default external trigger (revoke old token + generate new)
    Rotate {
        /// Target agent; defaults to the ambient caller agent or the
        /// configured default agent
        #[arg(long)]
        agent: Option<String>,
    },
    /// Revoke the default or one explicit external trigger
    Revoke {
        /// Target agent; defaults to the ambient caller agent or the
        /// configured default agent
        #[arg(long)]
        agent: Option<String>,
        /// External trigger id; omit to revoke the current default trigger
        #[arg(long)]
        id: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentTimezoneCommands {
    Get {
        agent_id: Option<String>,
    },
    Set {
        timezone: String,
        agent_id: Option<String>,
    },
    Clear {
        agent_id: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentModelCommands {
    Get {
        agent_id: Option<String>,
    },
    /// Set the model override for an agent.
    ///
    /// Omitted override flags keep the agent's current reasoning-effort and
    /// service-tier overrides, a passed value replaces them, and `clear`
    /// removes them.
    Set {
        model: String,
        agent_id: Option<String>,
        /// Reasoning effort for the new override (model-supported values,
        /// e.g. `low`, `medium`, `high`, `xhigh`). Omitted: keep the existing
        /// override. `clear`: remove it.
        #[arg(long, value_name = "VALUE|clear")]
        reasoning_effort: Option<String>,
        /// Service tier for the new override (`default`, `fast` alias
        /// `priority`, `ultrafast`). Omitted: keep the existing override.
        /// `clear`: remove it.
        #[arg(long, value_name = "VALUE|clear")]
        service_tier: Option<String>,
    },
    Clear {
        agent_id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AcpModelClearTargetArg {
    All,
    Model,
    #[value(name = "thinking-level")]
    ThinkingLevel,
}

#[derive(Debug, Subcommand)]
pub enum AgentAcpModelCommands {
    /// Inspect an ACP agent's current model, thinking level, and choices
    Get { agent_id: Option<String> },
    /// Set the ACP harness model and/or thinking level override for an agent
    Set {
        agent_id: Option<String>,
        /// ACP harness model ID to request
        #[arg(long)]
        model: Option<String>,
        /// ACP thinking level value to request (e.g. `low`, `medium`, `high`, `xhigh`)
        #[arg(long)]
        thinking_level: Option<String>,
    },
    /// Clear ACP model and/or thinking level overrides for an agent
    Clear {
        agent_id: Option<String>,
        /// Which ACP override to clear (defaults to `model`)
        #[arg(long, value_enum)]
        target: Option<AcpModelClearTargetArg>,
    },
    /// Probe the agent's ACP harness profile to refresh cached model and thinking choices
    Refresh { agent_id: Option<String> },
}

#[derive(Debug, Subcommand)]
pub enum SkillsCommands {
    #[command(about = "List skills enabled/effective for an agent")]
    List {
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(about = "List the local Skill Library catalog")]
    Catalog,
    #[command(about = "Add or import a skill into the local Skill Library")]
    Add {
        source: String,
        #[arg(long)]
        remote: bool,
        #[arg(long)]
        skill: Option<String>,
        #[arg(long)]
        copy: bool,
    },
    #[command(about = "Remove a skill from the local Skill Library")]
    Remove { name: String },
    #[command(about = "Reconcile local Skill Library contents with .skill-lock.json")]
    Reconcile { name: Option<String> },
    #[command(about = "Refresh runtime catalog by rescanning local skill roots")]
    Refresh,
    #[command(about = "Update remote Skill Library entries using .skill-lock.json metadata")]
    Update { name: Option<String> },
    #[command(about = "Check Skill Library and lock-file consistency")]
    Check { name: Option<String> },
    #[command(about = "Enable a locally known skill for an agent")]
    Enable {
        name: String,
        #[arg(long)]
        copy: bool,
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(
        about = "Uninstall an agent-local skill installation for an agent",
        long_about = "Uninstall an agent-local skill installation for an agent.\n\nOnly removes skills installed directly in the target agent's local skills directory. Skills discovered from a workspace or the shared user library are not managed by this command and fail without modifying files; run `holon skills list` to inspect active sources. If another source still provides the same skill name after uninstalling the local copy, the response reports the remaining effective source."
    )]
    Disable {
        name: String,
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(about = "Compatibility alias for enabling or importing a skill for an agent")]
    Install {
        name_or_path: String,
        #[arg(long)]
        remote: bool,
        #[arg(long)]
        skill: Option<String>,
        #[arg(long)]
        copy: bool,
        #[arg(long)]
        agent: Option<String>,
    },
    #[command(
        about = "Compatibility alias for `holon skills disable` (agent-local skills only)",
        long_about = "Compatibility alias for `holon skills disable`.\n\nOnly removes an agent-local skill installation and does not manage workspace or shared user-library skills."
    )]
    Uninstall {
        name: String,
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum TemplateCommands {
    #[command(about = "List the visible Agent template catalog")]
    Catalog,
    #[command(about = "Show one Agent template catalog entry with full detail")]
    Show {
        #[arg(value_name = "CATALOG_ID")]
        catalog_id: String,
    },
}

// ---------------------------------------------------------------------------
// Snapshot helpers
// ---------------------------------------------------------------------------

/// Return the full `clap::Command` tree for snapshot / contract testing.
pub fn build_command_tree() -> clap::Command {
    Cli::command()
}

/// Normalized command-tree entry used for deterministic snapshot output.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CommandSnapshotEntry {
    /// Dot-separated command path (e.g. "daemon.start")
    pub path: String,
    /// Positional arguments (name: value_name)
    pub positionals: Vec<PositionalInfo>,
    /// Long options with optional default / possible-values
    pub flags: Vec<FlagInfo>,
    /// Visible aliases (clap aliases)
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PositionalInfo {
    pub name: String,
    pub value_name: String,
    /// Clap positional index (preserves user-facing argument order).
    pub index: Option<usize>,
    pub required: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FlagInfo {
    pub long: String,
    pub short: Option<String>,
    pub default_value: Option<String>,
    pub possible_values: Option<Vec<String>>,
    pub required: bool,
}

/// Collect the full command tree as normalized snapshot entries.
pub fn collect_snapshot() -> Vec<CommandSnapshotEntry> {
    let cmd = build_command_tree();
    let mut entries: Vec<CommandSnapshotEntry> = Vec::new();
    collect_snapshot_recursive(&cmd, String::new(), &mut entries);
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    for entry in &mut entries {
        entry.positionals.sort_by(|a, b| a.index.cmp(&b.index));
        entry.flags.sort_by(|a, b| a.long.cmp(&b.long));
        entry.aliases.sort();
    }
    entries
}

fn collect_snapshot_recursive(
    cmd: &clap::Command,
    parent_path: String,
    entries: &mut Vec<CommandSnapshotEntry>,
) {
    // Skip the root node (empty path) from top-level collection, then recurse.
    if !parent_path.is_empty() {
        let entry = snapshot_entry_for_command(cmd, &parent_path);
        entries.push(entry);
    }

    for sub in cmd.get_subcommands() {
        let child_path = if parent_path.is_empty() {
            sub.get_name().to_string()
        } else {
            format!("{}.{}", parent_path, sub.get_name())
        };
        collect_snapshot_recursive(sub, child_path, entries);
    }
}

fn snapshot_entry_for_command(cmd: &clap::Command, path: &str) -> CommandSnapshotEntry {
    let positionals: Vec<PositionalInfo> = cmd
        .get_positionals()
        .filter(|p| p.get_id() != "help" && p.get_id() != "version")
        .map(|p| PositionalInfo {
            name: p.get_id().to_string(),
            value_name: p
                .get_value_names()
                .map(|names| {
                    names
                        .iter()
                        .map(|s| s.to_string())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default(),
            required: p.is_required_set(),
            index: p.get_index(),
        })
        .collect();

    let flags: Vec<FlagInfo> = cmd
        .get_opts()
        .map(|o| {
            let default_value = o
                .get_default_values()
                .first()
                .map(|v| v.to_string_lossy().into_owned());
            let possible_values: Option<Vec<String>> = o
                .get_value_parser()
                .possible_values()
                .map(|pvs| pvs.map(|pv| pv.get_name().to_string()).collect());
            FlagInfo {
                long: o.get_long().unwrap_or("").to_string(),
                short: o.get_short().map(|c| format!("-{}", c)),
                default_value,
                possible_values: possible_values.filter(|v| !v.is_empty()),
                required: o.is_required_set(),
            }
        })
        .collect();

    let aliases: Vec<String> = cmd.get_visible_aliases().map(|a| a.to_string()).collect();

    CommandSnapshotEntry {
        path: path.to_string(),
        positionals,
        flags,
        aliases,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod json_output_tests;

#[cfg(test)]
mod agent_control_tests;

#[cfg(test)]
mod prompt_tests;
