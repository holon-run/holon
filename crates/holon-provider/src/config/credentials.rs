use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

#[cfg(unix)]
use anyhow::anyhow;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::CredentialKind;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CredentialStoreFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, CredentialProfileFile>,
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
    serde_json::from_str(&content).with_context(|| format!("failed to parse {}", path.display()))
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
}
