use std::{
    collections::BTreeMap,
    fmt, fs,
    io::Write,
    net::IpAddr,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::normalize_credential_profile_id;

/// Name of the built-in local daemon profile. Cannot be added, overwritten, paired, or removed.
pub const LOCAL_PROFILE_NAME: &str = "local";

const MAX_PROFILE_NAME_LEN: usize = 64;
const MAX_URL_INPUT_LEN: usize = 2048;

/// Storage backend for Holon CLI/TUI/Agent shared sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStoreBackendMode {
    /// System secure storage (macOS Keychain / Linux Secret Service). Default; never silently degrades.
    #[default]
    System,
    /// Explicitly enabled restricted-permission local file (`$HOLON_HOME/sessions.json`, mode 0600).
    File,
}

impl SessionStoreBackendMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::File => "file",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "system" | "keyring" => Ok(Self::System),
            "file" => Ok(Self::File),
            other => bail!("invalid session store backend {other:?}; expected `system` or `file`"),
        }
    }
}

/// Top-level session store preference stored in `$HOLON_HOME/profiles.toml` (metadata only, no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionStoreConfigFile {
    pub backend: SessionStoreBackendMode,
}

/// One user-managed remote connection profile in `$HOLON_HOME/profiles.toml`.
/// Contains ONLY connection metadata and an optional reference to `credentials.json`.
/// Never stores raw tokens, session secrets, or pairing tickets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionProfileEntry {
    /// Canonical origin URL (`http(s)://host[:port]`, no path prefix/userinfo/query/fragment).
    pub url: String,
    /// Optional credential profile name in `$HOLON_HOME/credentials.json` (static token reference only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// Canonical origin URL for which LAN plaintext HTTP risk was explicitly confirmed on this profile.
    /// Bound strictly to this profile and exact normalized origin; changing URL or recreating the profile
    /// invalidates the confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_http_confirmed_url: Option<String>,
    /// Unique identifier generated when this profile is created so recreating a removed profile with
    /// the same name and URL never inherits a prior session.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance_id: String,
}

impl ConnectionProfileEntry {
    pub fn new(
        origin: &NormalizedOrigin,
        credential: Option<String>,
        lan_http_confirmed: bool,
    ) -> Result<Self> {
        let credential = credential
            .map(|value| normalize_credential_profile_id(&value))
            .transpose()?;
        let lan_http_confirmed_url = lan_http_confirmed.then(|| origin.canonical.clone());
        Ok(Self {
            url: origin.canonical.clone(),
            credential,
            lan_http_confirmed_url,
            instance_id: uuid::Uuid::new_v4().to_string(),
        })
    }

    pub fn is_lan_http_confirmed_for_current_url(&self) -> bool {
        self.lan_http_confirmed_url
            .as_deref()
            .is_some_and(|confirmed| confirmed == self.url)
    }

    pub fn confirm_lan_http_for_current_url(&mut self) {
        self.lan_http_confirmed_url = Some(self.url.clone());
    }

    pub fn normalized_origin(&self) -> Result<NormalizedOrigin> {
        normalize_profile_origin(&self.url)
    }
}

/// Persisted `$HOLON_HOME/profiles.toml` schema.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProfilesConfigFile {
    pub session_store: SessionStoreConfigFile,
    pub profiles: BTreeMap<String, ConnectionProfileEntry>,
}

/// Canonical validated origin URL (`http://` or `https://`, host, optional non-default port).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedOrigin {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub effective_port: u16,
    pub canonical: String,
}

impl NormalizedOrigin {
    pub fn is_https(&self) -> bool {
        self.scheme == "https"
    }

    pub fn is_http(&self) -> bool {
        self.scheme == "http"
    }

    /// Host string suitable for `IpAddr::from_str` / `tokio::net::lookup_host` (unbracketed IPv6).
    pub fn host_for_dial(&self) -> &str {
        self.host.trim_start_matches('[').trim_end_matches(']')
    }

    /// Parse literal IP address if the host is an IP literal.
    pub fn literal_ip(&self) -> Option<IpAddr> {
        self.host_for_dial().parse::<IpAddr>().ok()
    }

    pub fn as_str(&self) -> &str {
        &self.canonical
    }
}

impl fmt::Display for NormalizedOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

/// Redacted pairing ticket wrapper so secrets never appear in `Debug` or logs.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedPairingTicket(String);

impl RedactedPairingTicket {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedPairingTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Parsed pairing link (`<origin>/login#pair=<64-hex-ticket>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPairingLink {
    pub origin: NormalizedOrigin,
    pub ticket: RedactedPairingTicket,
}

/// Path to `$HOLON_HOME/profiles.toml`.
pub fn profiles_config_path(home_dir: &Path) -> PathBuf {
    home_dir.join("profiles.toml")
}

/// Validate a profile name for selection (`local` or user-defined).
pub fn normalize_profile_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("profile name must not be empty");
    }
    if trimmed.len() > MAX_PROFILE_NAME_LEN {
        bail!("profile name must be at most {MAX_PROFILE_NAME_LEN} characters");
    }
    if trimmed.eq_ignore_ascii_case(LOCAL_PROFILE_NAME) {
        return Ok(LOCAL_PROFILE_NAME.to_string());
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        bail!("profile name must not be empty");
    };
    if !first.is_ascii_alphanumeric() {
        bail!(
            "invalid profile name {trimmed:?}: must start with an ASCII letter or digit and contain only ASCII letters, digits, '-', '_', or '.'"
        );
    }
    if trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        bail!(
            "invalid profile name {trimmed:?}: must contain only ASCII letters, digits, '-', '_', or '.' (and no '..')"
        );
    }
    Ok(trimmed.to_string())
}

/// Validate a profile name for mutating commands (`add`, `pair`, `remove`).
/// Built-in `local` can never be added, overwritten, paired, or deleted.
pub fn validate_mutable_profile_name(raw: &str) -> Result<String> {
    let normalized = normalize_profile_name(raw)?;
    if normalized == LOCAL_PROFILE_NAME {
        bail!("built-in profile `{LOCAL_PROFILE_NAME}` cannot be overwritten or removed");
    }
    Ok(normalized)
}

/// Validate and canonicalize a profile origin URL (`scheme://host[:port]`).
/// Rejects path prefixes, embedded userinfo, query strings, fragments, and unroutable
/// unspecified listen addresses (`0.0.0.0`, `::`).
pub fn normalize_profile_origin(raw: &str) -> Result<NormalizedOrigin> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("profile URL must not be empty");
    }
    if trimmed.len() > MAX_URL_INPUT_LEN {
        bail!("profile URL exceeds maximum length of {MAX_URL_INPUT_LEN} characters");
    }
    if trimmed.chars().any(char::is_control) {
        bail!("profile URL must not contain control characters");
    }
    if trimmed.contains('?') {
        bail!("profile URL must not include a query string; only origin (scheme://host[:port]) is supported");
    }
    if trimmed.contains('#') {
        bail!("profile URL must not include a fragment; only origin (scheme://host[:port]) is supported");
    }
    if authority_has_at_sign(trimmed) {
        bail!("profile URL must not include embedded credentials (userinfo)");
    }

    let parsed = Url::parse(trimmed).map_err(|_| {
        anyhow!("invalid profile URL: expected an origin like https://host or http://host:port")
    })?;
    let scheme = match parsed.scheme() {
        "http" => "http",
        "https" => "https",
        other => bail!("profile URL must use http or https, got {other:?}"),
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("profile URL must not include embedded credentials (userinfo)");
    }
    if parsed.query().is_some() {
        bail!("profile URL must not include a query string; only origin (scheme://host[:port]) is supported");
    }
    if parsed.fragment().is_some() {
        bail!("profile URL must not include a fragment; only origin (scheme://host[:port]) is supported");
    }
    // Only root path (`/` or empty) is permitted; path prefixes such as `/api` or `/holon`
    // and double-slash paths (`//`) are rejected.
    if parsed.path() != "/" && !parsed.path().is_empty() {
        bail!(
            "profile URL must not include a path prefix ({:?}); only origin (scheme://host[:port]) is supported",
            parsed.path()
        );
    }
    // Reject trailing `//` after authority (e.g. `https://example.com//`) even if normalized.
    if let Some(after_scheme) = trimmed.split_once("://").map(|(_, rest)| rest) {
        if let Some(slash_idx) = after_scheme.find('/') {
            let suffix = &after_scheme[slash_idx..];
            if suffix != "/" {
                bail!(
                    "profile URL must not include a path prefix ({suffix:?}); only origin (scheme://host[:port]) is supported"
                );
            }
        }
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("profile URL must include a host"))?
        .to_ascii_lowercase();
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if ip.is_unspecified() {
            bail!("profile URL must use a client-reachable host, not {unbracketed}");
        }
    }
    if host == "0.0.0.0" || host == "::" || host == "[::]" {
        bail!("profile URL must use a client-reachable host, not {host}");
    }

    // `Url::port()` already returns `None` when the port equals the scheme's default (80 / 443).
    let port = parsed.port();
    let effective_port = parsed
        .port_or_known_default()
        .ok_or_else(|| anyhow!("profile URL is missing a known port"))?;
    let canonical = match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    };

    Ok(NormalizedOrigin {
        scheme: scheme.to_string(),
        host,
        port,
        effective_port,
        canonical,
    })
}

/// Parse a Holon pairing link (`<origin>/login#pair=<64-hex-ticket>`) independently from
/// ordinary profile origin URLs. Never includes the raw link or ticket in error messages.
pub fn parse_pairing_link(raw: &str) -> Result<ParsedPairingLink> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("pairing link must not be empty");
    }
    if trimmed.len() > MAX_URL_INPUT_LEN {
        bail!("pairing link exceeds maximum length of {MAX_URL_INPUT_LEN} characters");
    }
    if trimmed.chars().any(char::is_control) {
        bail!("pairing link must not contain control characters");
    }
    if authority_has_at_sign(trimmed) {
        bail!("pairing link must not include embedded credentials");
    }

    let parsed = Url::parse(trimmed).map_err(|_| {
        anyhow!("invalid pairing link format; expected <origin>/login#pair=<ticket>")
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => bail!("pairing link must use http or https"),
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("pairing link must not include embedded credentials");
    }
    if parsed.query().is_some()
        || trimmed
            .split('#')
            .next()
            .is_some_and(|head| head.contains('?'))
    {
        bail!("pairing link must not include a query string");
    }
    if parsed.path() != "/login" {
        bail!("pairing link path must be `/login` without a subpath prefix");
    }
    let fragment = parsed
        .fragment()
        .ok_or_else(|| anyhow!("pairing link is missing the `#pair=<ticket>` fragment"))?;
    let ticket = fragment
        .strip_prefix("pair=")
        .ok_or_else(|| anyhow!("pairing link fragment must start with `pair=`"))?;
    if ticket.len() != 64 || !ticket.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("pairing link contains an invalid pairing ticket");
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("pairing link is missing a host"))?;
    let origin_raw = match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    };
    let origin = normalize_profile_origin(&origin_raw)?;

    Ok(ParsedPairingLink {
        origin,
        ticket: RedactedPairingTicket(ticket.to_string()),
    })
}

fn authority_has_at_sign(raw: &str) -> bool {
    let Some((_, rest)) = raw.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.contains('@')
}

/// Load and validate `$HOLON_HOME/profiles.toml`. Missing file returns empty default config.
pub fn load_profiles_config_at(path: &Path) -> Result<ProfilesConfigFile> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProfilesConfigFile::default());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()))
        }
    };
    let mut config: ProfilesConfigFile =
        toml::from_str(&content).with_context(|| format!("failed to parse {}", path.display()))?;
    validate_and_normalize_profiles_config(&mut config)?;
    Ok(config)
}

fn validate_and_normalize_profiles_config(config: &mut ProfilesConfigFile) -> Result<()> {
    let mut normalized_profiles = BTreeMap::new();
    for (raw_name, mut entry) in std::mem::take(&mut config.profiles) {
        let name = validate_mutable_profile_name(&raw_name)?;
        let origin = normalize_profile_origin(&entry.url)
            .with_context(|| format!("invalid URL in profile {name:?}"))?;
        entry.url = origin.canonical;
        if let Some(credential) = entry.credential.take() {
            entry.credential = Some(
                normalize_credential_profile_id(&credential)
                    .with_context(|| format!("invalid credential reference in profile {name:?}"))?,
            );
        }
        if let Some(confirmed) = entry.lan_http_confirmed_url.take() {
            let confirmed_origin = normalize_profile_origin(&confirmed)
                .with_context(|| format!("invalid lan_http_confirmed_url in profile {name:?}"))?;
            entry.lan_http_confirmed_url = Some(confirmed_origin.canonical);
        }
        if entry.instance_id.trim().is_empty() {
            entry.instance_id = format!("legacy:{name}:{}", entry.url);
        }
        if normalized_profiles.insert(name.clone(), entry).is_some() {
            bail!("duplicate profile {name:?} in profiles.toml");
        }
    }
    config.profiles = normalized_profiles;
    Ok(())
}

/// Exclusive read-modify-write transaction for `$HOLON_HOME/profiles.toml`.
pub struct ProfilesConfigTransaction {
    path: PathBuf,
    _lock: fs::File,
}

impl ProfilesConfigTransaction {
    pub fn begin(path: &Path) -> Result<Self> {
        let parent = profiles_parent(path);
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
        let lock_path = path.with_extension("toml.lock");
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options
            .open(&lock_path)
            .with_context(|| format!("failed to open {}", lock_path.display()))?;
        fs2::FileExt::lock_exclusive(&lock)
            .with_context(|| format!("failed to lock {}", lock_path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            _lock: lock,
        })
    }

    pub fn load(&self) -> Result<ProfilesConfigFile> {
        load_profiles_config_at(&self.path)
    }

    pub fn save(&self, config: &ProfilesConfigFile) -> Result<()> {
        let mut validated = config.clone();
        validate_and_normalize_profiles_config(&mut validated)?;
        let content =
            toml::to_string_pretty(&validated).context("failed to serialize profiles.toml")?;
        let parent = profiles_parent(&self.path);
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temporary
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        temporary.write_all(content.as_bytes())?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.path).map_err(|error| {
            anyhow!("failed to replace {}: {}", self.path.display(), error.error)
        })?;
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

fn profiles_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(test)]
mod tests;
