//! Host-owned MCP credential provider backed exclusively by
//! `$HOLON_HOME/credentials.json` (never reading or writing `~/.uxc/`).

use super::{packages::VerifiedPackage, temp_dir, McpHostError, StdioLaunchFailureKind};
use async_trait::async_trait;
use chrono::Utc;
use holon_config::{
    credential_store_path, load_credential_store_at, render_credential_template,
    save_credential_store_at, ConnectorInstanceConfigFile, ConnectorTransportConfigFile,
    CredentialProfileFile, CredentialStoreLock, OAuthCredentialState, OAuthTokenAuthMethod,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex as AsyncMutex;
use uxc_mcp::{
    CredentialError, CredentialProvider, ManagedCredentials, McpClient, McpConnectOptions,
    McpEndpoint, McpError, McpHttpAuth, McpTimeouts, StdioEnvMode,
};

const OAUTH_REFRESH_SKEW_SECONDS: i64 = 60;
pub(super) const CREDENTIAL_STORE_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

// Retain the previous live value only until its reload has succeeded.
pub(crate) type PendingCredentials = HashMap<String, (u64, Option<CredentialProfileFile>)>;
pub(crate) type CredentialLock = Arc<AsyncMutex<PendingCredentials>>;

/// Host-owned `CredentialProvider` reading and persisting refreshed credentials
/// strictly in `$HOLON_HOME/credentials.json`.
pub(crate) struct HolonMcpCredentialProvider {
    store_path: PathBuf,
    profile_id: String,
    lock: CredentialLock,
    http: reqwest::Client,
    purpose: ProfilePurpose,
}

enum ProfilePurpose {
    Mcp,
    InspectHttp,
    LegacyHttp,
    Package(Arc<VerifiedPackage>),
}

impl HolonMcpCredentialProvider {
    pub(crate) fn new(
        home_dir: &Path,
        profile_id: String,
        lock: CredentialLock,
    ) -> Result<Self, McpHostError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Configuration))?;
        Ok(Self {
            store_path: credential_store_path(home_dir),
            profile_id,
            lock,
            http,
            purpose: ProfilePurpose::Mcp,
        })
    }

    async fn load_profile(
        &self,
        pending: &PendingCredentials,
    ) -> Result<CredentialProfileFile, CredentialError> {
        let path = self.store_path.clone();
        let profile_id = self.profile_id.clone();
        let profile = if let Some((_, active)) = pending.get(&profile_id) {
            // A package can already point at a new on-disk target. Its lock
            // cannot authorize reuse of the previous generation's credentials.
            if matches!(self.purpose, ProfilePurpose::Package(_)) {
                return Err(CredentialError::Message(
                    "package credential update pending reload".into(),
                ));
            }
            active.clone()
        } else {
            let store = tokio::task::spawn_blocking(move || load_credential_store_at(&path))
                .await
                .map_err(|e| CredentialError::Message(format!("credential load task failed: {e}")))?
                .map_err(|_| {
                    CredentialError::Message("failed to load Holon credential store".into())
                })?;
            store.profiles.get(&profile_id).cloned()
        };
        let profile = profile
            .filter(CredentialProfileFile::is_configured)
            .ok_or_else(|| {
                CredentialError::Message(format!(
                    "credential profile '{profile_id}' is not configured in Holon"
                ))
            })?;
        let incompatible = match &self.purpose {
            ProfilePurpose::Package(package) => {
                package.lock.validate_credential(Some(&profile)).is_err()
            }
            ProfilePurpose::Mcp => profile.http_binding.is_some(),
            ProfilePurpose::InspectHttp => false,
            ProfilePurpose::LegacyHttp => {
                profile.http_binding.is_some() || !profile.headers.is_empty()
            }
        };
        if incompatible {
            return Err(CredentialError::Message(
                "incompatible credential profile binding".into(),
            ));
        }
        Ok(profile)
    }

    async fn maybe_refresh_oauth(
        &self,
        profile: &mut CredentialProfileFile,
    ) -> Result<bool, CredentialError> {
        let Some(oauth) = profile.oauth.as_ref() else {
            return Ok(false);
        };
        let now = Utc::now().timestamp();
        let needs_refresh = match (oauth.access_token.as_deref(), oauth.expires_at) {
            (None, _) | (Some(""), _) => true,
            (Some(_), Some(expires_at)) => expires_at <= now + OAUTH_REFRESH_SKEW_SECONDS,
            (Some(_), None) => false,
        };
        if !needs_refresh {
            return Ok(false);
        }
        let (Some(token_endpoint), Some(refresh_token)) = (
            oauth
                .token_endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty()),
            oauth
                .refresh_token
                .as_deref()
                .filter(|s| !s.trim().is_empty()),
        ) else {
            // No refresh flow configured; fall back to whatever access_token exists.
            return Ok(false);
        };

        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        let scope = oauth.scopes.join(" ");
        if !scope.is_empty() {
            form.push(("scope", &scope));
        }
        if let Some(resource) = oauth.resource.as_deref() {
            form.push(("resource", resource));
        }
        let request = oauth
            .token_endpoint_auth_method
            .unwrap_or(OAuthTokenAuthMethod::ClientSecretPost)
            .authenticate(
                self.http.post(token_endpoint),
                &mut form,
                oauth.client_id.as_deref().filter(|s| !s.trim().is_empty()),
                oauth
                    .client_secret
                    .as_deref()
                    .filter(|s| !s.trim().is_empty()),
            )
            .map_err(|_| CredentialError::Message("invalid OAuth client credentials".into()))?;
        let response =
            request.form(&form).send().await.map_err(|_| {
                CredentialError::Message("OAuth token refresh request failed".into())
            })?;
        if !response.status().is_success() {
            return Err(CredentialError::Message(format!(
                "OAuth token refresh rejected with HTTP {}",
                response.status().as_u16()
            )));
        }
        let parsed: OAuthRefreshResponse = response
            .json()
            .await
            .map_err(|_| CredentialError::Message("invalid OAuth token refresh response".into()))?;
        if parsed.access_token.trim().is_empty() {
            return Err(CredentialError::Message(
                "OAuth token refresh returned empty access_token".into(),
            ));
        }

        let updated_oauth = profile
            .oauth
            .get_or_insert_with(OAuthCredentialState::default);
        updated_oauth.access_token = Some(parsed.access_token.clone());
        if let Some(new_refresh) = parsed
            .refresh_token
            .filter(|token| !token.trim().is_empty())
        {
            updated_oauth.refresh_token = Some(new_refresh);
        }
        if let Some(token_type) = parsed.token_type.filter(|value| !value.trim().is_empty()) {
            updated_oauth.token_type = Some(token_type);
        }
        if let Some(expires_in) = parsed.expires_in {
            updated_oauth.expires_at = Some(now.saturating_add(expires_in.max(0)));
        }
        profile.material = parsed.access_token;
        Ok(true)
    }

    async fn acquire_store_lock(&self) -> Result<CredentialStoreLock, CredentialError> {
        let path = self.store_path.clone();
        tokio::task::spawn_blocking(move || {
            CredentialStoreLock::acquire_blocking(&path, CREDENTIAL_STORE_LOCK_TIMEOUT)
        })
        .await
        .map_err(|e| CredentialError::Message(format!("credential lock task failed: {e}")))?
        .map_err(|_| CredentialError::Message("failed to lock Holon credential store".into()))
    }

    async fn persist_profile(&self, updated: CredentialProfileFile) -> Result<(), CredentialError> {
        let path = self.store_path.clone();
        let profile_id = self.profile_id.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let mut store = load_credential_store_at(&path)?;
            store.profiles.insert(profile_id, updated);
            save_credential_store_at(&path, &store)?;
            Ok(())
        })
        .await
        .map_err(|e| CredentialError::Message(format!("credential save task failed: {e}")))?
        .map_err(|_| {
            CredentialError::Message("failed to persist refreshed Holon credential".into())
        })
    }

    /// Load the profile from `$HOLON_HOME/credentials.json` under both in-process
    /// and cross-process locks, refreshing OAuth tokens when required.
    async fn load_and_refresh_profile(&self) -> Result<CredentialProfileFile, CredentialError> {
        let pending = self.lock.lock().await;
        let _file_lock = self.acquire_store_lock().await?;
        let mut profile = self.load_profile(&pending).await?;
        if !pending.contains_key(&self.profile_id) && self.maybe_refresh_oauth(&mut profile).await?
        {
            self.persist_profile(profile.clone()).await?;
        }
        Ok(profile)
    }
}

pub(super) fn unsupported_connector_credential_headers(id: &str) -> McpHostError {
    McpHostError::UnsupportedCapability(format!(
        "connector `{id}`: invalid HTTP credentials or header mapping"
    ))
}

pub(super) async fn schema_http_auth(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
    lock: CredentialLock,
) -> Result<(uxc_client::ClientAuth, Option<Arc<VerifiedPackage>>), McpHostError> {
    // Keep the endpoint, document and lazy provider on one verified snapshot.
    if let ConnectorTransportConfigFile::Package {
        source,
        id,
        version,
        ..
    } = &installation.transport
    {
        let package = Arc::new(super::packages::load_package(home, *source, id, version)?);
        if package.lock.is_mcp() {
            return Err(McpHostError::UnsupportedCapability(
                "MCP package cannot use the HTTP schema adapter".into(),
            ));
        }
        let auth = if let Some(profile_id) = &installation.credential_profile {
            let mut provider = HolonMcpCredentialProvider::new(home, profile_id.clone(), lock)?;
            provider.purpose = ProfilePurpose::Package(package.clone());
            // Discovery validates now; the provider checks again on every read.
            let pending = provider.lock.lock().await;
            provider
                .load_profile(&pending)
                .await
                .map_err(|_| uxc_mcp::McpError::Authentication)?;
            drop(pending);
            uxc_client::ClientAuth::Managed(ManagedCredentials::default().with_provider(provider))
        } else {
            package
                .lock
                .validate_credential(None)
                .map_err(|_| uxc_mcp::McpError::Authentication)?;
            uxc_client::ClientAuth::Anonymous
        };
        return Ok((auth, Some(package)));
    }
    let auth = manual_http_auth(home, id, installation, lock).await?;
    Ok((auth, None))
}

async fn manual_http_auth(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
    lock: CredentialLock,
) -> Result<uxc_client::ClientAuth, McpHostError> {
    let Some(profile_id) = &installation.credential_profile else {
        return Ok(uxc_client::ClientAuth::Anonymous);
    };
    let mut provider = HolonMcpCredentialProvider::new(home, profile_id.clone(), lock)?;
    // Freeze a confirmed group for this invocation: a store replacement must
    // not race the checked mapping during anonymous schema discovery.
    provider.purpose = ProfilePurpose::InspectHttp;
    let pending = provider.lock.lock().await;
    let profile = provider
        .load_profile(&pending)
        .await
        .map_err(|_| uxc_mcp::McpError::Authentication)?;
    holon_config::validate_http_connector_credential_profile(&profile, &installation.transport)
        .map_err(|_| unsupported_connector_credential_headers(id))?;
    if profile.http_binding.is_some() {
        return managed_from_profile(&profile)
            .map(uxc_client::ClientAuth::Managed)
            .map_err(|_| uxc_mcp::McpError::Authentication.into());
    }
    drop(pending);
    provider.purpose = ProfilePurpose::LegacyHttp;
    Ok(uxc_client::ClientAuth::Managed(
        ManagedCredentials::default().with_provider(provider),
    ))
}

#[derive(Debug, Deserialize)]
struct OAuthRefreshResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

fn managed_from_profile(
    profile: &CredentialProfileFile,
) -> Result<ManagedCredentials, CredentialError> {
    let mut managed = ManagedCredentials::default();
    if let (Some(username), Some(password)) = (
        profile.username.as_deref().filter(|s| !s.is_empty()),
        profile.password.as_deref().filter(|s| !s.is_empty()),
    ) {
        managed.username = Some(username.to_string());
        managed.password = Some(password.to_string());
    } else if let Some(secret) = profile.primary_secret() {
        managed.token = Some(secret.to_string());
    }
    if !profile.headers.is_empty() {
        let mut rendered = Vec::with_capacity(profile.headers.len());
        for (name, template) in &profile.headers {
            let value = render_credential_template(template, Some(profile))
                .map_err(|e| CredentialError::Message(e.to_string()))?;
            rendered.push((name.clone(), value));
        }
        managed.headers = rendered;
    }
    if managed.token.is_none()
        && managed.username.is_none()
        && managed.password.is_none()
        && managed.headers.is_empty()
    {
        return Err(CredentialError::Message(
            "Holon credential profile produced no usable HTTP auth material".into(),
        ));
    }
    Ok(managed)
}

#[async_trait]
impl CredentialProvider for HolonMcpCredentialProvider {
    async fn credentials(&self) -> Result<ManagedCredentials, CredentialError> {
        let mut profile = self.load_and_refresh_profile().await?;
        // Package mappings belong to this request, never to the shared profile.
        if let ProfilePurpose::Package(package) = &self.purpose {
            if package.lock.is_openapi() {
                profile.headers = package.lock.http_header_templates().map_err(|_| {
                    CredentialError::Message("invalid package header mapping".into())
                })?;
            }
        }
        managed_from_profile(&profile)
    }

    async fn on_refresh(&self, credentials: &ManagedCredentials) -> Result<(), CredentialError> {
        let pending = self.lock.lock().await;
        let _file_lock = self.acquire_store_lock().await?;
        let mut profile = self.load_profile(&pending).await?;
        if pending.contains_key(&self.profile_id) {
            return Err(CredentialError::Message("credential reload pending".into()));
        }
        // Packages use static material. A retry observed a store rotation,
        // not an OAuth refresh; never write the observed snapshot back.
        if matches!(&self.purpose, ProfilePurpose::Package(_)) {
            return Ok(());
        }
        if let Some(token) = credentials
            .token
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            profile.material = token.to_string();
            if let Some(oauth) = profile.oauth.as_mut() {
                oauth.access_token = Some(token.to_string());
            }
        }
        self.persist_profile(profile).await
    }
}

pub(super) fn credential_profile_fingerprint(profile: &CredentialProfileFile) -> String {
    let bytes = serde_json::to_vec(profile).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Shared stdio endpoint builder used by BOTH manual `stdio` connectors and
/// approved Registry MCP `stdio` packages so both follow the exact same
/// process launch, temp-dir isolation, session, and invocation path.
fn build_stdio_endpoint(
    home_dir: &Path,
    installation_id: &str,
    program: String,
    args: Vec<String>,
    mut env_overrides: HashMap<String, String>,
) -> Result<McpEndpoint, McpHostError> {
    temp_dir::configure_stdio(home_dir, installation_id, &mut env_overrides)?;
    Ok(McpEndpoint::Stdio {
        program,
        args,
        env_overrides,
    })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn is_stdio_command_available(program: &str) -> bool {
    if program.is_empty() {
        return false;
    }
    let path = Path::new(program);
    if path.is_absolute()
        || path.components().count() > 1
        || program.chars().any(std::path::is_separator)
    {
        return is_executable_file(path);
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| is_executable_file(&dir.join(program)))
}

/// Build the secret-free diagnostic for an unavailable stdio command.
pub fn missing_stdio_command_message(installation_id: &str, program: &str) -> String {
    format!(
        "MCP stdio runtime command '{program}' for connector '{installation_id}' \
         was not found or is not executable on this host; install the required \
         runtime tool independently (Holon does not install runtime tools or switch \
         versions automatically)"
    )
}

/// Validate that a stdio command exists and is executable on this host.
pub fn validate_stdio_command_available(
    installation_id: &str,
    program: &str,
) -> Result<(), McpHostError> {
    if is_stdio_command_available(program) {
        Ok(())
    } else {
        Err(McpHostError::StdioLaunchFailed {
            kind: StdioLaunchFailureKind::MissingCommand,
            message: missing_stdio_command_message(installation_id, program),
        })
    }
}

/// Extract the stdio program name (if any) before consuming `McpConnectOptions`.
pub(crate) fn stdio_program_name(options: &McpConnectOptions) -> Option<String> {
    match &options.endpoint {
        McpEndpoint::Stdio { program, .. } => Some(program.clone()),
        _ => None,
    }
}

/// Map a stdio `McpError` into a secret-free diagnostic distinguishing a
/// missing host runtime tool from a dependency fetch / startup failure.
pub(crate) fn map_stdio_connect_error(
    installation_id: &str,
    stdio_program: Option<&str>,
    err: McpError,
) -> McpHostError {
    let Some(program) = stdio_program else {
        return McpHostError::Client(err);
    };
    match err {
        McpError::Configuration if !is_stdio_command_available(program) => {
            McpHostError::StdioLaunchFailed {
                kind: StdioLaunchFailureKind::MissingCommand,
                message: missing_stdio_command_message(installation_id, program),
            }
        }
        McpError::Disconnected => McpHostError::StdioLaunchFailed {
            kind: StdioLaunchFailureKind::StartupOrDependencyFailed,
            message: format!(
                "MCP stdio command '{program}' for connector '{installation_id}' started but \
                 exited before completing the MCP handshake (dependency fetch failed, offline \
                 cache miss, or server startup error); verify the pinned dependency and retry \
                 (Holon does not switch versions automatically)"
            ),
        },
        other => McpHostError::Client(other),
    }
}

/// Shared MCP client connection entry point used by both manual MCP connectors
/// and approved Registry MCP stdio packages.
pub(crate) async fn connect_mcp_client(
    installation_id: &str,
    options: McpConnectOptions,
) -> Result<McpClient, McpHostError> {
    let stdio_program = stdio_program_name(&options);
    McpClient::connect(options)
        .await
        .map_err(|err| map_stdio_connect_error(installation_id, stdio_program.as_deref(), err))
}

/// Build `uxc_mcp::McpConnectOptions` for one operator-registered installation.
///
/// Never reads or writes `~/.uxc/`. All secrets come from `$HOLON_HOME/credentials.json`.
pub(crate) async fn build_connect_options(
    home_dir: &Path,
    installation_id: &str,
    installation: &ConnectorInstanceConfigFile,
    credential_lock: CredentialLock,
) -> Result<McpConnectOptions, McpHostError> {
    build_connect_options_with_fingerprint(home_dir, installation_id, installation, credential_lock)
        .await
        .map(|(options, _)| options)
}

/// Build `uxc_mcp::McpConnectOptions` together with a secret-free SHA-256
/// fingerprint of the resolved Holon credential profile (if any).
pub(crate) async fn build_connect_options_with_fingerprint(
    home_dir: &Path,
    installation_id: &str,
    installation: &ConnectorInstanceConfigFile,
    credential_lock: CredentialLock,
) -> Result<(McpConnectOptions, Option<String>), McpHostError> {
    installation
        .validate(installation_id)
        .map_err(|e| McpHostError::InvalidArguments(e.to_string()))?;

    let timeouts = McpTimeouts {
        connect: Duration::from_millis(installation.connect_timeout_ms()),
        request: Duration::from_millis(installation.request_timeout_ms()),
        close: Duration::from_millis(installation.close_timeout_ms()),
    };

    let (endpoint, credential_fingerprint) = match &installation.transport {
        ConnectorTransportConfigFile::Stdio { program, args } => {
            let profile = match &installation.credential_profile {
                Some(profile_id) => {
                    let provider = HolonMcpCredentialProvider::new(
                        home_dir,
                        profile_id.clone(),
                        credential_lock,
                    )?;
                    // Trigger OAuth refresh if needed before materializing child env;
                    // do not require HTTP auth material because stdio plugins may use `fields`-only profiles.
                    let loaded = provider
                        .load_and_refresh_profile()
                        .await
                        .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Authentication))?;
                    Some(loaded)
                }
                None => None,
            };
            let fingerprint = profile.as_ref().map(credential_profile_fingerprint);
            let mut env_overrides = HashMap::with_capacity(installation.env.len());
            for (key, template) in &installation.env {
                let value = render_credential_template(template, profile.as_ref())
                    .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Authentication))?;
                env_overrides.insert(key.clone(), value);
            }
            let endpoint = build_stdio_endpoint(
                home_dir,
                installation_id,
                program.clone(),
                args.clone(),
                env_overrides,
            )?;
            (endpoint, fingerprint)
        }
        ConnectorTransportConfigFile::StreamableHttp { url } => {
            let (auth, fingerprint) = match &installation.credential_profile {
                None => (McpHttpAuth::Anonymous, None),
                Some(profile_id) => {
                    let provider = Arc::new(HolonMcpCredentialProvider::new(
                        home_dir,
                        profile_id.clone(),
                        credential_lock,
                    )?);
                    let profile = provider
                        .load_and_refresh_profile()
                        .await
                        .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Authentication))?;
                    let fingerprint = Some(credential_profile_fingerprint(&profile));
                    let initial = managed_from_profile(&profile)
                        .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Authentication))?;
                    (
                        McpHttpAuth::Managed(initial.with_shared_provider(provider)),
                        fingerprint,
                    )
                }
            };
            (
                McpEndpoint::StreamableHttp {
                    url: url.clone(),
                    auth,
                },
                fingerprint,
            )
        }
        ConnectorTransportConfigFile::Package {
            source,
            id,
            version,
            protocol,
            mcp_transport,
            config,
            allow_launch,
        } => {
            let package = Arc::new(super::packages::load_package(
                home_dir, *source, id, version,
            )?);
            if !package.lock.is_mcp() {
                return Err(McpHostError::UnsupportedCapability(
                    "non-MCP connector cannot use the MCP client".into(),
                ));
            }
            if *protocol != Some(holon_config::ConnectorPackageProtocol::Mcp) {
                return Err(McpHostError::InvalidArguments(format!(
                    "MCP package connector '{installation_id}' must declare protocol 'mcp'"
                )));
            }
            if package.lock.is_remote_mcp() {
                if *mcp_transport
                    != Some(holon_config::ConnectorPackageMcpTransport::StreamableHttp)
                {
                    return Err(McpHostError::InvalidArguments(format!(
                        "Remote MCP package connector '{installation_id}' must declare \
                         mcp_transport 'streamable_http'"
                    )));
                }
                if !config.is_empty() || *allow_launch {
                    return Err(McpHostError::InvalidArguments(format!(
                        "Remote MCP package connector '{installation_id}' cannot use local \
                         stdio config or allow_launch"
                    )));
                }
                let (auth, fingerprint) = match &installation.credential_profile {
                    None => {
                        package
                            .lock
                            .validate_credential(None)
                            .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Authentication))?;
                        (McpHttpAuth::Anonymous, None)
                    }
                    Some(profile_id) => {
                        let mut provider = HolonMcpCredentialProvider::new(
                            home_dir,
                            profile_id.clone(),
                            credential_lock,
                        )?;
                        provider.purpose = ProfilePurpose::Package(package.clone());
                        let provider = Arc::new(provider);
                        let profile = provider
                            .load_and_refresh_profile()
                            .await
                            .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Authentication))?;
                        let fingerprint = Some(credential_profile_fingerprint(&profile));
                        let initial = managed_from_profile(&profile)
                            .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Authentication))?;
                        (
                            McpHttpAuth::Managed(initial.with_shared_provider(provider)),
                            fingerprint,
                        )
                    }
                };
                (
                    McpEndpoint::StreamableHttp {
                        url: package.lock.base_url.clone(),
                        auth,
                    },
                    fingerprint,
                )
            } else {
                if matches!(
                    *mcp_transport,
                    Some(holon_config::ConnectorPackageMcpTransport::StreamableHttp)
                ) {
                    return Err(McpHostError::InvalidArguments(format!(
                        "MCP stdio package connector '{installation_id}' cannot declare \
                         mcp_transport 'streamable_http'"
                    )));
                }
                if !*allow_launch {
                    return Err(McpHostError::UnsupportedCapability(format!(
                        "MCP package connector '{installation_id}' has not been approved to launch; \
                         approve launch explicitly before starting the command"
                    )));
                }
                let mcp_spec = package
                    .lock
                    .mcp_spec()
                    .map_err(|error| McpHostError::SourceUnavailable(error.to_string()))?;
                let profile = match &installation.credential_profile {
                    Some(profile_id) => {
                        let mut provider = HolonMcpCredentialProvider::new(
                            home_dir,
                            profile_id.clone(),
                            credential_lock,
                        )?;
                        provider.purpose = ProfilePurpose::Package(package.clone());
                        let loaded = provider
                            .load_and_refresh_profile()
                            .await
                            .map_err(|_| McpHostError::Client(uxc_mcp::McpError::Authentication))?;
                        Some(loaded)
                    }
                    None => None,
                };
                let fingerprint = profile.as_ref().map(credential_profile_fingerprint);
                let launch =
                    super::packages::resolve_mcp_package_launch(mcp_spec, config, profile.as_ref())
                        .map_err(|error| McpHostError::SourceUnavailable(error.to_string()))?;
                let endpoint = build_stdio_endpoint(
                    home_dir,
                    installation_id,
                    launch.command,
                    launch.args,
                    launch.env_overrides,
                )?;
                (endpoint, fingerprint)
            }
        }
        ConnectorTransportConfigFile::Openapi { .. }
        | ConnectorTransportConfigFile::Graphql { .. }
        | ConnectorTransportConfigFile::Jsonrpc { .. } => {
            return Err(McpHostError::UnsupportedCapability(
                "non-MCP connector cannot use the MCP client".into(),
            ));
        }
    };

    // Registry MCP stdio packages launch from a clean subprocess environment
    // (base platform allowlist + controlled temp dir + declared config/credential
    // env mappings only). Manual stdio connectors preserve inherited env behavior.
    let stdio_env = if installation.transport.is_mcp_stdio_package() {
        StdioEnvMode::Clean
    } else {
        StdioEnvMode::Inherit
    };

    Ok((
        McpConnectOptions::new(endpoint)
            .with_timeouts(timeouts)
            .with_stdio_env(stdio_env),
        credential_fingerprint,
    ))
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod legacy_fallback_tests;
