//! Shared Holon Session storage across CLI, Agent, and TUI processes under the same user.
//!
//! - Sessions are isolated per `(home_dir, profile, normalized_origin, profile_instance_id)`.
//! - System secure storage (macOS Keychain / Linux Secret Service) is preferred by default.
//! - Restricted-permission file fallback (`$HOLON_HOME/sessions.json`, mode `0600`, regular file,
//!   owner-only) must be explicitly enabled; never silently degrades when system storage fails.
//! - Secrets are never copied to environment variables, AgentHome, workspace, logs, or Debug output.

use std::{
    collections::BTreeMap,
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use holon_config::SessionStoreBackendMode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const KEYRING_SERVICE_NAME: &str = "run.holon.session";
pub const SESSION_STORE_ENV_VAR: &str = "HOLON_SESSION_STORE";

/// Path to the restricted-permission fallback session store file (`$HOLON_HOME/sessions.json`).
pub fn session_store_file_path(home_dir: &Path) -> PathBuf {
    home_dir.join("sessions.json")
}

/// Stored Holon Session record bound strictly to one profile, normalized origin, and profile instance.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredProfileSession {
    pub profile: String,
    pub origin: String,
    pub profile_instance_id: String,
    pub credential: String,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub auth_method: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

impl fmt::Debug for StoredProfileSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredProfileSession")
            .field("profile", &self.profile)
            .field("origin", &self.origin)
            .field("profile_instance_id", &self.profile_instance_id)
            .field("credential", &"[REDACTED]")
            .field("user_id", &self.user_id)
            .field("display_name", &self.display_name)
            .field("auth_method", &self.auth_method)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Lookup coordinates for isolating a session to one profile + origin + creation instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLookupKey {
    pub profile: String,
    pub origin: String,
    pub profile_instance_id: String,
}

/// Typed session storage errors so callers can distinguish unavailable system keyrings from
/// corrupt/insecure files and avoid silent downgrade.
#[derive(Debug)]
pub enum SessionStoreError {
    SystemBackendUnavailable(String),
    InsecureFileStore(String),
    BackendFailure(String),
}

impl fmt::Display for SessionStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SystemBackendUnavailable(detail) => write!(
                f,
                "system secure session storage is unavailable ({detail}); \
                 refusing to silently fall back to a file. \
                 Configure system keychain/Secret Service, or explicitly opt in to the restricted-permission file store \
                 (`--session-store file` during pairing, `[session_store] backend = \"file\"` in profiles.toml, or `{SESSION_STORE_ENV_VAR}=file`)"
            ),
            Self::InsecureFileStore(detail) => write!(
                f,
                "restricted file session store failed safety checks: {detail}"
            ),
            Self::BackendFailure(detail) => write!(f, "session storage error: {detail}"),
        }
    }
}

impl std::error::Error for SessionStoreError {}

/// Pluggable low-level secret backend used by `ProfileSessionStore`.
pub trait SessionSecretBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn check_available(&self) -> Result<()>;
    fn load_raw(&self, storage_key: &str) -> Result<Option<String>>;
    fn save_raw(&self, storage_key: &str, payload: &str) -> Result<()>;
    fn delete_raw(&self, storage_key: &str) -> Result<bool>;
}

/// High-level shared Holon Session store.
#[derive(Clone)]
pub struct ProfileSessionStore {
    home_dir: PathBuf,
    mode: SessionStoreBackendMode,
    backend: Arc<dyn SessionSecretBackend>,
}

impl ProfileSessionStore {
    /// Resolve effective backend mode from `$HOLON_HOME/profiles.toml` and optional explicit env override.
    /// Default is always `System`; never silently falls back to `File`.
    pub fn resolve_mode(
        configured: SessionStoreBackendMode,
        env_override: Option<&str>,
    ) -> Result<SessionStoreBackendMode> {
        if let Some(raw) = env_override {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return SessionStoreBackendMode::parse(trimmed);
            }
        }
        Ok(configured)
    }

    pub fn open(home_dir: impl Into<PathBuf>, mode: SessionStoreBackendMode) -> Self {
        let home_dir = home_dir.into();
        let backend: Arc<dyn SessionSecretBackend> = match mode {
            SessionStoreBackendMode::System => Arc::new(SystemKeyringBackend),
            SessionStoreBackendMode::File => Arc::new(RestrictedFileBackend {
                path: session_store_file_path(&home_dir),
            }),
        };
        Self {
            home_dir,
            mode,
            backend,
        }
    }

    pub fn with_backend(
        home_dir: impl Into<PathBuf>,
        mode: SessionStoreBackendMode,
        backend: Arc<dyn SessionSecretBackend>,
    ) -> Self {
        Self {
            home_dir: home_dir.into(),
            mode,
            backend,
        }
    }

    pub fn mode(&self) -> SessionStoreBackendMode {
        self.mode
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.backend_name()
    }

    pub fn check_available(&self) -> Result<()> {
        self.backend.check_available()
    }

    /// Deterministic isolated storage key for `(canonical_home_dir, profile, origin)`.
    pub fn storage_key(&self, profile: &str, origin: &str) -> String {
        let canonical_home =
            fs::canonicalize(&self.home_dir).unwrap_or_else(|_| self.home_dir.clone());
        let mut hasher = Sha256::new();
        hasher.update(canonical_home.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        hasher.update(profile.as_bytes());
        hasher.update(b"\0");
        hasher.update(origin.as_bytes());
        let digest = hasher.finalize();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("holon-session-v1-{hex}")
    }

    /// Load a session only if it matches the exact profile name, normalized origin, and profile instance ID.
    /// Prevents cross-profile reuse, URL-change reuse, and delete-then-recreate session leakage.
    pub fn load_matching(&self, key: &SessionLookupKey) -> Result<Option<StoredProfileSession>> {
        let storage_key = self.storage_key(&key.profile, &key.origin);
        let Some(raw) = self.backend.load_raw(&storage_key)? else {
            return Ok(None);
        };
        let record: StoredProfileSession = serde_json::from_str(&raw).map_err(|_| {
            anyhow!(
                "stored session record for profile {:?} is malformed",
                key.profile
            )
        })?;
        if record.profile != key.profile
            || record.origin != key.origin
            || record.profile_instance_id != key.profile_instance_id
        {
            return Ok(None);
        }
        if record.credential.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(record))
    }

    /// Save a session bound to `session.profile` + `session.origin`.
    pub fn save(&self, session: &StoredProfileSession) -> Result<()> {
        if session.credential.trim().is_empty() {
            bail!("cannot store empty session credential");
        }
        let storage_key = self.storage_key(&session.profile, &session.origin);
        let payload = serde_json::to_string(session)
            .map_err(|_| anyhow!("failed to serialize session record"))?;
        self.backend.save_raw(&storage_key, &payload)
    }

    /// Delete only the session belonging to `(profile, origin)`. Other profiles are untouched.
    pub fn delete(&self, profile: &str, origin: &str) -> Result<bool> {
        let storage_key = self.storage_key(profile, origin);
        self.backend.delete_raw(&storage_key)
    }
}

/// System secure storage backend (macOS Keychain via `/usr/bin/security`, Linux via `secret-tool`).
/// Never passes secret values in process command-line arguments.
struct SystemKeyringBackend;

impl SessionSecretBackend for SystemKeyringBackend {
    fn backend_name(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            "macos-keychain"
        } else if cfg!(target_os = "linux") {
            "linux-secret-service"
        } else {
            "system-keyring"
        }
    }

    fn check_available(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            let status = Command::new("/usr/bin/security")
                .arg("default-keychain")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .status()
                .map_err(|error| {
                    SessionStoreError::SystemBackendUnavailable(format!(
                        "failed to invoke macOS security tool: {error}"
                    ))
                })?;
            if !status.success() {
                return Err(SessionStoreError::SystemBackendUnavailable(
                    "macOS default keychain is unavailable or locked".into(),
                )
                .into());
            }
            Ok(())
        }
        #[cfg(target_os = "linux")]
        {
            // Verify `secret-tool` is installed and Secret Service over D-Bus responds.
            let output = Command::new("secret-tool")
                .args([
                    "lookup",
                    "service",
                    KEYRING_SERVICE_NAME,
                    "account",
                    "__holon_probe__",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .map_err(|error| {
                    SessionStoreError::SystemBackendUnavailable(format!(
                        "`secret-tool` is not available ({error})"
                    ))
                })?;
            // `secret-tool lookup` exits 1 with empty stderr when item is not found,
            // and prints a D-Bus/Secret Service error to stderr when the service is unavailable.
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success() && !stderr.trim().is_empty() {
                return Err(
                    SessionStoreError::SystemBackendUnavailable(stderr.trim().to_string()).into(),
                );
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(SessionStoreError::SystemBackendUnavailable(
                "no native system keyring backend is configured on this platform".into(),
            )
            .into())
        }
    }

    fn load_raw(&self, storage_key: &str) -> Result<Option<String>> {
        #[cfg(target_os = "macos")]
        {
            let output = Command::new("/usr/bin/security")
                .args([
                    "find-generic-password",
                    "-s",
                    KEYRING_SERVICE_NAME,
                    "-a",
                    storage_key,
                    "-w",
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|error| {
                    SessionStoreError::SystemBackendUnavailable(format!(
                        "failed to invoke macOS security tool: {error}"
                    ))
                })?;
            if output.status.success() {
                let text = String::from_utf8(output.stdout).map_err(|_| {
                    SessionStoreError::BackendFailure("keychain entry was not UTF-8".into())
                })?;
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(trimmed.to_string()));
            }
            // Exit status 44 is errSecItemNotFound in macOS `security`.
            if output.status.code() == Some(44) {
                return Ok(None);
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(
                SessionStoreError::SystemBackendUnavailable(stderr.trim().to_string()).into(),
            );
        }
        #[cfg(target_os = "linux")]
        {
            let output = Command::new("secret-tool")
                .args([
                    "lookup",
                    "service",
                    KEYRING_SERVICE_NAME,
                    "account",
                    storage_key,
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|error| {
                    SessionStoreError::SystemBackendUnavailable(format!(
                        "`secret-tool` is not available ({error})"
                    ))
                })?;
            if output.status.success() {
                let text = String::from_utf8(output.stdout).map_err(|_| {
                    SessionStoreError::BackendFailure("secret-tool entry was not UTF-8".into())
                })?;
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(trimmed.to_string()));
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.trim().is_empty() {
                return Ok(None);
            }
            return Err(
                SessionStoreError::SystemBackendUnavailable(stderr.trim().to_string()).into(),
            );
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = storage_key;
            Err(SessionStoreError::SystemBackendUnavailable(
                "no native system keyring backend is configured on this platform".into(),
            )
            .into())
        }
    }

    fn save_raw(&self, storage_key: &str, payload: &str) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            // Use `security -i` via stdin so the secret JSON never appears in process argv.
            let mut child = Command::new("/usr/bin/security")
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| {
                    SessionStoreError::SystemBackendUnavailable(format!(
                        "failed to invoke macOS security tool: {error}"
                    ))
                })?;
            if let Some(mut stdin) = child.stdin.take() {
                // Quote payload safely for `security -i` using hex-encoding (`-X` is not for generic password;
                // escape double quotes and backslashes for security's command parser).
                let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
                writeln!(
                    stdin,
                    "add-generic-password -U -s \"{KEYRING_SERVICE_NAME}\" -a \"{storage_key}\" -w \"{escaped}\""
                )
                .map_err(|error| {
                    SessionStoreError::BackendFailure(format!(
                        "failed to write to macOS security stdin: {error}"
                    ))
                })?;
            }
            let output = child.wait_with_output().map_err(|error| {
                SessionStoreError::BackendFailure(format!(
                    "failed waiting for macOS security tool: {error}"
                ))
            })?;
            if !output.status.success() {
                return Err(SessionStoreError::SystemBackendUnavailable(
                    "macOS keychain write failed".into(),
                )
                .into());
            }
            Ok(())
        }
        #[cfg(target_os = "linux")]
        {
            let mut child = Command::new("secret-tool")
                .args([
                    "store",
                    "--label",
                    "Holon Session",
                    "service",
                    KEYRING_SERVICE_NAME,
                    "account",
                    storage_key,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| {
                    SessionStoreError::SystemBackendUnavailable(format!(
                        "`secret-tool` is not available ({error})"
                    ))
                })?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(payload.as_bytes()).map_err(|error| {
                    SessionStoreError::BackendFailure(format!(
                        "failed to write secret to secret-tool stdin: {error}"
                    ))
                })?;
            }
            let output = child.wait_with_output().map_err(|error| {
                SessionStoreError::BackendFailure(format!(
                    "failed waiting for secret-tool: {error}"
                ))
            })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(
                    SessionStoreError::SystemBackendUnavailable(stderr.trim().to_string()).into(),
                );
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = (storage_key, payload);
            Err(SessionStoreError::SystemBackendUnavailable(
                "no native system keyring backend is configured on this platform".into(),
            )
            .into())
        }
    }

    fn delete_raw(&self, storage_key: &str) -> Result<bool> {
        #[cfg(target_os = "macos")]
        {
            let output = Command::new("/usr/bin/security")
                .args([
                    "delete-generic-password",
                    "-s",
                    KEYRING_SERVICE_NAME,
                    "-a",
                    storage_key,
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|error| {
                    SessionStoreError::SystemBackendUnavailable(format!(
                        "failed to invoke macOS security tool: {error}"
                    ))
                })?;
            if output.status.success() {
                return Ok(true);
            }
            if output.status.code() == Some(44) {
                return Ok(false);
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(
                SessionStoreError::SystemBackendUnavailable(stderr.trim().to_string()).into(),
            );
        }
        #[cfg(target_os = "linux")]
        {
            let existed = self.load_raw(storage_key)?.is_some();
            if !existed {
                return Ok(false);
            }
            let output = Command::new("secret-tool")
                .args([
                    "clear",
                    "service",
                    KEYRING_SERVICE_NAME,
                    "account",
                    storage_key,
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|error| {
                    SessionStoreError::SystemBackendUnavailable(format!(
                        "`secret-tool` is not available ({error})"
                    ))
                })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(
                    SessionStoreError::SystemBackendUnavailable(stderr.trim().to_string()).into(),
                );
            }
            Ok(true)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = storage_key;
            Err(SessionStoreError::SystemBackendUnavailable(
                "no native system keyring backend is configured on this platform".into(),
            )
            .into())
        }
    }
}

/// Explicitly opted-in restricted-permission file backend (`$HOLON_HOME/sessions.json`).
struct RestrictedFileBackend {
    path: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RestrictedSessionFile {
    #[serde(default = "session_file_version")]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, String>,
}

fn session_file_version() -> u32 {
    1
}

impl RestrictedFileBackend {
    fn lock(&self, exclusive: bool) -> Result<fs::File> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        ensure_private_dir(parent)?;
        let lock_path = self.path.with_extension("json.lock");
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&lock_path).with_context(|| {
            format!("failed to open session store lock {}", lock_path.display())
        })?;
        if exclusive {
            fs2::FileExt::lock_exclusive(&file)
        } else {
            fs2::FileExt::lock_shared(&file)
        }
        .with_context(|| format!("failed to lock session store {}", lock_path.display()))?;
        Ok(file)
    }

    fn verify_existing_file_safety(&self) -> Result<bool> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(SessionStoreError::BackendFailure(format!(
                    "failed to inspect {}: {error}",
                    self.path.display()
                ))
                .into());
            }
        };
        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
            return Err(SessionStoreError::InsecureFileStore(format!(
                "{} must be a regular file, not a symlink or special file",
                self.path.display()
            ))
            .into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = metadata.mode() & 0o777;
            if (mode & 0o077) != 0 {
                return Err(SessionStoreError::InsecureFileStore(format!(
                    "{} has overly broad permissions {:04o}; expected 0600 (owner-only)",
                    self.path.display(),
                    mode
                ))
                .into());
            }
            let current_uid = unsafe { libc::geteuid() };
            if metadata.uid() != current_uid {
                return Err(SessionStoreError::InsecureFileStore(format!(
                    "{} is owned by uid {}, expected current user uid {}",
                    self.path.display(),
                    metadata.uid(),
                    current_uid
                ))
                .into());
            }
        }
        Ok(true)
    }

    fn read_document(&self) -> Result<RestrictedSessionFile> {
        if !self.verify_existing_file_safety()? {
            return Ok(RestrictedSessionFile::default());
        }
        let content = fs::read_to_string(&self.path).map_err(|error| {
            SessionStoreError::BackendFailure(format!(
                "failed to read {}: {error}",
                self.path.display()
            ))
        })?;
        serde_json::from_str(&content).map_err(|_| {
            SessionStoreError::BackendFailure(format!(
                "{} contains invalid JSON",
                self.path.display()
            ))
            .into()
        })
    }

    fn write_document(&self, document: &RestrictedSessionFile) -> Result<()> {
        let _ = self.verify_existing_file_safety()?;
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        ensure_private_dir(parent)?;
        let bytes = serde_json::to_vec_pretty(document).map_err(|_| {
            SessionStoreError::BackendFailure("failed to serialize session store".into())
        })?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
            SessionStoreError::BackendFailure(format!(
                "failed to create temp session file: {error}"
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temporary
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|error| {
                    SessionStoreError::BackendFailure(format!(
                        "failed to restrict temp session file permissions: {error}"
                    ))
                })?;
        }
        temporary.write_all(&bytes).map_err(|error| {
            SessionStoreError::BackendFailure(format!("failed to write temp session file: {error}"))
        })?;
        temporary.as_file().sync_all().map_err(|error| {
            SessionStoreError::BackendFailure(format!("failed to sync temp session file: {error}"))
        })?;
        temporary.persist(&self.path).map_err(|error| {
            SessionStoreError::BackendFailure(format!(
                "failed to replace {}: {}",
                self.path.display(),
                error.error
            ))
        })?;
        Ok(())
    }
}

impl SessionSecretBackend for RestrictedFileBackend {
    fn backend_name(&self) -> &'static str {
        "restricted-file"
    }

    fn check_available(&self) -> Result<()> {
        let _lock = self.lock(false)?;
        let _ = self.verify_existing_file_safety()?;
        Ok(())
    }

    fn load_raw(&self, storage_key: &str) -> Result<Option<String>> {
        let _lock = self.lock(false)?;
        let doc = self.read_document()?;
        Ok(doc.entries.get(storage_key).cloned())
    }

    fn save_raw(&self, storage_key: &str, payload: &str) -> Result<()> {
        let _lock = self.lock(true)?;
        let mut doc = self.read_document()?;
        doc.entries
            .insert(storage_key.to_string(), payload.to_string());
        self.write_document(&doc)
    }

    fn delete_raw(&self, storage_key: &str) -> Result<bool> {
        let _lock = self.lock(true)?;
        let mut doc = self.read_document()?;
        let removed = doc.entries.remove(storage_key).is_some();
        if removed {
            self.write_document(&doc)?;
        }
        Ok(removed)
    }
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir)
            .with_context(|| format!("failed to create directory {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
