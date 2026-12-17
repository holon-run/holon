//! Host-owned audited mapping for MCP stdio connector packages (stage 5 of #5351).
//!
//! Trust is decided exclusively by the host, never by catalog data:
//! - Only the built-in audited mapping may resolve `(plugin.id, plugin.version)`
//!   into a fixed entry file name, SHA-256 digest, fixed startup arguments,
//!   and required/optional config and credential fields.
//! - Plugin entry files live under the effective Holon Home in a fixed plugin
//!   subdirectory (`<HOLON_HOME>/mcp-plugins/<id>/<version>/<entry>`); paths
//!   are never composed from the working directory, catalog data, or instance
//!   parameters, and symlinked or non-regular entries are rejected.
//! - The child process is always the trusted Node runtime placed by the
//!   operator at `<HOLON_HOME>/mcp-plugins/node`, spawned directly (no shell,
//!   no PATH lookup) with fixed host arguments plus the verified entry file.
//! - Allowed config keys/types/values, credential slot targets, and MCP
//!   permissions are constrained by the audited mapping; manifests declaring
//!   keys or permissions outside the mapping are rejected with zero subprocesses.
//! - Required config keys and credential slots must be declared by the
//!   package manifest and hold values before launch approval or launch.
//! - Missing local plugins or SHA-256 integrity mismatches fail explicitly and
//!   tell the operator to prepare the dependency independently; the host never
//!   downloads executable code or falls back to `npx -y`.

use super::{sha256_hex, McpConfigFieldType, McpPackageSpec, McpPermission};
use anyhow::{anyhow, bail, ensure, Context, Result};
use holon_config::{ConnectorPackageSource, CredentialProfileFile};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

/// Audited configuration key constraint and child-process env target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedConfigMapping {
    pub field_type: McpConfigFieldType,
    /// Optional subset restriction for `enum` fields.
    pub allowed_values: Option<Vec<String>>,
    /// Audited child-process environment variable that receives the validated value.
    pub env_var: String,
    /// Whether the package manifest must declare the key and a value must be
    /// present (instance value or manifest default) before launch approval or
    /// launch. Optional keys may be omitted entirely.
    pub required: bool,
}

/// Audited credential slot constraint and child-process env target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedCredentialMapping {
    /// Audited child-process environment variable that receives the secret value.
    pub env_var: String,
    /// Whether the credential slot must be populated before launch.
    pub required: bool,
}

/// One host-audited MCP stdio plugin entry bound to an exact `(id, version)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPluginEntry {
    pub id: String,
    pub version: String,
    /// Fixed single-file JS entry name inside the plugin's version directory.
    /// The verified file is exactly the file passed to the trusted Node
    /// runtime on launch; it is never an executable spawned directly.
    pub entry_file: String,
    /// Fixed startup arguments controlled by the host, passed to the trusted
    /// Node runtime before the entry file; catalog data can never append or
    /// override arguments.
    pub fixed_args: Vec<String>,
    /// Expected lowercase 64-char SHA-256 hex digest of the entry file.
    pub integrity_sha256: String,
    /// Permitted typed config fields and their audited env targets.
    pub allowed_config: BTreeMap<String, TrustedConfigMapping>,
    /// Permitted credential slots and their audited env targets.
    pub allowed_credentials: BTreeMap<String, TrustedCredentialMapping>,
    /// Permitted MCP permission areas.
    pub allowed_permissions: BTreeSet<McpPermission>,
    /// Operator-facing guidance when the local plugin is not installed yet.
    pub install_hint: String,
}

/// Verified launch parameters derived purely from the host's audited mapping,
/// validated typed config, and confirmed credential profile.
#[derive(Debug, Clone)]
pub struct ResolvedMcpPluginLaunch {
    pub program: String,
    pub args: Vec<String>,
    pub env_overrides: HashMap<String, String>,
}

/// Built-in audited MCP stdio plugins shipped with this Holon build.
///
/// Stage 5 (#5460, #5503) delivers the protocol, Holon-Home-rooted trusted
/// resolution, the trusted Node launch path, required-field enforcement, and
/// the lifecycle with isolated fixtures only; stage 6 (#5461) migrates the
/// official plugins here.
pub fn builtin_trusted_plugins() -> &'static [TrustedPluginEntry] {
    &[]
}

/// Fixed plugin subdirectory under the effective Holon Home.
pub const MCP_PLUGINS_SUBDIR: &str = "mcp-plugins";

/// Trusted Node runtime file name directly under the plugin subdirectory.
/// The plugin id `node` is reserved for this file.
pub const TRUSTED_NODE_FILE: &str = "node";

/// Child env names the host always forces to inert empty values for MCP stdio
/// package launches. The underlying stdio transport composes the child
/// environment as the host process environment plus audited overrides; these
/// names are forced to empty so values injected into the host environment
/// (Node module injection or outbound proxy routing switches) never take
/// effect in the plugin child. Audited config or credential env targets may
/// never use one of these names.
pub const NEUTRALIZED_CHILD_ENV: &[&str] = &[
    "NODE_OPTIONS",
    "NODE_PATH",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

/// Resolve the effective Holon Home to an absolute path for plugin layout
/// composition. Plugin paths are never relative to the process working
/// directory.
fn absolute_home(home: &Path) -> Result<PathBuf> {
    std::path::absolute(home).map_err(|error| {
        anyhow!(
            "cannot resolve Holon Home '{:?}' to an absolute path: {error}",
            home
        )
    })
}

/// Root of the host-owned trusted MCP plugin store:
/// `<HOLON_HOME>/mcp-plugins`.
pub fn trusted_plugins_root(home: &Path) -> Result<PathBuf> {
    Ok(absolute_home(home)?.join(MCP_PLUGINS_SUBDIR))
}

/// Absolute path of the operator-provisioned trusted Node runtime:
/// `<HOLON_HOME>/mcp-plugins/node`. The host never resolves Node through the
/// instance or working directory `PATH` and never downloads or falls back to
/// `npx -y`.
pub fn trusted_node_path(home: &Path) -> Result<PathBuf> {
    Ok(trusted_plugins_root(home)?.join(TRUSTED_NODE_FILE))
}

/// Directory holding one exact `(plugin id, plugin version)` pair:
/// `<HOLON_HOME>/mcp-plugins/<id>/<version>`.
fn plugin_version_dir(home: &Path, id: &str, version: &str) -> Result<PathBuf> {
    Ok(trusted_plugins_root(home)?.join(id).join(version))
}

/// Validate that an audited entry file name is one safe path component.
/// Entry names with separators, `.`/`..`, control characters, or non-simple
/// characters are rejected so the composed entry path cannot escape the
/// plugin version directory.
fn validate_entry_file_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 64,
        "audited MCP plugin entry file name must be 1-64 bytes"
    );
    ensure!(
        name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'),
        "audited MCP plugin entry file name '{name}' may only contain ASCII letters, digits, '-', '_', and '.'"
    );
    ensure!(
        !name.starts_with('.') && name != "." && name != "..",
        "audited MCP plugin entry file name '{name}' must not start with '.'"
    );
    Ok(())
}

/// Absolute path of the single JS entry file for one audited plugin entry:
/// `<HOLON_HOME>/mcp-plugins/<id>/<version>/<entry_file>`.
///
/// The path is composed only from the effective Holon Home and validated
/// audited-mapping components; catalog data, instance parameters, and the
/// working directory never influence it.
pub fn plugin_entry_path(home: &Path, entry: &TrustedPluginEntry) -> Result<PathBuf> {
    validate_entry_file_name(&entry.entry_file)?;
    let path = plugin_version_dir(home, &entry.id, &entry.version)?.join(&entry.entry_file);
    let root = trusted_plugins_root(home)?;
    ensure!(
        path.starts_with(&root),
        "resolved MCP plugin entry path '{path:?}' escapes the trusted plugin store {root:?}"
    );
    Ok(path)
}

/// Verify the operator-provisioned trusted Node runtime exists at the fixed
/// location as a regular executable non-symlink file. Spawns zero
/// subprocesses.
pub fn verify_trusted_node(home: &Path) -> Result<PathBuf> {
    let root = trusted_plugins_root(home)?;
    let node = root.join(TRUSTED_NODE_FILE);
    let metadata = std::fs::symlink_metadata(&node).map_err(|_| {
        anyhow!(
            "trusted Node runtime is missing at {node:?}; provision a Node binary at this exact \
             location (see docs/rfcs/connector-package-lifecycle.md stage 5). Holon never \
             resolves Node through PATH, downloads executable code, or falls back to npx -y"
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!(
            "trusted Node runtime at {node:?} must be a regular non-symlink executable file; \
             prepare the dependency independently"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o111 != 0,
            "trusted Node runtime at {node:?} is not executable"
        );
    }
    Ok(node)
}

mod test_registry {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    type RegistryKey = (PathBuf, String, String);

    fn registry() -> &'static Mutex<HashMap<RegistryKey, TrustedPluginEntry>> {
        static REGISTRY: OnceLock<Mutex<HashMap<RegistryKey, TrustedPluginEntry>>> =
            OnceLock::new();
        REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn canonical_home(home: &Path) -> PathBuf {
        std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf())
    }

    /// Scoped RAII guard that registers isolated test-only trusted plugin entries
    /// for one `$HOLON_HOME` directory and removes them on drop.
    #[doc(hidden)]
    pub struct TestTrustedPluginGuard {
        keys: Vec<RegistryKey>,
    }

    impl Drop for TestTrustedPluginGuard {
        fn drop(&mut self) {
            if let Ok(mut map) = registry().lock() {
                for key in &self.keys {
                    map.remove(key);
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn register_test_trusted_plugin(
        home: &Path,
        entry: TrustedPluginEntry,
    ) -> TestTrustedPluginGuard {
        register_test_trusted_plugins(home, vec![entry])
    }

    #[doc(hidden)]
    pub fn register_test_trusted_plugins(
        home: &Path,
        entries: Vec<TrustedPluginEntry>,
    ) -> TestTrustedPluginGuard {
        let home = canonical_home(home);
        let mut keys = Vec::with_capacity(entries.len());
        let mut map = registry()
            .lock()
            .expect("test trusted plugin registry lock");
        for entry in entries {
            let key = (home.clone(), entry.id.clone(), entry.version.clone());
            map.insert(key.clone(), entry);
            keys.push(key);
        }
        TestTrustedPluginGuard { keys }
    }

    pub(super) fn lookup(home: &Path, id: &str, version: &str) -> Option<TrustedPluginEntry> {
        let home = canonical_home(home);
        registry()
            .lock()
            .ok()?
            .get(&(home, id.to_owned(), version.to_owned()))
            .cloned()
    }
}

#[doc(hidden)]
pub use test_registry::{
    register_test_trusted_plugin, register_test_trusted_plugins, TestTrustedPluginGuard,
};

/// Look up an exact `(plugin.id, plugin.version)` in the host's built-in
/// audited mapping. Untrusted or unknown plugins are always rejected.
pub fn lookup_trusted_plugin(home: &Path, id: &str, version: &str) -> Result<TrustedPluginEntry> {
    ConnectorPackageSource::validate_package_id(id)
        .with_context(|| format!("invalid MCP plugin id '{id}'"))?;
    ConnectorPackageSource::validate_package_version(version)
        .with_context(|| format!("invalid MCP plugin version '{version}'"))?;

    ensure!(
        id != TRUSTED_NODE_FILE,
        "MCP plugin id '{id}' is reserved for the trusted Node runtime file under the \
         trusted plugin store"
    );

    if let Some(entry) = test_registry::lookup(home, id, version) {
        return Ok(entry);
    }

    if let Some(entry) = builtin_trusted_plugins()
        .iter()
        .find(|entry| entry.id == id && entry.version == version)
    {
        return Ok(entry.clone());
    }

    bail!(
        "MCP plugin '{id}@{version}' is not in the host's built-in audited plugin mapping; \
         untrusted plugins cannot be installed or launched (Holon never downloads executable \
         code or falls back to npx -y)"
    )
}

/// Validate an MCP package spec against the host's built-in audited mapping.
/// Rejects unknown plugins/versions and any config key, credential slot, or
/// permission that exceeds the host mapping. Spawns zero subprocesses.
pub fn validate_mcp_spec_against_trusted(
    home: &Path,
    spec: &McpPackageSpec,
) -> Result<TrustedPluginEntry> {
    ensure!(
        spec.transport == "stdio",
        "unsupported MCP package transport '{}' (expected 'stdio')",
        spec.transport
    );
    let entry = lookup_trusted_plugin(home, &spec.plugin.id, &spec.plugin.version)?;
    ensure!(
        entry.integrity_sha256.len() == 64
            && entry
                .integrity_sha256
                .chars()
                .all(|c| c.is_ascii_hexdigit()),
        "audited plugin '{}@{}' has an invalid integrity digest",
        entry.id,
        entry.version
    );
    // The audited entry name must be a single safe component before any path
    // is composed from it; the launch program is always the trusted Node
    // runtime, so a package-manager fallback can never be selected.
    validate_entry_file_name(&entry.entry_file)?;

    let mut seen_config = BTreeSet::new();
    for field in &spec.config {
        ensure!(
            seen_config.insert(field.name.as_str()),
            "duplicate MCP config field '{}'",
            field.name
        );
        let Some(allowed) = entry.allowed_config.get(&field.name) else {
            bail!(
                "MCP package declares config key '{}' which is not permitted by the host's \
                 audited mapping for '{}@{}'",
                field.name,
                entry.id,
                entry.version
            );
        };
        ensure!(
            allowed.field_type == field.field_type,
            "MCP package config key '{}' has type {:?}, but the host's audited mapping for \
             '{}@{}' requires {:?}",
            field.name,
            field.field_type,
            entry.id,
            entry.version,
            allowed.field_type
        );
        if field.field_type == McpConfigFieldType::Enum {
            if let Some(allowed_values) = &allowed.allowed_values {
                for value in &field.values {
                    ensure!(
                        allowed_values.contains(value),
                        "MCP package enum config key '{}' declares value '{}' outside the \
                         host's audited values for '{}@{}'",
                        field.name,
                        value,
                        entry.id,
                        entry.version
                    );
                }
            }
        }
    }

    // Required keys cannot be bypassed by omitting the declaration from the
    // package manifest: the host's audited mapping stays authoritative.
    for (name, allowed) in &entry.allowed_config {
        if allowed.required {
            ensure!(
                spec.config.iter().any(|field| field.name == *name),
                "MCP package manifest for plugin '{}@{}' must declare required config key \
                 '{name}'; omitting the declaration cannot bypass the requirement",
                entry.id,
                entry.version
            );
        }
    }

    let mut seen_creds = BTreeSet::new();
    for slot in &spec.credentials {
        ensure!(
            slot.sensitive,
            "MCP credential slot '{}' must declare sensitive: true",
            slot.name
        );
        ensure!(
            seen_creds.insert(slot.name.as_str()),
            "duplicate MCP credential slot '{}'",
            slot.name
        );
        if !entry.allowed_credentials.contains_key(&slot.name) {
            bail!(
                "MCP package declares credential slot '{}' which is not permitted by the host's \
                 audited mapping for '{}@{}'",
                slot.name,
                entry.id,
                entry.version
            );
        }
    }

    // Required credential slots must likewise be declared by the manifest.
    for (name, allowed) in &entry.allowed_credentials {
        if allowed.required {
            ensure!(
                spec.credentials.iter().any(|slot| slot.name == *name),
                "MCP package manifest for plugin '{}@{}' must declare required credential \
                 slot '{name}'; omitting the declaration cannot bypass the requirement",
                entry.id,
                entry.version
            );
        }
    }

    let mut seen_perms = BTreeSet::new();
    for permission in &spec.permissions {
        ensure!(
            seen_perms.insert(*permission),
            "duplicate MCP permission '{:?}'",
            permission
        );
        if !entry.allowed_permissions.contains(permission) {
            bail!(
                "MCP package requests permission '{}' which is not permitted by the host's \
                 audited mapping for '{}@{}'",
                permission.as_str(),
                entry.id,
                entry.version
            );
        }
    }

    Ok(entry)
}

/// Verify that the audited local plugin entry file exists on disk under the
/// effective Holon Home, is a regular non-symlink file inside the trusted
/// plugin store, and matches the pinned SHA-256 digest. Returns the resolved
/// absolute entry path. Spawns zero subprocesses and never downloads or falls
/// back to `npx -y`.
pub fn verify_local_plugin_integrity(home: &Path, entry: &TrustedPluginEntry) -> Result<PathBuf> {
    let root = trusted_plugins_root(home)?;
    let version_dir = plugin_version_dir(home, &entry.id, &entry.version)?;
    let entry_path = plugin_entry_path(home, entry)?;

    // The store, plugin, and version directories must be real non-symlink
    // directories so the entry cannot be redirected through a link escape.
    for (label, dir) in [
        ("trusted plugin store", root.as_path()),
        ("plugin directory", version_dir.parent().unwrap_or(&root)),
        ("plugin version directory", version_dir.as_path()),
    ] {
        let metadata = std::fs::symlink_metadata(dir).map_err(|_| {
            anyhow!(
                "trusted MCP plugin '{label}' for '{}@{}' is missing locally; prepare the \
                 dependency independently ({}). Holon never downloads executable code or \
                 falls back to npx -y",
                entry.id,
                entry.version,
                entry.install_hint
            )
        })?;
        ensure!(
            !metadata.file_type().is_symlink() && metadata.is_dir(),
            "trusted MCP plugin '{label}' for '{}@{}' must be a real non-symlink directory; \
             prepare the dependency independently ({})",
            entry.id,
            entry.version,
            entry.install_hint
        );
    }

    let metadata = std::fs::symlink_metadata(&entry_path).map_err(|_| {
        anyhow!(
            "trusted MCP plugin '{}@{}' entry '{}' is missing locally at {:?}; prepare the \
             dependency independently ({}). Holon never downloads executable code or falls \
             back to npx -y",
            entry.id,
            entry.version,
            entry.entry_file,
            entry_path,
            entry.install_hint
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!(
            "trusted MCP plugin '{}@{}' entry '{}' must be a regular non-symlink file; \
             prepare the dependency independently ({})",
            entry.id,
            entry.version,
            entry.entry_file,
            entry.install_hint
        );
    }
    // Defense in depth: even with all components verified as real paths, the
    // canonical entry must still resolve inside the trusted plugin store.
    let canonical_root = std::fs::canonicalize(&root)
        .with_context(|| format!("cannot resolve trusted plugin store {root:?}"))?;
    let canonical_entry = std::fs::canonicalize(&entry_path)
        .with_context(|| format!("cannot resolve MCP plugin entry {entry_path:?}"))?;
    ensure!(
        canonical_entry.starts_with(&canonical_root),
        "trusted MCP plugin '{}@{}' entry '{:?}' escapes the trusted plugin store; refusing \
         to launch",
        entry.id,
        entry.version,
        entry_path
    );
    let bytes = std::fs::read(&entry_path).with_context(|| {
        format!(
            "trusted MCP plugin '{}@{}' entry '{}' could not be read",
            entry.id, entry.version, entry.entry_file
        )
    })?;
    let actual = sha256_hex(&bytes);
    if !actual.eq_ignore_ascii_case(&entry.integrity_sha256) {
        bail!(
            "trusted MCP plugin '{}@{}' failed local integrity verification (expected SHA-256 {}, \
             found {}); reinstall the local plugin independently (no automatic download or npx fallback)",
            entry.id,
            entry.version,
            entry.integrity_sha256.to_ascii_lowercase(),
            actual
        );
    }
    Ok(entry_path)
}

/// Validate typed instance config values against the package manifest and
/// audited mapping, returning `(env_var, value)` pairs for launch.
fn validate_and_map_config(
    spec: &McpPackageSpec,
    entry: &TrustedPluginEntry,
    values: &BTreeMap<String, String>,
) -> Result<Vec<(String, String)>> {
    let declared: BTreeMap<&str, &super::McpConfigFieldSpec> = spec
        .config
        .iter()
        .map(|field| (field.name.as_str(), field))
        .collect();
    for key in values.keys() {
        if !declared.contains_key(key.as_str()) {
            bail!(
                "config key '{key}' is not declared by MCP package plugin '{}@{}'",
                spec.plugin.id,
                spec.plugin.version
            );
        }
    }
    let mut mapped = Vec::new();
    for field in &spec.config {
        let allowed = entry
            .allowed_config
            .get(&field.name)
            .ok_or_else(|| anyhow!("unapproved MCP config key '{}'", field.name))?;
        let effective = values
            .get(&field.name)
            .map(String::as_str)
            .or(field.default.as_deref());
        if allowed.required && effective.is_none() {
            bail!(
                "required MCP config field '{}' for plugin '{}@{}' has no value; set it in the \
                 instance configuration before approving or launching",
                field.name,
                entry.id,
                entry.version
            );
        }
        let Some(raw) = effective else {
            continue;
        };
        ensure!(
            !raw.is_empty() && !raw.chars().any(char::is_control),
            "invalid value for MCP config field '{}'",
            field.name
        );
        match field.field_type {
            McpConfigFieldType::String => {}
            McpConfigFieldType::Integer => {
                raw.parse::<i64>().map_err(|_| {
                    anyhow!(
                        "MCP config field '{}' requires an integer value",
                        field.name
                    )
                })?;
            }
            McpConfigFieldType::Boolean => {
                ensure!(
                    matches!(raw, "true" | "false"),
                    "MCP config field '{}' requires 'true' or 'false'",
                    field.name
                );
            }
            McpConfigFieldType::Enum => {
                ensure!(
                    field.values.iter().any(|allowed_val| allowed_val == raw),
                    "MCP config field '{}' value must be one of {:?}",
                    field.name,
                    field.values
                );
                if let Some(allowed_values) = &allowed.allowed_values {
                    ensure!(
                        allowed_values.iter().any(|allowed_val| allowed_val == raw),
                        "MCP config field '{}' value is outside the host's audited enum values",
                        field.name
                    );
                }
            }
        }
        mapped.push((allowed.env_var.clone(), raw.to_owned()));
    }
    Ok(mapped)
}

/// Validate a host credential profile for an MCP stdio package and extract
/// audited `(env_var, secret_value)` pairs.
///
/// Rejects any credential profile bound to an HTTP target (`http_binding` or
/// custom HTTP `headers`) and never includes secret values in error messages.
fn validate_and_map_credentials(
    spec: &McpPackageSpec,
    entry: &TrustedPluginEntry,
    profile: Option<&CredentialProfileFile>,
) -> Result<Vec<(String, String)>> {
    if let Some(profile) = profile {
        ensure!(
            profile.http_binding.is_none() && profile.headers.is_empty(),
            "MCP stdio package cannot reuse a credential profile bound to an HTTP target"
        );
        ensure!(
            profile.oauth.is_none(),
            "MCP stdio package does not accept an OAuth credential profile"
        );
        if spec.credentials.is_empty() {
            bail!(
                "MCP package declares no credential slots and cannot attach a credential profile"
            );
        }
    }
    let mut mapped = Vec::new();
    for slot in &spec.credentials {
        let allowed = entry
            .allowed_credentials
            .get(&slot.name)
            .ok_or_else(|| anyhow!("unapproved MCP credential slot '{}'", slot.name))?;
        let secret = profile.and_then(|profile| extract_slot_secret(spec, profile, &slot.name));
        match secret {
            Some(value) => {
                ensure!(
                    !value.is_empty() && !value.chars().any(char::is_control),
                    "credential slot '{}' contains an invalid secret value",
                    slot.name
                );
                mapped.push((allowed.env_var.clone(), value));
            }
            None if allowed.required => {
                bail!(
                    "MCP package requires credential slot '{}' in a non-HTTP-bound host \
                     credential profile",
                    slot.name
                );
            }
            None => {}
        }
    }
    Ok(mapped)
}

fn extract_slot_secret(
    spec: &McpPackageSpec,
    profile: &CredentialProfileFile,
    slot_name: &str,
) -> Option<String> {
    if let Some(value) = profile.fields.get(slot_name) {
        if !value.is_empty() {
            return Some(value.clone());
        }
    }
    if spec.credentials.len() == 1
        && profile.fields.is_empty()
        && profile.username.is_none()
        && profile.password.is_none()
        && profile.oauth.is_none()
    {
        return profile.primary_secret().map(str::to_owned);
    }
    None
}

/// Validate MCP package spec, typed config, and credential profile without
/// launching any subprocess or returning raw secret values.
pub fn validate_mcp_package_config_and_credentials(
    home: &Path,
    spec: &McpPackageSpec,
    config_values: &BTreeMap<String, String>,
    profile: Option<&CredentialProfileFile>,
) -> Result<TrustedPluginEntry> {
    let entry = validate_mcp_spec_against_trusted(home, spec)?;
    validate_and_map_config(spec, &entry, config_values)?;
    validate_and_map_credentials(spec, &entry, profile)?;
    Ok(entry)
}

/// Resolve an approved MCP stdio package into its verified executable, fixed
/// startup arguments, and audited child-process environment overrides.
///
/// Fails closed with zero subprocesses if the plugin is untrusted, missing
/// locally, fails SHA-256 integrity verification, has invalid config, or
/// references an incompatible / HTTP-bound credential profile.
pub fn resolve_mcp_package_launch(
    home: &Path,
    spec: &McpPackageSpec,
    config_values: &BTreeMap<String, String>,
    profile: Option<&CredentialProfileFile>,
) -> Result<ResolvedMcpPluginLaunch> {
    let entry = validate_mcp_spec_against_trusted(home, spec)?;
    let node_path = verify_trusted_node(home)?;
    let entry_path = verify_local_plugin_integrity(home, &entry)?;
    let config_env = validate_and_map_config(spec, &entry, config_values)?;
    let cred_env = validate_and_map_credentials(spec, &entry, profile)?;

    let program = node_path
        .to_str()
        .ok_or_else(|| anyhow!("trusted Node runtime path is not valid UTF-8"))?
        .to_owned();
    let entry_arg = entry_path
        .to_str()
        .ok_or_else(|| anyhow!("trusted MCP plugin entry path is not valid UTF-8"))?
        .to_owned();
    let mut env_overrides =
        HashMap::with_capacity(config_env.len() + cred_env.len() + NEUTRALIZED_CHILD_ENV.len());
    for (key, value) in config_env {
        ensure!(
            !NEUTRALIZED_CHILD_ENV.contains(&key.as_str()),
            "audited MCP config env target '{key}' collides with a host-neutralized \
             child environment name"
        );
        env_overrides.insert(key, value);
    }
    for (key, value) in cred_env {
        ensure!(
            !NEUTRALIZED_CHILD_ENV.contains(&key.as_str()),
            "audited MCP credential env target '{key}' collides with a host-neutralized \
             child environment name"
        );
        if env_overrides.contains_key(&key) {
            bail!("audited MCP plugin mapping has conflicting config and credential env target '{key}'");
        }
        env_overrides.insert(key, value);
    }
    // Force the fixed deny-list of capability-changing environment names to
    // inert empty values so values inherited from the host process
    // environment (Node module injection, proxy routing switches) never take
    // effect in the plugin child.
    for key in NEUTRALIZED_CHILD_ENV {
        env_overrides.insert((*key).to_owned(), String::new());
    }
    Ok(ResolvedMcpPluginLaunch {
        program,
        args: {
            let mut args = entry.fixed_args.clone();
            args.push(entry_arg);
            args
        },
        env_overrides,
    })
}

/// Return true if two MCP specs have different audited credential mappings
/// (either declared slot names changed or the host's audited env-var target
/// changed between plugin versions).
pub fn credential_mapping_changed(
    home: &Path,
    current: &McpPackageSpec,
    target: &McpPackageSpec,
) -> bool {
    let slot_env_map = |spec: &McpPackageSpec| -> Option<BTreeMap<String, (String, bool)>> {
        let entry = lookup_trusted_plugin(home, &spec.plugin.id, &spec.plugin.version).ok()?;
        let mut out = BTreeMap::new();
        for slot in &spec.credentials {
            let mapping = entry.allowed_credentials.get(&slot.name)?;
            out.insert(
                slot.name.clone(),
                (mapping.env_var.clone(), mapping.required),
            );
        }
        Some(out)
    };
    if current.credentials != target.credentials {
        return true;
    }
    slot_env_map(current) != slot_env_map(target)
}

/// Return true if an MCP package requires at least one credential slot under
/// the host's audited mapping.
pub fn requires_credential_profile(home: &Path, spec: &McpPackageSpec) -> bool {
    if spec.credentials.is_empty() {
        return false;
    }
    match lookup_trusted_plugin(home, &spec.plugin.id, &spec.plugin.version) {
        Ok(entry) => spec.credentials.iter().any(|slot| {
            entry
                .allowed_credentials
                .get(&slot.name)
                .is_none_or(|mapping| mapping.required)
        }),
        Err(_) => true,
    }
}
