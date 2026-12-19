//! Deterministic key derivation, consumption-declaration classification, and
//! identity/hygiene validation for Exclusive Single-Consumer Event Sources
//! (Contract v1, `#5471` / `#5472` / `#5475`).

use super::SourceHostError;
use holon_config::{
    ConnectorInstanceConfigFile, ConnectorPackageProtocol, ConnectorPackageSource,
    ConnectorTransportConfigFile,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{fmt, path::Path};
use uxc_mcp::{
    EventConsumptionError, EventConsumptionMode, EventDescriptor, EventRecoveryMode,
    ResolveEventParams, ResolveEventResult,
};

const CONTRACT_VERSION: u32 = 1;
const MAX_IDENTITY_BYTES: usize = 128;
const MAX_SCOPE_DIGEST_BYTES: usize = 256;
const MAX_KEY_BYTES: usize = 512;

const FORBIDDEN_INTAKE_ARGUMENT_KEYS: &[&str] = &[
    "chatId",
    "chatIds",
    "allChats",
    "openId",
    "mentionOpenId",
    "agentId",
    "ownerAgentId",
    "bindingId",
    "connectorId",
    "connectorAlias",
];

const FORBIDDEN_RESOLVE_PRIVATE_KEYS: &[&str] = &[
    "ownerAgentId",
    "owner_agent_id",
    "bindingId",
    "binding_id",
    "connectorId",
    "connector_id",
    "connectorAlias",
    "connector_alias",
    "agentId",
    "agent_id",
];

/// Daemon-local exclusive Source Host lease key:
/// `host:v1:<trusted_provider_id>:<verified_environment>:<verified_principal_kind>:<verified_principal_id>`
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExclusiveHostKey(String);

impl ExclusiveHostKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Derive a validated, RFC 3986 percent-encoded [`ExclusiveHostKey`] from
    /// host-verified identity components without going through `events/resolve`.
    pub fn from_verified_parts(
        trusted_provider_id: &str,
        environment: &str,
        principal_kind: &str,
        principal_id: &str,
    ) -> Result<Self, SourceHostError> {
        validate_identity_segment(trusted_provider_id, "trustedProviderId")?;
        validate_identity_segment(environment, "verifiedUpstream.environment")?;
        validate_identity_segment(principal_kind, "verifiedUpstream.principalKind")?;
        validate_identity_segment(principal_id, "verifiedUpstream.principalId")?;

        let enc_provider = encode_key_segment(trusted_provider_id);
        let enc_env = encode_key_segment(environment);
        let enc_kind = encode_key_segment(principal_kind);
        let enc_principal = encode_key_segment(principal_id);

        let host_key_raw = format!("host:v1:{enc_provider}:{enc_env}:{enc_kind}:{enc_principal}");
        if host_key_raw.len() > MAX_KEY_BYTES {
            return Err(SourceHostError::InvalidVerifiedIdentity {
                field: "derived_key_length",
            });
        }
        Ok(Self(host_key_raw))
    }
}

impl fmt::Display for ExclusiveHostKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Independent exclusive upstream stream key:
/// `stream:v1:<trusted_provider_id>:<verified_environment>:<verified_principal_kind>:<verified_principal_id>:<stream_id>`
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamKey(String);

impl StreamKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StreamKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Classification of an `EventDescriptor`'s consumption contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumptionPath {
    /// Contract v1 exclusive single-consumer source (`events/resolve` + `events/collect`).
    ExclusiveSingleConsumer { recovery: EventRecoveryMode },
    /// Replayable source (`events/poll` via Replayable Stream or isolated worker, or `events/stream`).
    ReplayableExistingPath,
}

/// Validated, host-keyed identity and stream metadata derived from
/// `events/resolve` plus Holon's trusted installation metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedExclusiveSource {
    pub exclusive_host_key: ExclusiveHostKey,
    pub stream_key: StreamKey,
    pub trusted_provider_id: String,
    pub environment: String,
    pub principal_kind: String,
    pub principal_id: String,
    pub stream_id: String,
    pub recovery_mode: EventRecoveryMode,
    pub intake_scope_digest: String,
    pub intake_arguments: Map<String, Value>,
    pub canonical_intake_arguments: String,
}

/// Derive a Holon-trusted provider identifier from an operator-registered
/// connector installation. Never trusts plugin self-reporting or connector aliases.
pub fn derive_trusted_provider_id(installation: &ConnectorInstanceConfigFile) -> Option<String> {
    match &installation.transport {
        ConnectorTransportConfigFile::Package {
            source: ConnectorPackageSource::Official,
            id,
            protocol: Some(ConnectorPackageProtocol::Mcp) | None,
            ..
        } => Some(match id.as_str() {
            "agentinbox-telegram-mcp" => "telegram-mcp".to_owned(),
            "agentinbox-feishu-mcp" => "feishu-mcp".to_owned(),
            "agentinbox-github-mcp" => "github-mcp".to_owned(),
            other => other.to_owned(),
        }),
        ConnectorTransportConfigFile::Stdio { program, args } => {
            let basename = stdio_command_basename(program);
            match basename.as_str() {
                "agentinbox-telegram-mcp" => Some("telegram-mcp".to_owned()),
                "agentinbox-feishu-mcp" => Some("feishu-mcp".to_owned()),
                "agentinbox-github-mcp" => Some("github-mcp".to_owned()),
                _ if is_official_github_npm_runner_launch(program, args) => {
                    Some("github-mcp".to_owned())
                }
                _ => None,
            }
        }
        _ => None,
    }
}

pub(crate) fn stdio_command_basename(program: &str) -> String {
    let leaf = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    leaf.strip_suffix(".exe")
        .or_else(|| leaf.strip_suffix(".cmd"))
        .or_else(|| leaf.strip_suffix(".bat"))
        .unwrap_or(&leaf)
        .to_owned()
}

/// Returns true when a `stdio` launch invokes an audited Node package runner
/// (`npx`, `pnpx`, `bunx`, `npm exec`, `pnpm dlx`, `yarn dlx`) targeting ONLY
/// the official `@holon-run/agentinbox-plugin-github` package (unpinned or
/// pinned `@holon-run/agentinbox-plugin-github@<version>`) using only strictly
/// allowlisted non-shell, non-registry runner flags.
pub(crate) fn is_official_github_npm_runner_launch(program: &str, args: &[String]) -> bool {
    let runner = stdio_command_basename(program);
    let tail: &[String] = match runner.as_str() {
        "npx" | "pnpx" | "bunx" => args,
        "npm" => match args.split_first() {
            Some((sub, rest)) if sub == "exec" => rest,
            _ => return false,
        },
        "pnpm" | "yarn" => match args.split_first() {
            Some((sub, rest)) if sub == "dlx" => rest,
            _ => return false,
        },
        _ => return false,
    };
    let mut specs: Vec<&str> = Vec::new();
    let mut has_positional_target = false;
    let mut idx = 0;
    while idx < tail.len() {
        let arg = tail[idx].as_str();
        if arg == "--" {
            // Everything after `--` is forwarded to the package binary rather than
            // parsed as runner flags. When no positional target was seen before `--`,
            // the first token after `--` is the package spec (or command under `-p`).
            if !has_positional_target {
                if specs.is_empty() {
                    let Some(next) = tail.get(idx + 1) else {
                        return false;
                    };
                    specs.push(next.as_str());
                } else if let Some(cmd) = tail.get(idx + 1) {
                    if !is_official_github_runner_command(cmd) {
                        return false;
                    }
                }
            }
            break;
        }
        if matches!(arg, "-p" | "--package") {
            let Some(spec) = tail.get(idx + 1) else {
                return false;
            };
            specs.push(spec.as_str());
            idx += 2;
            continue;
        }
        if let Some(spec) = arg.strip_prefix("--package=") {
            specs.push(spec);
            idx += 1;
            continue;
        }
        if matches!(
            arg,
            "-y" | "--yes" | "-q" | "--quiet" | "--silent" | "--no-install"
        ) {
            idx += 1;
            continue;
        }
        if arg.starts_with('-') {
            // Reject all unallowlisted runner flags before `--`, including after the
            // positional package/command (for example `npm exec pkg --registry=...`).
            return false;
        }
        if !has_positional_target {
            if specs.is_empty() {
                specs.push(arg);
            } else if !is_official_github_runner_command(arg) {
                return false;
            }
            has_positional_target = true;
        }
        idx += 1;
    }
    !specs.is_empty() && specs.iter().all(|spec| is_official_github_npm_spec(spec))
}

fn is_official_github_runner_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "agentinbox-github-mcp" | "@holon-run/agentinbox-plugin-github"
    )
}

fn is_official_github_npm_spec(spec: &str) -> bool {
    const PKG: &str = "@holon-run/agentinbox-plugin-github";
    if spec == PKG {
        return true;
    }
    let Some(version) = spec.strip_prefix(&format!("{PKG}@")) else {
        return false;
    };
    ConnectorPackageSource::validate_package_version(version).is_ok()
}

/// Derive a deterministic, alias-free, secret-free provider identifier for an
/// installation that uses the exclusive single-consumer event contract.
///
/// Known/audited installations use [`derive_trusted_provider_id`]; custom
/// `stdio` or `streamable_http` MCP installations hash only their trusted
/// transport identity (binary path or normalized endpoint origin+path, never
/// `connector_id`, `credential_profile`, or query/userinfo strings) so
/// compatible aliases pointing to the same server share one Source Host lease.
pub fn derive_exclusive_provider_id(
    installation: &ConnectorInstanceConfigFile,
) -> Result<String, SourceHostError> {
    if let Some(trusted) = derive_trusted_provider_id(installation) {
        return Ok(trusted);
    }
    let (prefix, canonical) = match &installation.transport {
        ConnectorTransportConfigFile::Stdio { program, .. } => {
            let trimmed = program.trim();
            if trimmed.is_empty() {
                return Err(SourceHostError::InvalidVerifiedIdentity {
                    field: "trustedProviderId",
                });
            }
            ("stdio-sha256", trimmed.to_owned())
        }
        ConnectorTransportConfigFile::StreamableHttp { url } => {
            let parsed =
                url::Url::parse(url).map_err(|_| SourceHostError::InvalidVerifiedIdentity {
                    field: "trustedProviderId",
                })?;
            let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
            let port = parsed
                .port_or_known_default()
                .map(|p| format!(":{p}"))
                .unwrap_or_default();
            (
                "http-sha256",
                format!("{}://{}{}{}", parsed.scheme(), host, port, parsed.path()),
            )
        }
        ConnectorTransportConfigFile::Package {
            source,
            id,
            version,
            ..
        } => (
            "package-sha256",
            format!("{}:{id}@{version}", source.as_str()),
        ),
        _ => {
            return Err(SourceHostError::UnsupportedCapability(
                "connector transport does not support exclusive MCP event sources",
            ));
        }
    };
    let digest = Sha256::digest(canonical.as_bytes());
    Ok(format!("{prefix}-{}", &hex_lower(&digest)[..32]))
}

/// Returns true when the Holon-derived trusted provider identifier belongs to a
/// known exclusive single-consumer plugin (`telegram-mcp`, `feishu-mcp`).
pub fn is_known_exclusive_provider(trusted_provider_id: Option<&str>) -> bool {
    matches!(trusted_provider_id, Some("telegram-mcp" | "feishu-mcp"))
}

/// Returns true when the trusted provider or descriptor name belongs to a known
/// exclusive single-consumer source that must fail closed rather than falling
/// back to legacy per-binding `events/poll` or `ReplayableExistingPath`.
///
/// The event-name fallback is deliberate defense-in-depth (`#5619`): even when
/// a custom stdio wrapper/command has `trusted_provider_id == None`, known
/// exclusive event names must not bypass exclusive host protection.
pub fn is_known_exclusive_source(trusted_provider_id: Option<&str>, event_name: &str) -> bool {
    is_known_exclusive_provider(trusted_provider_id)
        || matches!(
            event_name,
            "telegram.bot.updates" | "feishu.chat.messages" | "feishu.mentions"
        )
}

/// Compute a deterministic, secret-free installation compatibility digest from
/// transport endpoint/binary shape and non-secret `installation_scope`.
///
/// Connector aliases (`connector_id`) and `credential_profile` names are
/// intentionally excluded so compatible aliases pointing to the same verified
/// upstream bot/app share one Source Host lease.
pub fn installation_compatibility_digest(
    installation: &ConnectorInstanceConfigFile,
    installation_scope: &Map<String, Value>,
) -> String {
    let transport_shape = match &installation.transport {
        ConnectorTransportConfigFile::Stdio { program, args } => {
            serde_json::json!({
                "kind": "stdio",
                "program": program,
                "args": args,
            })
        }
        ConnectorTransportConfigFile::StreamableHttp { url } => {
            serde_json::json!({
                "kind": "streamable_http",
                "url": url,
            })
        }
        ConnectorTransportConfigFile::Package {
            source,
            id,
            version,
            protocol,
            config,
            allow_launch: _,
        } => {
            serde_json::json!({
                "kind": "package",
                "source": source.as_str(),
                "id": id,
                "version": version,
                "protocol": protocol,
                "config": config,
            })
        }
        ConnectorTransportConfigFile::Openapi { url, .. } => {
            serde_json::json!({ "kind": "openapi", "url": url })
        }
        ConnectorTransportConfigFile::Graphql { url } => {
            serde_json::json!({ "kind": "graphql", "url": url })
        }
        ConnectorTransportConfigFile::Jsonrpc { url, .. } => {
            serde_json::json!({ "kind": "jsonrpc", "url": url })
        }
    };
    let canonical = serde_json::json!({
        "transport": transport_shape,
        "installationScope": canonicalize_json(&Value::Object(installation_scope.clone())),
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    let digest = Sha256::digest(bytes);
    format!("sha256:{}", hex_lower(&digest))
}

/// Classify an `EventDescriptor`'s `_meta["io.holon.consumption"]` declaration.
pub fn classify_consumption_declaration(
    descriptor: &EventDescriptor,
    known_exclusive_source: bool,
) -> Result<ConsumptionPath, SourceHostError> {
    if descriptor.name.trim().is_empty() {
        return Err(SourceHostError::InvalidConsumptionDeclaration(
            "descriptor name must be non-empty",
        ));
    }
    match descriptor.consumption_declaration() {
        Ok(Some(decl)) => match (decl.mode, decl.recovery) {
            (
                EventConsumptionMode::ExclusiveSingleConsumer,
                Some(recovery @ (EventRecoveryMode::Offset | EventRecoveryMode::LiveOnly)),
            ) => Ok(ConsumptionPath::ExclusiveSingleConsumer { recovery }),
            (EventConsumptionMode::Replayable, _) => {
                if known_exclusive_source {
                    Err(SourceHostError::InvalidConsumptionDeclaration(
                        "known exclusive source cannot declare replayable mode",
                    ))
                } else {
                    Ok(ConsumptionPath::ReplayableExistingPath)
                }
            }
            _ => Err(SourceHostError::InvalidConsumptionDeclaration(
                "exclusive declaration requires offset or live_only recovery",
            )),
        },
        Ok(None) => {
            if known_exclusive_source {
                Err(SourceHostError::MissingConsumptionDeclaration {
                    event_name: descriptor.name.clone(),
                })
            } else {
                Ok(ConsumptionPath::ReplayableExistingPath)
            }
        }
        Err(EventConsumptionError::UnsupportedVersion { version }) => {
            Err(SourceHostError::UnsupportedContractVersion { version })
        }
        Err(EventConsumptionError::InvalidDeclaration) => {
            Err(SourceHostError::InvalidConsumptionDeclaration(
                "malformed io.holon.consumption metadata",
            ))
        }
        Err(_) => Err(SourceHostError::InvalidConsumptionDeclaration(
            "unrecognized consumption declaration error",
        )),
    }
}

/// Validate `events/resolve` parameters before sending them over transport.
/// Rejects host-private keys (`ownerAgentId`, `bindingId`, `connectorId`, etc.)
/// and credential-like keys or secret values.
pub fn validate_resolve_params(params: &ResolveEventParams) -> Result<(), SourceHostError> {
    if params.schema_version != CONTRACT_VERSION {
        return Err(SourceHostError::UnsupportedContractVersion {
            version: i64::from(params.schema_version),
        });
    }
    if params.name.trim().is_empty() {
        return Err(SourceHostError::InvalidResolveRequest(
            "resolve request name must be non-empty",
        ));
    }
    scan_resolve_object(&params.arguments)?;
    if let Some(scope) = &params.installation_scope {
        scan_resolve_object(scope)?;
    }
    Ok(())
}

/// Validate `events/resolve` response and derive deterministic
/// `ExclusiveHostKey` and `StreamKey` using RFC 3986 percent-encoding.
pub fn validate_and_derive_source(
    trusted_provider_id: &str,
    expected_recovery: Option<EventRecoveryMode>,
    resolved: &ResolveEventResult,
) -> Result<ValidatedExclusiveSource, SourceHostError> {
    validate_identity_segment(trusted_provider_id, "trustedProviderId")?;

    if resolved.schema_version != CONTRACT_VERSION {
        return Err(SourceHostError::UnsupportedContractVersion {
            version: i64::from(resolved.schema_version),
        });
    }
    if resolved.consumption.mode != EventConsumptionMode::ExclusiveSingleConsumer {
        return Err(SourceHostError::InvalidConsumptionDeclaration(
            "resolve response must declare exclusive_single_consumer mode",
        ));
    }
    let recovery = resolved.consumption.recovery;
    if !matches!(
        recovery,
        EventRecoveryMode::Offset | EventRecoveryMode::LiveOnly
    ) {
        return Err(SourceHostError::InvalidConsumptionDeclaration(
            "resolve response recovery must be offset or live_only",
        ));
    }
    if let Some(expected) = expected_recovery {
        if expected != recovery {
            return Err(SourceHostError::InvalidConsumptionDeclaration(
                "resolve response recovery mismatches descriptor declaration",
            ));
        }
    }

    let env = &resolved.verified_upstream.environment;
    let kind = &resolved.verified_upstream.principal_kind;
    let principal_id = &resolved.verified_upstream.principal_id;
    validate_identity_segment(env, "verifiedUpstream.environment")?;
    validate_identity_segment(kind, "verifiedUpstream.principalKind")?;
    validate_identity_segment(principal_id, "verifiedUpstream.principalId")?;

    let stream_id = &resolved.stream.stream_id;
    validate_identity_segment(stream_id, "stream.streamId")?;

    let digest = &resolved.stream.intake_scope_digest;
    if digest.is_empty()
        || digest.len() > MAX_SCOPE_DIGEST_BYTES
        || digest.chars().any(|c| c.is_control() || c.is_whitespace())
        || contains_credential_marker(digest)
    {
        return Err(SourceHostError::InvalidVerifiedIdentity {
            field: "stream.intakeScopeDigest",
        });
    }

    validate_intake_arguments(&resolved.stream.intake_arguments)?;

    let enc_provider = encode_key_segment(trusted_provider_id);
    let enc_env = encode_key_segment(env);
    let enc_kind = encode_key_segment(kind);
    let enc_principal = encode_key_segment(principal_id);
    let enc_stream = encode_key_segment(stream_id);

    let host_key_raw = format!("host:v1:{enc_provider}:{enc_env}:{enc_kind}:{enc_principal}");
    let stream_key_raw =
        format!("stream:v1:{enc_provider}:{enc_env}:{enc_kind}:{enc_principal}:{enc_stream}");
    if host_key_raw.len() > MAX_KEY_BYTES || stream_key_raw.len() > MAX_KEY_BYTES {
        return Err(SourceHostError::InvalidVerifiedIdentity {
            field: "derived_key_length",
        });
    }

    let canonical_intake_arguments =
        canonical_json_string(&Value::Object(resolved.stream.intake_arguments.clone()));

    Ok(ValidatedExclusiveSource {
        exclusive_host_key: ExclusiveHostKey(host_key_raw),
        stream_key: StreamKey(stream_key_raw),
        trusted_provider_id: trusted_provider_id.to_owned(),
        environment: env.clone(),
        principal_kind: kind.clone(),
        principal_id: principal_id.clone(),
        stream_id: stream_id.clone(),
        recovery_mode: recovery,
        intake_scope_digest: digest.clone(),
        intake_arguments: resolved.stream.intake_arguments.clone(),
        canonical_intake_arguments,
    })
}

/// RFC 3986 percent-encoding with uppercase hex over UTF-8 bytes, keeping
/// unreserved `[A-Za-z0-9._~-]` verbatim.
pub fn encode_key_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX_UPPER[(b >> 4) as usize]);
            out.push(HEX_UPPER[(b & 0x0f) as usize]);
        }
    }
    out
}

pub fn validate_identity_segment(val: &str, field: &'static str) -> Result<(), SourceHostError> {
    if val.is_empty() || val.len() > MAX_IDENTITY_BYTES {
        return Err(SourceHostError::InvalidVerifiedIdentity { field });
    }
    if val
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '@' | '?' | '#'))
    {
        return Err(SourceHostError::InvalidVerifiedIdentity { field });
    }
    if contains_credential_marker(val) || contains_credential_value(val) {
        return Err(SourceHostError::InvalidVerifiedIdentity { field });
    }
    Ok(())
}

pub fn validate_intake_arguments(args: &Map<String, Value>) -> Result<(), SourceHostError> {
    for (key, value) in args {
        if is_forbidden_intake_argument_key(key) {
            return Err(SourceHostError::InvalidIntakeArguments {
                detail: "forbidden per-subscription or host-private key in intakeArguments",
            });
        }
        if is_forbidden_credential_key(key) {
            return Err(SourceHostError::InvalidIntakeArguments {
                detail: "credential-like key in intakeArguments",
            });
        }
        scan_intake_value(value)?;
    }
    Ok(())
}

fn scan_intake_value(value: &Value) -> Result<(), SourceHostError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if is_forbidden_intake_argument_key(k) {
                    return Err(SourceHostError::InvalidIntakeArguments {
                        detail: "forbidden per-subscription or host-private nested key in intakeArguments",
                    });
                }
                if is_forbidden_credential_key(k) {
                    return Err(SourceHostError::InvalidIntakeArguments {
                        detail: "credential-like nested key in intakeArguments",
                    });
                }
                scan_intake_value(v)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                scan_intake_value(item)?;
            }
        }
        Value::String(s) => {
            if contains_credential_value(s) {
                return Err(SourceHostError::InvalidIntakeArguments {
                    detail: "credential-like value in intakeArguments",
                });
            }
        }
        _ => {}
    }
    Ok(())
}

fn scan_resolve_object(map: &Map<String, Value>) -> Result<(), SourceHostError> {
    for (k, v) in map {
        if is_forbidden_resolve_private_key(k) {
            return Err(SourceHostError::InvalidResolveRequest(
                "host-private identifier is forbidden in events/resolve request",
            ));
        }
        if is_forbidden_credential_key(k) {
            return Err(SourceHostError::InvalidResolveRequest(
                "credential-like key is forbidden in events/resolve request",
            ));
        }
        scan_resolve_value(v)?;
    }
    Ok(())
}

fn scan_resolve_value(value: &Value) -> Result<(), SourceHostError> {
    match value {
        Value::Object(map) => scan_resolve_object(map),
        Value::Array(items) => {
            for item in items {
                scan_resolve_value(item)?;
            }
            Ok(())
        }
        Value::String(s) => {
            if contains_credential_value(s) {
                return Err(SourceHostError::InvalidResolveRequest(
                    "credential-like value is forbidden in events/resolve request",
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn normalize_key_identifier(key: &str) -> String {
    key.chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_forbidden_intake_argument_key(key: &str) -> bool {
    let normalized = normalize_key_identifier(key);
    FORBIDDEN_INTAKE_ARGUMENT_KEYS
        .iter()
        .any(|forbidden| normalize_key_identifier(forbidden) == normalized)
}

fn is_forbidden_resolve_private_key(key: &str) -> bool {
    let normalized = normalize_key_identifier(key);
    FORBIDDEN_RESOLVE_PRIVATE_KEYS
        .iter()
        .any(|forbidden| normalize_key_identifier(forbidden) == normalized)
}

fn is_forbidden_credential_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    let compact = normalize_key_identifier(key);
    const NEEDLES: &[&str] = &[
        "token",
        "secret",
        "password",
        "passwd",
        "apikey",
        "authorization",
        "bearer",
        "cookie",
        "privatekey",
        "appsecret",
    ];
    NEEDLES
        .iter()
        .any(|needle| lower.contains(needle) || compact.contains(needle))
}

fn contains_credential_marker(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if [
        "token", "secret", "bearer", "password", "api_key", "api-key", "apikey",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return true;
    }
    // Reject Telegram bot token prefixes such as `bot7700112233:...`.
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() {
        if &bytes[i..i + 3] == b"bot" && bytes[i + 3].is_ascii_digit() {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b':' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn contains_credential_value(value: &str) -> bool {
    if has_prefixed_secret(value, "ghp_", 20, |b| b.is_ascii_alphanumeric())
        || has_prefixed_secret(value, "github_pat_", 20, |b| {
            b.is_ascii_alphanumeric() || b == b'_'
        })
        || has_prefixed_secret(value, "sk-", 20, |b| b.is_ascii_alphanumeric())
    {
        return true;
    }
    // `Bearer <16+ token chars>`
    if let Some(idx) = value.find("Bearer") {
        let rest = &value[idx + "Bearer".len()..];
        let trimmed = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if trimmed.len() != rest.len() {
            let count = trimmed
                .bytes()
                .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                .count();
            if count >= 16 {
                return true;
            }
        }
    }
    // Telegram bot token shape: `<8..=11 digits>:<30+ [A-Za-z0-9_-]>`
    let bytes = value.as_bytes();
    for (colon_idx, &b) in bytes.iter().enumerate() {
        if b != b':' {
            continue;
        }
        let mut digits = 0usize;
        let mut left = colon_idx;
        while left > 0 && bytes[left - 1].is_ascii_digit() {
            left -= 1;
            digits += 1;
        }
        if !(8..=11).contains(&digits) {
            continue;
        }
        let suffix_len = bytes[colon_idx + 1..]
            .iter()
            .take_while(|&&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            .count();
        if suffix_len >= 30 {
            return true;
        }
    }
    false
}

fn has_prefixed_secret(
    value: &str,
    prefix: &str,
    min_len: usize,
    is_char: impl Fn(u8) -> bool,
) -> bool {
    let mut rest = value;
    while let Some(idx) = rest.find(prefix) {
        let after = &rest[idx + prefix.len()..];
        let len = after.bytes().take_while(|&b| is_char(b)).count();
        if len >= min_len {
            return true;
        }
        rest = after;
    }
    false
}

pub(super) fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(obj) => {
            let mut entries: Vec<_> = obj.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            let mut out = Map::new();
            for (k, v) in entries {
                out.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

pub(super) fn canonical_json_string(value: &Value) -> String {
    serde_json::to_string(&canonicalize_json(value)).unwrap_or_else(|_| "{}".to_owned())
}

const HEX_UPPER: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'A', 'B', 'C', 'D', 'E', 'F',
];

fn hex_lower(bytes: &[u8]) -> String {
    const HEX_LOWER: [u8; 16] = *b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0f) as usize] as char);
    }
    out
}
