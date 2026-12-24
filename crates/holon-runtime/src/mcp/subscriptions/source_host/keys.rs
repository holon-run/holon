//! Deterministic host-key derivation, trusted provider classification, and
//! consumption-declaration validation for MCP event sources (`#5620`).

use super::SourceHostError;
use holon_config::{
    ConnectorInstanceConfigFile, ConnectorPackageProtocol, ConnectorPackageSource,
    ConnectorTransportConfigFile,
};
use std::{fmt, path::Path};
use uxc_mcp::{EventConsumptionError, EventConsumptionMode, EventDescriptor};

const MAX_IDENTITY_BYTES: usize = 128;
const MAX_KEY_BYTES: usize = 512;

/// Daemon-local exclusive collector lease key:
/// `host:v1:<trusted_provider_id>:<verified_environment>:<verified_principal_kind>:<verified_principal_id>`
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExclusiveHostKey(String);

impl ExclusiveHostKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Derive a validated, RFC 3986 percent-encoded [`ExclusiveHostKey`] from
    /// host-verified identity components without calling any legacy RPC.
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

/// Classification of an `EventDescriptor`'s consumption path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumptionPath {
    /// Known exclusive provider (`telegram-mcp` or `feishu-mcp`) using standard
    /// MCP Events Push (`events/stream` + host identity verification + lease).
    ExclusiveStandardPush,
    /// Replayable or ordinary standard source (`events/poll` via Replayable
    /// Stream or `McpServerHost`, or generic `events/stream`).
    ReplayableExistingPath,
}

/// Derive a Holon-trusted provider identifier from an operator-registered
/// connector installation. Never trusts plugin self-reporting or connector aliases.
pub fn derive_trusted_provider_id(installation: &ConnectorInstanceConfigFile) -> Option<String> {
    match &installation.transport {
        ConnectorTransportConfigFile::Package {
            source: ConnectorPackageSource::Official,
            id,
            protocol: Some(ConnectorPackageProtocol::Mcp) | None,
            mcp_transport: None | Some(holon_config::ConnectorPackageMcpTransport::Stdio),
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

/// Returns true when the Holon-derived trusted provider identifier belongs to a
/// known exclusive single-consumer plugin (`telegram-mcp`, `feishu-mcp`).
pub fn is_known_exclusive_provider(trusted_provider_id: Option<&str>) -> bool {
    matches!(trusted_provider_id, Some("telegram-mcp" | "feishu-mcp"))
}

/// Returns true when the trusted provider or descriptor name belongs to a known
/// exclusive single-consumer source that must never fall back to per-binding
/// `events/poll`.
pub fn is_known_exclusive_source(trusted_provider_id: Option<&str>, event_name: &str) -> bool {
    is_known_exclusive_provider(trusted_provider_id)
        || matches!(
            event_name,
            "telegram.bot.updates" | "feishu.chat.messages" | "feishu.mentions"
        )
}

/// Classify an `EventDescriptor`'s `_meta["io.holon.consumption"]` declaration.
///
/// Any descriptor declaring legacy `exclusive_single_consumer` (the retired
/// `events/resolve` + `events/collect` contract) is rejected immediately with
/// [`SourceHostError::LegacyExclusiveProtocolRemoved`].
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
        Ok(Some(decl)) => match decl.mode {
            EventConsumptionMode::ExclusiveSingleConsumer => {
                Err(SourceHostError::LegacyExclusiveProtocolRemoved {
                    event_name: descriptor.name.clone(),
                })
            }
            EventConsumptionMode::Replayable => {
                if known_exclusive_source {
                    Err(SourceHostError::InvalidConsumptionDeclaration(
                        "known exclusive source cannot declare replayable mode",
                    ))
                } else {
                    Ok(ConsumptionPath::ReplayableExistingPath)
                }
            }
            _ => Err(SourceHostError::InvalidConsumptionDeclaration(
                "unsupported io.holon.consumption mode",
            )),
        },
        Ok(None) => {
            if known_exclusive_source {
                Ok(ConsumptionPath::ExclusiveStandardPush)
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

const HEX_UPPER: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'A', 'B', 'C', 'D', 'E', 'F',
];
