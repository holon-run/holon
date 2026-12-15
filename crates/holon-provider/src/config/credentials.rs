use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use super::CredentialKind;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CredentialStoreFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, CredentialProfileFile>,
}

impl CredentialStoreFile {
    /// Secret consumers without a verified HTTP target and mapping must use
    /// this lookup, including on reload. A matching kind is not authorization.
    pub fn unbound_profile(&self, id: &str) -> Result<Option<&CredentialProfileFile>> {
        let entry = self.profiles.get(id);
        if entry.is_some_and(|profile| profile.http_binding.is_some()) {
            return Err(anyhow!("credential profile is bound to an HTTP connector"));
        }
        Ok(entry)
    }
}

/// Persisted OAuth2 token and refresh metadata stored inside
/// `$HOLON_HOME/credentials.json` for host-managed integrations (such as MCP
/// plugins) without touching `~/.uxc/`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct OAuthCredentialState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint_auth_method: Option<OAuthTokenAuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Unix epoch seconds when `access_token` expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OAuthTokenAuthMethod {
    None,
    ClientSecretBasic,
    ClientSecretPost,
}

impl OAuthTokenAuthMethod {
    pub fn authenticate<'a>(
        self,
        request: reqwest::RequestBuilder,
        form: &mut Vec<(&'a str, &'a str)>,
        id: Option<&'a str>,
        secret: Option<&'a str>,
    ) -> Result<reqwest::RequestBuilder> {
        if self == Self::ClientSecretBasic {
            let id = id.ok_or_else(|| anyhow!("OAuth client ID missing"))?;
            let secret = secret.ok_or_else(|| anyhow!("OAuth client secret missing"))?;
            let encode = |value: &str| {
                url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
            };
            return Ok(request.basic_auth(encode(id), Some(encode(secret))));
        }
        if let Some(id) = id {
            form.push(("client_id", id));
        }
        if self == Self::ClientSecretPost {
            if let Some(secret) = secret {
                form.push(("client_secret", secret));
            }
        }
        Ok(request)
    }
}

/// A host confirmation, not a property supplied by an installed connector.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HttpCredentialBinding {
    pub target: String,
    pub auth: HttpConnectorAuth,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum HttpConnectorAuth {
    None {},
    Bearer {},
    Basic {},
    Headers {
        fields: Vec<HttpCredentialField>,
        headers: Vec<HttpCredentialHeader>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HttpCredentialField {
    pub name: String,
    pub sensitive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HttpCredentialHeader {
    pub name: String,
    pub template: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CredentialProfileFile {
    pub kind: CredentialKind,
    #[serde(default)]
    pub material: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_binding: Option<HttpCredentialBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthCredentialState>,
}

impl Default for CredentialProfileFile {
    fn default() -> Self {
        Self {
            kind: CredentialKind::None,
            material: String::new(),
            username: None,
            password: None,
            fields: BTreeMap::new(),
            headers: BTreeMap::new(),
            http_binding: None,
            oauth: None,
        }
    }
}

impl CredentialProfileFile {
    pub fn new(kind: CredentialKind, material: String) -> Self {
        Self {
            kind,
            material,
            ..Self::default()
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.material.trim().is_empty()
            || self
                .username
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
            || self
                .password
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
            || self.fields.values().any(|value| !value.trim().is_empty())
            || self.headers.values().any(|value| !value.trim().is_empty())
            || self.oauth.as_ref().is_some_and(|oauth| {
                oauth
                    .access_token
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
                    || oauth
                        .refresh_token
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
            })
    }

    /// Resolve the primary bearer/API secret, preferring a non-empty OAuth
    /// `access_token` when present before falling back to `material`.
    pub fn primary_secret(&self) -> Option<&str> {
        if let Some(token) = self
            .oauth
            .as_ref()
            .and_then(|oauth| oauth.access_token.as_deref())
            .filter(|token| !token.trim().is_empty())
        {
            return Some(token);
        }
        let trimmed = self.material.trim();
        if !trimmed.is_empty() {
            return Some(self.material.as_str());
        }
        None
    }

    /// Resolve a named placeholder field for controlled template expansion.
    pub fn resolve_field(&self, name: &str) -> Option<&str> {
        match name {
            "secret" | "material" | "token" => self.primary_secret(),
            "username" => self.username.as_deref(),
            "password" => self.password.as_deref(),
            "access_token" => self
                .oauth
                .as_ref()
                .and_then(|oauth| oauth.access_token.as_deref())
                .or_else(|| self.primary_secret()),
            "refresh_token" => self
                .oauth
                .as_ref()
                .and_then(|oauth| oauth.refresh_token.as_deref()),
            other => self.fields.get(other).map(String::as_str),
        }
    }
}

pub fn load_credential_store_at(path: &Path) -> Result<CredentialStoreFile> {
    if !path.exists() {
        return Ok(CredentialStoreFile::default());
    }
    ensure_owner_only_file(path)?;
    let content =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    // A data error from serde may include the invalid value, which could be
    // secret material. Surface its location but never the original value.
    serde_json::from_str(&content).map_err(|error| {
        anyhow::anyhow!(
            "failed to parse {} at line {} column {}",
            path.display(),
            error.line(),
            error.column()
        )
    })
}

pub fn save_credential_store_at(path: &Path, store: &CredentialStoreFile) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("credential store path {} has no parent", path.display()))?;
    fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;
    let content =
        serde_json::to_string_pretty(store).context("failed to serialize credential store")?;

    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("credentials.json");
    let temp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp_path)
            .with_context(|| format!("failed to open {}", temp_path.display()))?;
        file.write_all(content.as_bytes())
            .with_context(|| format!("failed to write {}", temp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync {}", temp_path.display()))?;
        fs::rename(&temp_path, path)
            .with_context(|| format!("failed to replace {}", path.display()))?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

fn ensure_owner_only_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata =
            fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(anyhow!(
                "credential store {} must be owner-only; found mode {:o}. Fix it with: chmod 600 {}",
                path.display(),
                mode,
                path.display()
            ));
        }
    }
    let _ = path;
    Ok(())
}

/// Canonical marker lock path paired with a `$HOLON_HOME/credentials.json` file.
pub fn credential_store_lock_path(store_path: &Path) -> PathBuf {
    store_path.with_extension("json.lock")
}

/// Inter-process advisory lock guarding read-modify-write mutations to `credentials.json`.
///
/// Uses an owner-only `O_CREAT | O_EXCL` marker file (`credentials.json.lock`) compatible
/// with provider OAuth refresh locks so CLI mutations, provider refreshes, and MCP host
/// refreshes serialize safely across processes.
pub struct CredentialStoreLock {
    path: PathBuf,
}

impl CredentialStoreLock {
    /// Attempt a single non-blocking acquire at an explicit lockfile path.
    /// Returns `Ok(None)` when another active holder owns a non-stale lock.
    pub fn try_acquire_lock_file(lock_path: &Path) -> Result<Option<Self>> {
        const STALE_LOCK_AFTER: Duration = Duration::from_secs(10 * 60);
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        match Self::try_open_exclusive(lock_path) {
            Ok(lock) => return Ok(Some(lock)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to create credential store lock {}",
                        lock_path.display()
                    )
                });
            }
        }
        if Self::is_stale(lock_path, STALE_LOCK_AFTER)? {
            match fs::remove_file(lock_path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!(
                            "failed to remove stale credential store lock {}",
                            lock_path.display()
                        )
                    });
                }
            }
            match Self::try_open_exclusive(lock_path) {
                Ok(lock) => return Ok(Some(lock)),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!(
                            "failed to create credential store lock {}",
                            lock_path.display()
                        )
                    });
                }
            }
        }
        Ok(None)
    }

    /// Attempt a single non-blocking acquire for `store_path`.
    pub fn try_acquire(store_path: &Path) -> Result<Option<Self>> {
        Self::try_acquire_lock_file(&credential_store_lock_path(store_path))
    }

    /// Block briefly up to `timeout` until the lock for `store_path` is acquired.
    pub fn acquire_blocking(store_path: &Path, timeout: Duration) -> Result<Self> {
        let lock_path = credential_store_lock_path(store_path);
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(lock) = Self::try_acquire_lock_file(&lock_path)? {
                return Ok(lock);
            }
            if Instant::now() >= deadline {
                anyhow::bail!(
                    "timed out waiting for credential store lock {}",
                    lock_path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn try_open_exclusive(lock_path: &Path) -> std::io::Result<Self> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(lock_path).map(|_| Self {
            path: lock_path.to_path_buf(),
        })
    }

    fn is_stale(lock_path: &Path, stale_after: Duration) -> Result<bool> {
        match fs::OpenOptions::new()
            .read(true)
            .open(lock_path)
            .and_then(|file| file.metadata())
        {
            Ok(metadata) => Ok(metadata
                .modified()
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .map(|elapsed| elapsed >= stale_after)
                .unwrap_or(false)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| {
                format!(
                    "failed to inspect credential store lock {}",
                    lock_path.display()
                )
            }),
        }
    }
}

impl Drop for CredentialStoreLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_single_material_profile_round_trips_unchanged() {
        let legacy_json = r#"{"profiles":{"openai":{"kind":"api_key","material":"sk-test"}}}"#;
        let store: CredentialStoreFile = serde_json::from_str(legacy_json).expect("parse legacy");
        let profile = store.profiles.get("openai").expect("profile");
        assert_eq!(profile.kind, CredentialKind::ApiKey);
        assert_eq!(profile.material, "sk-test");
        assert!(profile.is_configured());
        assert_eq!(profile.primary_secret(), Some("sk-test"));

        let serialized = serde_json::to_value(&store).expect("serialize");
        let profile_obj = serialized["profiles"]["openai"]
            .as_object()
            .expect("object");
        assert_eq!(profile_obj.len(), 2);
        assert_eq!(profile_obj["kind"], "api_key");
        assert_eq!(profile_obj["material"], "sk-test");
    }

    #[test]
    fn multi_field_and_oauth_profile_resolves_fields_and_saves_atomically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("credentials.json");
        let mut profile = CredentialProfileFile::new(CredentialKind::OAuth, String::new());
        profile.fields.insert("app_id".into(), "cli_123".into());
        profile
            .headers
            .insert("X-App-Id".into(), "{{app_id}}".into());
        profile.oauth = Some(OAuthCredentialState {
            token_endpoint: Some("https://auth.example/token".into()),
            client_id: Some("cid".into()),
            access_token: Some("tok-1".into()),
            refresh_token: Some("ref-1".into()),
            expires_at: Some(1_900_000_000),
            ..Default::default()
        });

        let mut store = CredentialStoreFile::default();
        store.profiles.insert("feishu-work".into(), profile);
        save_credential_store_at(&path, &store).expect("save");

        let loaded = load_credential_store_at(&path).expect("load");
        let loaded_profile = loaded.profiles.get("feishu-work").expect("loaded");
        assert!(loaded_profile.is_configured());
        assert_eq!(loaded_profile.primary_secret(), Some("tok-1"));
        assert_eq!(loaded_profile.resolve_field("secret"), Some("tok-1"));
        assert_eq!(loaded_profile.resolve_field("app_id"), Some("cli_123"));
        assert_eq!(loaded_profile.resolve_field("refresh_token"), Some("ref-1"));
    }

    #[test]
    fn credential_store_lock_excludes_concurrent_holders_until_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store_path = dir.path().join("credentials.json");
        let lock = CredentialStoreLock::try_acquire(&store_path)
            .expect("try acquire")
            .expect("first acquire");
        assert!(CredentialStoreLock::try_acquire(&store_path)
            .expect("contended acquire")
            .is_none());
        drop(lock);
        assert!(CredentialStoreLock::try_acquire(&store_path)
            .expect("reacquire after drop")
            .is_some());
    }
}
