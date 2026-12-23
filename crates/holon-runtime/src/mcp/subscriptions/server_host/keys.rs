//! Security-boundary instance keys for [`super::McpServerHost`] (`#5582`).
//!
//! Two bindings may share an MCP event server process and connection only when
//! their [`ServerInstanceKey`] values are equal across all six boundary
//! dimensions:
//! 1. Installation identity (`connector_id`)
//! 2. Resolved version digest (package lock/files or resolved executable metadata)
//! 3. Transport and launch configuration digest (excluding tool-only fields)
//! 4. Credential identity and revision digest (profile ID + SHA-256 fingerprint,
//!    never plaintext secrets)
//! 5. Effective event authorization digest for the binding owner
//! 6. Execution environment digest (`$HOLON_HOME`, managed temp dir, stdio env
//!    mode, and isolation boundary)
//!
//! When equivalence cannot be proven, derivation fails closed or produces
//! distinct keys.

use crate::mcp::{
    credentials::{
        build_connect_options_with_fingerprint, credential_profile_fingerprint, CredentialLock,
        CREDENTIAL_STORE_LOCK_TIMEOUT,
    },
    packages, temp_dir, McpHostError,
};
use holon_config::{
    credential_store_path, load_credential_store_at, ConnectorConfigFile,
    ConnectorInstanceConfigFile, ConnectorPackageProtocol, ConnectorTransportConfigFile,
    CredentialStoreLock,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fmt::{self, Write as _},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// Default execution environment isolation label for host-local event servers.
pub const DEFAULT_ISOLATION_CONTEXT: &str = "host-default";

/// Strict security-boundary key identifying one shareable MCP event server
/// instance in [`super::McpServerHost`].
///
/// Contains only connector IDs and SHA-256 digests — never credential secrets,
/// rendered env values, or raw auth headers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerInstanceKey {
    pub connector_id: String,
    pub resolved_version_digest: [u8; 32],
    pub transport_config_digest: [u8; 32],
    pub credential_identity_digest: [u8; 32],
    pub effective_auth_digest: [u8; 32],
    pub execution_env_digest: [u8; 32],
}

impl ServerInstanceKey {
    /// Stable, secret-free short identifier suitable for logs and diagnostics.
    pub fn short_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.connector_id.as_bytes());
        hasher.update(self.resolved_version_digest);
        hasher.update(self.transport_config_digest);
        hasher.update(self.credential_identity_digest);
        hasher.update(self.effective_auth_digest);
        hasher.update(self.execution_env_digest);
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(16);
        for byte in &digest[..8] {
            let _ = write!(&mut hex, "{byte:02x}");
        }
        format!("{}:{hex}", self.connector_id)
    }
}

impl fmt::Display for ServerInstanceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.short_id())
    }
}

/// Everything required by an [`super::EventServerFactory`] to establish one
/// shared event connection for a [`ServerInstanceKey`].
///
/// Holds no plaintext credentials; [`super::UxcEventServerFactory`] materializes
/// fresh transport options on each connect and verifies that the credential
/// revision still matches [`Self::credential_revision`].
pub struct ServerInstanceSpec {
    pub key: ServerInstanceKey,
    pub home_dir: PathBuf,
    pub connector_id: String,
    pub transport_kind: &'static str,
    pub installation: ConnectorInstanceConfigFile,
    pub credential_lock: CredentialLock,
    pub credential_profile: Option<String>,
    pub credential_revision: Option<String>,
    pub isolation_context: String,
}

impl fmt::Debug for ServerInstanceSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerInstanceSpec")
            .field("key", &self.key.short_id())
            .field("connector_id", &self.connector_id)
            .field("transport_kind", &self.transport_kind)
            .field("credential_profile", &self.credential_profile)
            .field(
                "has_credential_revision",
                &self.credential_revision.is_some(),
            )
            .field("isolation_context", &self.isolation_context)
            .finish()
    }
}

/// Derive a [`ServerInstanceKey`] and connection specification for an
/// authorized binding, resolving and refreshing credentials under
/// `credential_lock`.
pub(crate) async fn derive_server_instance_spec(
    home_dir: &Path,
    connector_cfg: &ConnectorConfigFile,
    owner_agent_id: &str,
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
    credential_lock: CredentialLock,
    isolation_context: &str,
) -> Result<ServerInstanceSpec, McpHostError> {
    ensure_mcp_event_installation_eligible(connector_id, installation)?;

    let (_connect_options, credential_revision) = build_connect_options_with_fingerprint(
        home_dir,
        connector_id,
        installation,
        credential_lock.clone(),
    )
    .await?;

    if installation.credential_profile.is_some() && credential_revision.is_none() {
        return Err(McpHostError::Client(uxc_mcp::McpError::Authentication));
    }

    let key = compute_server_instance_key(
        home_dir,
        connector_cfg,
        owner_agent_id,
        connector_id,
        installation,
        credential_revision.as_deref(),
        isolation_context,
    )?;

    Ok(ServerInstanceSpec {
        key,
        home_dir: home_dir.to_path_buf(),
        connector_id: connector_id.to_owned(),
        transport_kind: installation.transport.kind_str(),
        installation: installation.clone(),
        credential_lock,
        credential_profile: installation.credential_profile.clone(),
        credential_revision,
        isolation_context: isolation_context.to_owned(),
    })
}

/// Verify that the live configuration, credential store (holding
/// [`CredentialStoreLock`]), effective event grants, resolved version, and
/// execution environment still produce `expected_key`.
///
/// Called inside the inbox commit path (lock order: persisted config read lock
/// -> credential store lock -> SQLite transaction) to fence late messages after
/// credential rotation, revocation, config/version change, or environment shift.
pub(crate) fn verify_instance_key_locked(
    home_dir: &Path,
    connector_cfg: &ConnectorConfigFile,
    owner_agent_id: &str,
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
    expected_key: &ServerInstanceKey,
    isolation_context: &str,
) -> Result<Option<CredentialStoreLock>, InstanceBoundaryMismatch> {
    if ensure_mcp_event_installation_eligible(connector_id, installation).is_err() {
        return Err(InstanceBoundaryMismatch::Changed);
    }

    let (guard, credential_revision) = match installation.credential_profile.as_deref() {
        Some(profile_id) => {
            let path = credential_store_path(home_dir);
            let lock = CredentialStoreLock::acquire_blocking(&path, CREDENTIAL_STORE_LOCK_TIMEOUT)
                .map_err(|_| InstanceBoundaryMismatch::LockUnavailable)?;
            let store =
                load_credential_store_at(&path).map_err(|_| InstanceBoundaryMismatch::Changed)?;
            let profile = store
                .profiles
                .get(profile_id)
                .filter(|p| p.is_configured())
                .ok_or(InstanceBoundaryMismatch::Changed)?;
            let fingerprint = credential_profile_fingerprint(profile);
            (Some(lock), Some(fingerprint))
        }
        None => (None, None),
    };

    let current_key = compute_server_instance_key(
        home_dir,
        connector_cfg,
        owner_agent_id,
        connector_id,
        installation,
        credential_revision.as_deref(),
        isolation_context,
    )
    .map_err(|_| InstanceBoundaryMismatch::Changed)?;

    if &current_key != expected_key {
        return Err(InstanceBoundaryMismatch::Changed);
    }

    Ok(guard)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstanceBoundaryMismatch {
    Changed,
    LockUnavailable,
}

/// Compute a [`ServerInstanceKey`] from an already-resolved credential revision
/// fingerprint (secret-free).
pub(crate) fn compute_server_instance_key(
    home_dir: &Path,
    connector_cfg: &ConnectorConfigFile,
    owner_agent_id: &str,
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
    credential_revision: Option<&str>,
    isolation_context: &str,
) -> Result<ServerInstanceKey, McpHostError> {
    ensure_mcp_event_installation_eligible(connector_id, installation)?;

    if installation.credential_profile.is_some() && credential_revision.is_none() {
        return Err(McpHostError::Client(uxc_mcp::McpError::Authentication));
    }

    let (resolved_version_digest, transport_config_digest) =
        compute_version_and_transport_digests(home_dir, connector_id, installation)?;
    let credential_identity_digest = compute_credential_identity_digest(
        installation.credential_profile.as_deref(),
        credential_revision,
    );
    let effective_grants = connector_cfg.effective_event_grants(owner_agent_id, connector_id);
    let auth_principal = if installation.forces_isolated_polling()
        || connector_cfg.has_exact_agent_binding(owner_agent_id, connector_id)
    {
        Some(owner_agent_id)
    } else {
        None
    };
    let effective_auth_digest = compute_effective_auth_digest(
        installation.enabled,
        installation.transport.launch_permitted(),
        installation.forces_isolated_polling(),
        auth_principal,
        &effective_grants,
    );
    let execution_env_digest =
        compute_execution_env_digest(home_dir, connector_id, installation, isolation_context);

    Ok(ServerInstanceKey {
        connector_id: connector_id.to_owned(),
        resolved_version_digest,
        transport_config_digest,
        credential_identity_digest,
        effective_auth_digest,
        execution_env_digest,
    })
}

fn ensure_mcp_event_installation_eligible(
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
) -> Result<(), McpHostError> {
    if !installation.enabled {
        return Err(McpHostError::SourceUnavailable(format!(
            "MCP installation '{connector_id}' is disabled"
        )));
    }
    if !installation.transport.supports_mcp() {
        return Err(McpHostError::UnsupportedCapability(format!(
            "connector '{connector_id}' does not support MCP events"
        )));
    }
    if !installation.transport.launch_permitted() {
        return Err(McpHostError::UnsupportedCapability(format!(
            "MCP package connector '{connector_id}' is not approved for launch"
        )));
    }
    Ok(())
}

fn compute_version_and_transport_digests(
    home_dir: &Path,
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
) -> Result<([u8; 32], [u8; 32]), McpHostError> {
    let (version_json, transport_json) = match &installation.transport {
        ConnectorTransportConfigFile::Package {
            source,
            id,
            version,
            protocol,
            mcp_transport,
            config,
            allow_launch,
        } => {
            if *protocol != Some(ConnectorPackageProtocol::Mcp)
                || *mcp_transport
                    == Some(holon_config::ConnectorPackageMcpTransport::StreamableHttp)
            {
                return Err(McpHostError::UnsupportedCapability(format!(
                    "connector '{connector_id}' is not an MCP stdio package"
                )));
            }
            let verified = packages::load_package(home_dir, *source, id, version)?;
            let mcp_spec = verified
                .lock
                .mcp_spec()
                .map_err(|err| McpHostError::SourceUnavailable(err.to_string()))?;
            let files: Vec<Value> = verified
                .lock
                .files
                .iter()
                .map(|file| {
                    json!({
                        "path": file.path,
                        "bytes": file.bytes,
                        "sha256": file.sha256,
                    })
                })
                .collect();
            let version_val = json!({
                "kind": "package",
                "source": source.as_str(),
                "id": id,
                "version": version,
                "files": files,
            });
            let transport_val = json!({
                "kind": "package",
                "source": source.as_str(),
                "id": id,
                "config": config,
                "allow_launch": allow_launch,
                "mcp_spec": mcp_spec,
                "connect_timeout_ms": installation.connect_timeout_ms(),
                "request_timeout_ms": installation.request_timeout_ms(),
                "close_timeout_ms": installation.close_timeout_ms(),
            });
            (version_val, transport_val)
        }
        ConnectorTransportConfigFile::Stdio { program, args } => {
            let resolved_bin = resolve_executable_fingerprint(program);
            let version_val = json!({
                "kind": "stdio",
                "program": program,
                "resolved_binary": resolved_bin,
            });
            // Hash env template expressions (NOT rendered secret values!).
            let transport_val = json!({
                "kind": "stdio",
                "program": program,
                "args": args,
                "env_templates": installation.env,
                "connect_timeout_ms": installation.connect_timeout_ms(),
                "request_timeout_ms": installation.request_timeout_ms(),
                "close_timeout_ms": installation.close_timeout_ms(),
            });
            (version_val, transport_val)
        }
        ConnectorTransportConfigFile::StreamableHttp { url } => {
            let version_val = json!({
                "kind": "streamable_http",
                "url": url,
            });
            let transport_val = json!({
                "kind": "streamable_http",
                "url": url,
                "connect_timeout_ms": installation.connect_timeout_ms(),
                "request_timeout_ms": installation.request_timeout_ms(),
                "close_timeout_ms": installation.close_timeout_ms(),
            });
            (version_val, transport_val)
        }
        _ => {
            return Err(McpHostError::UnsupportedCapability(format!(
                "connector '{connector_id}' does not support MCP events"
            )));
        }
    };

    Ok((hash_json(&version_json), hash_json(&transport_json)))
}

fn resolve_executable_fingerprint(program: &str) -> Value {
    let candidate = find_executable_path(program);
    let Some(path) = candidate else {
        return json!({ "status": "unresolved", "program": program });
    };
    let canonical = std::fs::canonicalize(&path).unwrap_or(path);
    let Ok(meta) = std::fs::metadata(&canonical) else {
        return json!({
            "status": "unreadable",
            "path": canonical.to_string_lossy(),
        });
    };
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string());
    #[cfg(unix)]
    let unix_id = {
        use std::os::unix::fs::MetadataExt;
        json!({ "dev": meta.dev(), "ino": meta.ino() })
    };
    #[cfg(not(unix))]
    let unix_id = Value::Null;
    json!({
        "status": "resolved",
        "path": canonical.to_string_lossy(),
        "len": meta.len(),
        "mtime_nanos": mtime_nanos,
        "unix": unix_id,
    })
}

fn find_executable_path(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

fn compute_credential_identity_digest(
    credential_profile: Option<&str>,
    credential_revision: Option<&str>,
) -> [u8; 32] {
    hash_json(&json!({
        "profile": credential_profile,
        "revision": credential_revision,
    }))
}

fn compute_effective_auth_digest(
    enabled: bool,
    launch_permitted: bool,
    isolated_polling: bool,
    auth_principal: Option<&str>,
    effective_grants: &[(String, bool, bool)],
) -> [u8; 32] {
    let grants: Vec<Value> = effective_grants
        .iter()
        .map(|(event, poll, stream)| {
            json!({
                "event": event,
                "poll": poll,
                "stream": stream,
            })
        })
        .collect();
    hash_json(&json!({
        "enabled": enabled,
        "launch_permitted": launch_permitted,
        "isolated_polling": isolated_polling,
        "principal": auth_principal,
        "events": grants,
    }))
}

fn compute_execution_env_digest(
    home_dir: &Path,
    connector_id: &str,
    installation: &ConnectorInstanceConfigFile,
    isolation_context: &str,
) -> [u8; 32] {
    let canonical_home = std::fs::canonicalize(home_dir)
        .unwrap_or_else(|_| home_dir.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let stdio_env_mode = if installation.transport.is_mcp_stdio_package() {
        "clean"
    } else if matches!(
        installation.transport,
        ConnectorTransportConfigFile::Stdio { .. }
    ) {
        "inherit"
    } else {
        "none"
    };
    let managed_temp = (matches!(
        installation.transport,
        ConnectorTransportConfigFile::Stdio { .. }
    ) || installation.transport.is_mcp_stdio_package())
    .then(|| {
        temp_dir::connector_dir(home_dir, connector_id)
            .to_string_lossy()
            .into_owned()
    });
    hash_json(&json!({
        "home_dir": canonical_home,
        "stdio_env_mode": stdio_env_mode,
        "managed_temp_dir": managed_temp,
        "isolation_context": isolation_context,
    }))
}

fn hash_json(value: &Value) -> [u8; 32] {
    let bytes = serde_json::to_vec(value).expect("serializing key json cannot fail");
    Sha256::digest(&bytes).into()
}
