use super::*;

pub use holon_provider::config::{
    credential_store_lock_path, load_credential_store_at, save_credential_store_at,
    CredentialProfileFile, CredentialStoreFile, CredentialStoreLock, OAuthCredentialState,
    OAuthTokenAuthMethod,
};

const CREDENTIAL_STORE_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct CredentialProfileStatus {
    pub profile: String,
    pub kind: String,
    pub configured: bool,
    #[serde(default)]
    pub has_material: bool,
    #[serde(default)]
    pub has_username: bool,
    #[serde(default)]
    pub has_password: bool,
    #[serde(default)]
    pub has_oauth: bool,
    #[serde(default)]
    pub field_keys: Vec<String>,
    #[serde(default)]
    pub header_keys: Vec<String>,
}

impl CredentialProfileStatus {
    fn from_entry(profile: String, entry: &CredentialProfileFile) -> Self {
        Self {
            profile,
            kind: entry.kind.as_str().to_string(),
            configured: entry.is_configured(),
            has_material: !entry.material.trim().is_empty(),
            has_username: entry
                .username
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty()),
            has_password: entry
                .password
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty()),
            has_oauth: entry.oauth.is_some(),
            field_keys: entry.fields.keys().cloned().collect(),
            header_keys: entry.headers.keys().cloned().collect(),
        }
    }
}

pub fn credential_store_path(home_dir: &Path) -> PathBuf {
    home_dir.join("credentials.json")
}

pub fn validate_http_connector_credential_profile(profile: &CredentialProfileFile) -> Result<()> {
    if !profile.headers.is_empty() {
        return Err(anyhow!(
            "non-MCP connectors do not support credential profile header templates; \
             select a Bearer or Basic profile without headers"
        ));
    }
    Ok(())
}

pub fn set_credential_profile_at(
    path: &Path,
    profile: &str,
    kind: CredentialKind,
    material: String,
) -> Result<CredentialProfileStatus> {
    if material.trim().is_empty() {
        return Err(anyhow!("credential material must not be empty"));
    }
    write_credential_profile_at(path, profile, CredentialProfileFile::new(kind, material))
}

pub fn write_credential_profile_at(
    path: &Path,
    profile: &str,
    entry: CredentialProfileFile,
) -> Result<CredentialProfileStatus> {
    let profile = normalize_credential_profile_id(profile)?;
    let kind = entry.kind;
    validate_stored_credential_kind(kind)?;
    if !entry.is_configured() {
        return Err(anyhow!(
            "credential profile must have non-empty material or fields"
        ));
    }
    let status = CredentialProfileStatus::from_entry(profile.clone(), &entry);
    let _lock = CredentialStoreLock::acquire_blocking(path, CREDENTIAL_STORE_LOCK_TIMEOUT)?;
    let mut store = load_credential_store_at(path)?;
    store.profiles.insert(profile, entry);
    save_credential_store_at(path, &store)?;
    Ok(status)
}

/// Validate explicit fields and canonicalize header names before storing a
/// profile supplied by the CLI or runtime credential API.
pub fn normalize_credential_profile_fields(
    mut entry: CredentialProfileFile,
) -> Result<CredentialProfileFile> {
    if entry.fields.keys().any(|key| {
        key.is_empty()
            || key.chars().any(|c| c.is_control() || c.is_whitespace())
            || key.contains(['{', '}'])
    }) {
        return Err(anyhow!("invalid credential field name"));
    }
    let mut headers = BTreeMap::new();
    for (name, value) in entry.headers {
        let name = http::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| anyhow!("invalid credential header name"))?;
        http::header::HeaderValue::from_str(&value)
            .map_err(|_| anyhow!("invalid credential header template"))?;
        if headers.insert(name.as_str().to_string(), value).is_some() {
            return Err(anyhow!("duplicate credential header name"));
        }
    }
    entry.headers = headers;
    Ok(entry)
}

pub fn remove_credential_profile_at(path: &Path, profile: &str) -> Result<CredentialProfileStatus> {
    let profile = normalize_credential_profile_id(profile)?;
    let _lock = CredentialStoreLock::acquire_blocking(path, CREDENTIAL_STORE_LOCK_TIMEOUT)?;
    let mut store = load_credential_store_at(path)?;
    let removed = store.profiles.remove(&profile);
    save_credential_store_at(path, &store)?;
    Ok(CredentialProfileStatus {
        profile,
        kind: removed
            .map(|entry| entry.kind.as_str().to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        configured: false,
        has_material: false,
        has_username: false,
        has_password: false,
        has_oauth: false,
        field_keys: Vec::new(),
        header_keys: Vec::new(),
    })
}

pub fn list_credential_profiles_at(path: &Path) -> Result<Vec<CredentialProfileStatus>> {
    let store = load_credential_store_at(path)?;
    Ok(store
        .profiles
        .into_iter()
        .map(|(profile, entry)| CredentialProfileStatus::from_entry(profile, &entry))
        .collect())
}

#[doc(hidden)]
pub fn normalize_credential_profile_id(profile: &str) -> Result<String> {
    let trimmed = profile.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("credential profile id must not be empty"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(anyhow!(
            "credential profile id must not contain control characters"
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_stored_credential_kind(kind: CredentialKind) -> Result<()> {
    match kind {
        CredentialKind::ApiKey
        | CredentialKind::BearerToken
        | CredentialKind::OAuth
        | CredentialKind::SessionToken => Ok(()),
        CredentialKind::AwsSdk | CredentialKind::None => Err(anyhow!(
            "credential profiles support api_key|bearer_token|oauth|session_token"
        )),
    }
}

#[doc(hidden)]
pub fn config_uses_credential_profiles(config: &HolonConfigFile) -> bool {
    config
        .providers
        .values()
        .any(|provider| provider.auth.source == CredentialSource::AuthProfile)
        || config
            .web
            .providers
            .values()
            .any(|p| p.credential_profile.is_some())
        || config
            .agent_templates
            .remote_sources
            .values()
            .any(|source| source.credential_profile.is_some())
        || config
            .runtime
            .observability
            .otlp
            .credential_profile
            .is_some()
        || config
            .connectors
            .instances
            .values()
            .any(|installation| installation.credential_profile.is_some())
}
