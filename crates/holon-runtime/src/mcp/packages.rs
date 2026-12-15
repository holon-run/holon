//! Connector package store and catalog client (stage 2 of #5351).
//!
//! Responsibilities owned by this module:
//! - Discover connector packages from the built-in catalog origin
//!   (`/connectors/index.json`, index schema v1 from stage 1).
//! - Download, verify (bytes + SHA-256 per index entry), and check
//!   compatibility before anything is stored.
//! - Store packages under `$HOLON_HOME/connector-packages/{official,custom}/
//!   <id>/<version>/` together with a local `package-lock.json` that pins the
//!   origin, id, exact version, and per-file digests. A same version with a
//!   different digest is rejected, never overwritten.
//! - Verify local copies on every load; a missing or corrupted package is an
//!   explicit error and never falls back to the catalog origin.
//!
//! The catalog distributes declarative data only; credentials never appear in
//! the index, the manifest, or the lock file. First fetch trusts the built-in
//! HTTPS origin; digests protect integrity after the first fetch and pin
//! repository content, not the website itself.

use super::McpHostError;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use holon_config::{
    http_auth_templates, validate_bound_profile, ConnectorBindingConfigFile,
    ConnectorPackageSource, CredentialKind, CredentialProfileFile, HttpConnectorAuth,
    HttpCredentialBinding,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

/// Built-in catalog origin: the docs website published from this repository.
pub const DEFAULT_CATALOG_ORIGIN: &str = "https://holon.run";
/// Catalog index path on the origin (index schema v1, stage 1 contract).
pub const CATALOG_INDEX_PATH: &str = "/connectors/index.json";
/// Index `basePath` every per-file path is relative to.
pub const CATALOG_BASE_PATH: &str = "/connectors/";
/// Package store root relative to `$HOLON_HOME`.
pub const PACKAGE_STORE_DIR: &str = "connector-packages";
/// Local lock file written beside the package files; never a catalog file.
pub const PACKAGE_LOCK_FILE: &str = "package-lock.json";
/// Cap on catalog file count and total bytes per package.
const MAX_PACKAGE_FILES: usize = 256;
const MAX_PACKAGE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PACKAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Cap on the fetched index document itself.
const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;

/// Capabilities this client build can execute (compatibility check input).
pub const CLIENT_CAPABILITIES: [&str; 2] = ["http", "openapi3"];

fn mcp_error(message: impl std::fmt::Display) -> McpHostError {
    McpHostError::SourceUnavailable(message.to_string())
}

/// Resolve the catalog origin. The built-in default is the only trusted
/// source; `HOLON_CONNECTOR_CATALOG_ORIGIN` is a development/test override
/// and accepts HTTPS anywhere or HTTP on loopback only.
pub fn resolve_catalog_origin() -> Result<String> {
    let raw = std::env::var("HOLON_CONNECTOR_CATALOG_ORIGIN")
        .ok()
        .filter(|value| !value.trim().is_empty());
    match raw {
        None => Ok(DEFAULT_CATALOG_ORIGIN.to_owned()),
        Some(origin) => {
            let url = url::Url::parse(origin.trim())
                .map_err(|error| anyhow!("invalid HOLON_CONNECTOR_CATALOG_ORIGIN: {error}"))?;
            let loopback_http = matches!(url.scheme(), "http")
                && matches!(
                    url.host_str(),
                    Some("127.0.0.1") | Some("localhost") | Some("[::1]")
                );
            if url.scheme() == "https" || loopback_http {
                Ok(url.to_string().trim_end_matches('/').to_owned())
            } else {
                bail!("HOLON_CONNECTOR_CATALOG_ORIGIN must be HTTPS (or loopback HTTP for tests)")
            }
        }
    }
}

/// A shared HTTP client for catalog fetches: no redirects, bounded timeouts.
pub fn catalog_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .context("catalog HTTP client")
}

/// Package store root under `$HOLON_HOME`.
pub fn package_store_root(home: &Path) -> PathBuf {
    home.join(PACKAGE_STORE_DIR)
}

/// Directory of one installed (or to-be-installed) package.
pub fn package_dir(
    home: &Path,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
) -> PathBuf {
    package_store_root(home)
        .join(source.as_str())
        .join(id)
        .join(version)
}

// ---------------------------------------------------------------------------
// Catalog index (schema v1, published by stage 1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIndex {
    schema: Value,
    #[serde(default)]
    base_path: Value,
    connectors: Vec<RawConnectorEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawConnectorEntry {
    id: String,
    name: String,
    summary: String,
    #[serde(default)]
    versions: Vec<RawVersionEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawVersionEntry {
    version: String,
    protocol: String,
    #[serde(default)]
    base_url: Value,
    auth: HttpConnectorAuth,
    #[serde(default)]
    requires: Value,
    #[serde(default)]
    files: Vec<RawIndexFile>,
    #[serde(default)]
    operations: Vec<RawIndexOperation>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawIndexFile {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIndexOperation {
    method: String,
    path: String,
    operation_id: String,
}

/// Validated catalog index (schema v1).
#[derive(Debug, Clone)]
pub struct CatalogIndex {
    pub origin: String,
    pub connectors: BTreeMap<String, CatalogConnectorEntry>,
}

/// One catalog connector with its version entries.
#[derive(Debug, Clone)]
pub struct CatalogConnectorEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub versions: Vec<CatalogVersionEntry>,
}

/// One validated version entry from the index.
#[derive(Debug, Clone)]
pub struct CatalogVersionEntry {
    pub version: String,
    pub protocol: String,
    pub base_url: String,
    pub auth: HttpConnectorAuth,
    pub capabilities: Vec<String>,
    pub files: Vec<CatalogFileEntry>,
    pub operations: Vec<CatalogOperationSummary>,
}

/// One operation advertised by a catalog version entry.
#[derive(Debug, Clone)]
pub struct CatalogOperationSummary {
    pub method: String,
    pub path: String,
    pub operation_id: String,
}

/// One per-file record with path (relative to `basePath`), size, digest.
#[derive(Debug, Clone)]
pub struct CatalogFileEntry {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

impl CatalogIndex {
    /// Find one connector by id.
    pub fn connector(&self, id: &str) -> Result<&CatalogConnectorEntry> {
        self.connectors
            .get(id)
            .ok_or_else(|| anyhow!("connector '{id}' is not in the catalog index"))
    }

    /// Pick a version entry: the exact `version`, or the latest (last entry
    /// in ascending semantic order) when `None`.
    pub fn version<'a>(
        &'a self,
        id: &str,
        version: Option<&str>,
    ) -> Result<(&'a CatalogConnectorEntry, &'a CatalogVersionEntry, bool)> {
        let connector = self.connector(id)?;
        match version {
            Some(version) => {
                let entry = connector
                    .versions
                    .iter()
                    .find(|entry| entry.version == version)
                    .ok_or_else(|| {
                        anyhow!("connector '{id}' has no version {version} in the catalog index")
                    })?;
                Ok((connector, entry, false))
            }
            None => {
                let entry = connector.versions.last().ok_or_else(|| {
                    anyhow!("connector '{id}' has no versions in the catalog index")
                })?;
                Ok((connector, entry, true))
            }
        }
    }
}

fn auth_type(auth: &HttpConnectorAuth) -> &'static str {
    match auth {
        HttpConnectorAuth::None {} => "none",
        HttpConnectorAuth::Bearer {} => "bearer",
        HttpConnectorAuth::Basic {} => "basic",
        HttpConnectorAuth::Headers { .. } => "headers",
    }
}

impl CatalogVersionEntry {
    pub fn auth_type(&self) -> &'static str {
        auth_type(&self.auth)
    }

    /// Client compatibility check: unknown protocol, auth, or a capability
    /// this client lacks is rejected, never silently skipped.
    pub fn check_compatibility(&self) -> Result<()> {
        if self.protocol != "openapi3" {
            bail!(
                "connector package requires unsupported protocol '{}' \
                 (this client supports openapi3)",
                self.protocol
            );
        }
        http_auth_templates(&self.auth).context("invalid package auth declaration")?;
        let supported: BTreeSet<&str> = CLIENT_CAPABILITIES.iter().copied().collect();
        let missing: Vec<&str> = self
            .capabilities
            .iter()
            .map(String::as_str)
            .filter(|capability| !supported.contains(capability))
            .collect();
        if !missing.is_empty() {
            bail!(
                "connector package requires capabilities this client lacks: {missing:?} \
                 (supported: {CLIENT_CAPABILITIES:?})"
            );
        }
        Ok(())
    }
}

fn validate_index_string(value: &Value, field: &str) -> Result<String> {
    value
        .as_str()
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| anyhow!("catalog index entry has an invalid {field}"))
}

fn validate_path_segment(segment: &str) -> Result<()> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.starts_with('.')
        || segment.contains('/')
        || segment.contains('\\')
        || segment.chars().any(|c| c.is_control())
    {
        bail!("catalog index entry contains an unsafe path segment '{segment}'");
    }
    Ok(())
}

fn validate_package_target(target: &str) -> Result<()> {
    let url = url::Url::parse(target).map_err(|_| anyhow!("invalid package target"))?;
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !target.bytes().all(|c| c.is_ascii_graphic())
    {
        bail!("invalid package target");
    }
    Ok(())
}

/// Parse and validate a fetched index document against the v1 contract.
pub fn parse_catalog_index(origin: &str, bytes: &[u8]) -> Result<CatalogIndex> {
    let raw: RawIndex = serde_json::from_slice(bytes)
        .map_err(|_| anyhow!("invalid catalog index or unsupported auth declaration"))?;
    if raw.schema.as_i64() != Some(1) {
        bail!(
            "catalog index schema {} is unsupported (expected 1)",
            raw.schema
        );
    }
    if raw.base_path.as_str() != Some(CATALOG_BASE_PATH) {
        bail!(
            "catalog index basePath {} is unsupported (expected {CATALOG_BASE_PATH})",
            raw.base_path
        );
    }
    let mut connectors = BTreeMap::new();
    for mut connector in raw.connectors {
        ConnectorPackageSource::validate_package_id(&connector.id)?;
        if connector.versions.is_empty() {
            bail!("catalog connector '{}' has no versions", connector.id);
        }
        let mut versions = Vec::with_capacity(connector.versions.len());
        for mut entry in connector.versions.drain(..) {
            ConnectorPackageSource::validate_package_version(&entry.version)?;
            let base_url = validate_index_string(&entry.base_url, "baseUrl")?;
            validate_package_target(&base_url)?;
            http_auth_templates(&entry.auth).context("invalid catalog auth declaration")?;
            let capabilities: Vec<String> = entry
                .requires
                .get("capabilities")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if capabilities.is_empty() {
                bail!(
                    "catalog entry {}/{} declares no required capabilities",
                    connector.id,
                    entry.version
                );
            }
            if entry.files.is_empty() {
                bail!(
                    "catalog entry {}/{} lists no files",
                    connector.id,
                    entry.version
                );
            }
            if entry.files.len() > MAX_PACKAGE_FILES {
                bail!(
                    "catalog entry {}/{} lists too many files (max {MAX_PACKAGE_FILES})",
                    connector.id,
                    entry.version
                );
            }
            let prefix = format!("{}/{}/", connector.id, entry.version);
            let mut total_bytes = 0u64;
            let mut files = Vec::with_capacity(entry.files.len());
            for file in entry.files.drain(..) {
                if !file.path.starts_with(&prefix)
                    || file.path.len() == prefix.len()
                    || file.path.contains('\\')
                    || file.sha256.len() != 64
                    || !file.sha256.chars().all(|c| c.is_ascii_hexdigit())
                    || file.bytes == 0
                    || file.bytes > MAX_PACKAGE_FILE_BYTES
                {
                    bail!(
                        "catalog entry {}/{} has an invalid file record '{}'",
                        connector.id,
                        entry.version,
                        file.path
                    );
                }
                for segment in file.path[prefix.len()..].split('/') {
                    validate_path_segment(segment)?;
                }
                total_bytes += file.bytes;
                files.push(CatalogFileEntry {
                    path: file.path,
                    bytes: file.bytes,
                    sha256: file.sha256.to_ascii_lowercase(),
                });
            }
            if total_bytes > MAX_PACKAGE_TOTAL_BYTES {
                bail!(
                    "catalog entry {}/{} is too large ({total_bytes} bytes, max {MAX_PACKAGE_TOTAL_BYTES})",
                    connector.id,
                    entry.version
                );
            }
            versions.push(CatalogVersionEntry {
                version: entry.version,
                protocol: entry.protocol,
                base_url,
                auth: entry.auth,
                capabilities,
                files,
                operations: entry
                    .operations
                    .into_iter()
                    .map(|operation| CatalogOperationSummary {
                        method: operation.method,
                        path: operation.path,
                        operation_id: operation.operation_id,
                    })
                    .collect(),
            });
        }
        versions.sort_by(|a, b| compare_versions(&a.version, &b.version));
        connectors.insert(
            connector.id.clone(),
            CatalogConnectorEntry {
                id: connector.id,
                name: connector.name,
                summary: connector.summary,
                versions,
            },
        );
    }
    Ok(CatalogIndex {
        origin: origin.to_owned(),
        connectors,
    })
}

/// Ascending semantic version compare (numeric major.minor.patch).
pub fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    let parse = |version: &str| -> Vec<u64> {
        version
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    parse(left).cmp(&parse(right))
}

/// Fetch and validate the catalog index from the origin.
pub async fn fetch_catalog_index(http: &reqwest::Client, origin: &str) -> Result<CatalogIndex> {
    let url = format!("{origin}{CATALOG_INDEX_PATH}");
    let response = http
        .get(&url)
        .send()
        .await
        .with_context(|| format!("catalog origin {url} is unreachable"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("catalog index fetch failed: {url} returned HTTP {status}");
    }
    let bytes = response
        .bytes()
        .await
        .with_context(|| format!("catalog index read failed: {url}"))?;
    if bytes.len() as u64 > MAX_INDEX_BYTES {
        bail!("catalog index {url} exceeds {MAX_INDEX_BYTES} bytes");
    }
    parse_catalog_index(origin, &bytes)
}

// ---------------------------------------------------------------------------
// Local package lock and store
// ---------------------------------------------------------------------------

/// Local lock written at install time. Pins the origin, source, id, exact
/// version, and per-file digests so later loads verify content without any
/// network access. Never contains credentials.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageLock {
    pub schema: u32,
    pub source: ConnectorPackageSource,
    /// Catalog origin the package was installed from.
    pub origin: String,
    pub id: String,
    pub version: String,
    pub name: String,
    pub summary: String,
    pub protocol: String,
    pub base_url: String,
    pub auth_type: String,
    /// Original v1 locks only carried the type for anonymous and bearer packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<HttpConnectorAuth>,
    pub capabilities: Vec<String>,
    /// Version-local path of the human-readable description file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Files exactly as recorded in the catalog index (path relative to the
    /// index `basePath`, plus size and SHA-256).
    pub files: Vec<LockFileEntry>,
    pub installed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockFileEntry {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

impl PackageLock {
    fn declaration(&self) -> Result<&HttpConnectorAuth> {
        let auth = match (&self.auth, self.auth_type.as_str()) {
            (None, "none") => &HttpConnectorAuth::None {},
            (None, "bearer") => &HttpConnectorAuth::Bearer {},
            (Some(auth), kind) if auth_type(auth) == kind => auth,
            _ => bail!("missing or inconsistent package auth declaration"),
        };
        http_auth_templates(auth)?;
        Ok(auth)
    }

    /// Metadata for a local consent prompt; never a grant to read credentials.
    pub fn credential_binding(&self) -> Result<HttpCredentialBinding> {
        Ok(HttpCredentialBinding {
            target: self.base_url.clone(),
            auth: self.declaration()?.clone(),
        })
    }

    /// Validate the actual profile against the verified target. None means
    /// no reference, not a missing entry in the credential store.
    pub fn validate_credential(&self, profile: Option<&CredentialProfileFile>) -> Result<()> {
        self.declaration()?;
        match (self.auth_type.as_str(), profile) {
            ("none", None) => Ok(()),
            ("none", Some(_)) => bail!("anonymous package cannot have a credential profile"),
            ("bearer", Some(profile))
                if profile.kind == CredentialKind::BearerToken
                    && !profile.material.is_empty()
                    && profile.material.bytes().all(|byte| byte.is_ascii_graphic())
                    && profile.username.is_none()
                    && profile.password.is_none()
                    && profile.fields.is_empty()
                    && profile.headers.is_empty()
                    && profile.http_binding.is_none()
                    && profile.oauth.is_none() =>
            {
                Ok(())
            }
            ("bearer", _) => bail!(
                "package requires a bearer token profile without other credentials or mappings"
            ),
            ("basic" | "headers", Some(profile)) if profile.kind == CredentialKind::ApiKey => {
                let expected = self.credential_binding()?;
                if profile.http_binding.as_ref() != Some(&expected) {
                    bail!("confirm the package target and credential mapping again");
                }
                validate_bound_profile(profile, &expected)
            }
            _ => bail!("package requires a confirmed HTTP api_key profile"),
        }
    }

    /// Version-local relative path of a catalog file entry.
    pub fn local_relative_path(&self, entry: &LockFileEntry) -> Result<String> {
        let prefix = format!("{}/{}/", self.id, self.version);
        entry
            .path
            .strip_prefix(&prefix)
            .map(str::to_owned)
            .filter(|relative| !relative.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "package lock file entry '{}' escapes the {}/{} package",
                    entry.path,
                    self.id,
                    self.version
                )
            })
    }
}

/// Outcome of an install attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Files were staged, verified, and atomically committed into the store.
    Installed,
    /// The same version with the same digests was already present.
    AlreadyPresent,
}

/// An installed package verified against its local lock.
#[derive(Debug, Clone)]
pub struct VerifiedPackage {
    pub dir: PathBuf,
    pub lock: PackageLock,
}

impl VerifiedPackage {
    /// Absolute path of the version-local file.
    pub fn local_path(&self, relative: &str) -> PathBuf {
        self.dir.join(relative)
    }

    /// Path of the OpenAPI document inside the package.
    pub fn openapi_document_path(&self, relative: &str) -> PathBuf {
        self.local_path(relative)
    }

    /// The schema-relative locator used by the UXC adapter (absolute path).
    pub fn schema_locator(&self, relative: &str) -> Result<String> {
        let path = std::fs::canonicalize(self.local_path(relative))
            .with_context(|| format!("package schema file '{relative}' is missing"))?;
        let locator = path
            .to_str()
            .ok_or_else(|| anyhow!("package schema path is not valid UTF-8"))?;
        if path.is_relative() || url::Url::parse(locator).is_ok() {
            bail!("package schema locator must stay an absolute file path");
        }
        Ok(locator.to_owned())
    }
}

/// Summary row for `list installed` responses.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct InstalledPackageSummary {
    pub source: String,
    pub id: String,
    pub version: String,
    pub name: String,
    pub summary: String,
    pub protocol: String,
    pub base_url: String,
    pub auth_type: String,
    pub capabilities: Vec<String>,
    pub files: usize,
    pub installed_at: Option<DateTime<Utc>>,
    /// Present when the directory exists but its lock is unreadable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_error: Option<String>,
}

fn lock_path(dir: &Path) -> PathBuf {
    dir.join(PACKAGE_LOCK_FILE)
}

fn lock_from_entries(
    origin: &str,
    source: ConnectorPackageSource,
    connector: &CatalogConnectorEntry,
    entry: &CatalogVersionEntry,
    files: Vec<LockFileEntry>,
) -> PackageLock {
    PackageLock {
        schema: 1,
        source,
        origin: origin.to_owned(),
        id: connector.id.clone(),
        version: entry.version.clone(),
        name: connector.name.clone(),
        summary: connector.summary.clone(),
        protocol: entry.protocol.clone(),
        base_url: entry.base_url.clone(),
        auth_type: entry.auth_type().to_owned(),
        auth: Some(entry.auth.clone()),
        capabilities: entry.capabilities.clone(),
        description: None,
        files,
        installed_at: Utc::now(),
    }
}

/// Download one catalog file and verify size + SHA-256 against the index.
async fn download_verified_file(
    http: &reqwest::Client,
    origin: &str,
    file: &CatalogFileEntry,
) -> Result<Vec<u8>> {
    let url = format!("{origin}{CATALOG_BASE_PATH}{}", file.path);
    let response = http
        .get(&url)
        .send()
        .await
        .with_context(|| format!("catalog file {url} is unreachable"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("catalog file fetch failed: {url} returned HTTP {status}");
    }
    let bytes = response
        .bytes()
        .await
        .with_context(|| format!("catalog file read failed: {url}"))?;
    if bytes.len() as u64 != file.bytes {
        bail!(
            "catalog file {url} has {} bytes, expected {}",
            bytes.len(),
            file.bytes
        );
    }
    let digest = sha256_hex(&bytes);
    if digest != file.sha256 {
        bail!(
            "catalog file {url} digest mismatch: downloaded {} but index pins {}",
            digest,
            file.sha256
        );
    }
    Ok(bytes.to_vec())
}

fn write_package_file(dir: &Path, relative: &str, bytes: &[u8]) -> Result<()> {
    let path = dir.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("package directory {}", parent.display()))?;
    }
    std::fs::write(&path, bytes).with_context(|| format!("package file {}", path.display()))?;
    Ok(())
}

/// Download all files of a version entry into `dir`, verifying each one.
async fn download_version_files(
    http: &reqwest::Client,
    origin: &str,
    entry: &CatalogVersionEntry,
    dir: &Path,
) -> Result<Vec<LockFileEntry>> {
    let mut files = Vec::with_capacity(entry.files.len());
    for file in &entry.files {
        let relative = file.path.splitn(3, '/').nth(2).unwrap_or_default();
        if relative.is_empty() {
            bail!(
                "catalog file path '{}' has no version-local part",
                file.path
            );
        }
        if relative.eq_ignore_ascii_case(PACKAGE_LOCK_FILE) {
            bail!(
                "catalog file '{}' collides with the local lock file name",
                file.path
            );
        }
        let bytes = download_verified_file(http, origin, file).await?;
        write_package_file(dir, relative, &bytes)?;
        files.push(LockFileEntry {
            path: file.path.clone(),
            bytes: file.bytes,
            sha256: file.sha256.clone(),
        });
    }
    Ok(files)
}

fn read_lock(dir: &Path) -> Result<PackageLock> {
    let path = lock_path(dir);
    let bytes = std::fs::read(&path).with_context(|| format!("package lock {}", path.display()))?;
    let lock: PackageLock =
        serde_json::from_slice(&bytes).context("package lock is not valid JSON")?;
    if lock.schema != 1 {
        bail!(
            "package lock schema {} is unsupported (expected 1)",
            lock.schema
        );
    }
    Ok(lock)
}

/// True when the local lock pins exactly the index entry's file set.
fn lock_matches_entry(lock: &PackageLock, entry: &CatalogVersionEntry) -> bool {
    lock.protocol == entry.protocol
        && lock.base_url == entry.base_url
        && lock.declaration().ok() == Some(&entry.auth)
        && lock.capabilities == entry.capabilities
        && lock.files.len() == entry.files.len()
        && lock
            .files
            .iter()
            .zip(entry.files.iter())
            .all(|(left, right)| {
                left.path == right.path && left.bytes == right.bytes && left.sha256 == right.sha256
            })
}

const STAGING_PREFIX: &str = ".staging-";

fn staging_directory(target: &Path) -> Result<tempfile::TempDir> {
    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("package directory path has no parent"))?;
    std::fs::create_dir_all(parent).context("package store")?;
    tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(parent)
        .context("package staging directory")
}

/// Install one catalog version into the package store.
///
/// Stages into a temporary directory, verifies every file against the index,
/// then atomically renames into place. A same version with different digests
/// is rejected; the same digests are an idempotent no-op.
pub async fn install_version(
    http: &reqwest::Client,
    home: &Path,
    origin: &str,
    source: ConnectorPackageSource,
    connector: &CatalogConnectorEntry,
    entry: &CatalogVersionEntry,
) -> Result<(InstallOutcome, PackageLock)> {
    entry.check_compatibility()?;
    let target = package_dir(home, source, &connector.id, &entry.version);
    if target.try_exists().context("package store")? {
        let package = load_package(home, source, &connector.id, &entry.version)?;
        if lock_matches_entry(&package.lock, entry) {
            load_package_document(&package).await.map_err(mcp_error)?;
            return Ok((InstallOutcome::AlreadyPresent, package.lock));
        }
        bail!(
            "package {}/{} is already installed with different content; \
             a released version is immutable and cannot be overwritten",
            connector.id,
            entry.version
        );
    }
    let staged = stage_version(http, home, origin, source, connector, entry).await?;
    let (outcome, lock, _) = commit_staged_package(home, &staged)?;
    Ok((outcome, lock))
}

/// Load a package from the store and verify its local integrity.
///
/// Every declared file is re-hashed against the lock. Any mismatch, missing
/// file, or extra file is an explicit error; this path never touches the
/// catalog origin.
pub fn load_package(
    home: &Path,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
) -> Result<VerifiedPackage, McpHostError> {
    ConnectorPackageSource::validate_package_id(id).map_err(|error| mcp_error(error))?;
    ConnectorPackageSource::validate_package_version(version).map_err(|error| mcp_error(error))?;
    let dir = package_dir(home, source, id, version);
    let lock = read_lock(&dir).map_err(|error| {
        mcp_error(format!(
            "connector package {}/{}/{} is missing or unreadable: {error}; \
             reinstall the package (no catalog fallback)",
            source.as_str(),
            id,
            version
        ))
    })?;
    if lock.source != source || lock.id != id || lock.version != version {
        return Err(mcp_error(format!(
            "connector package directory {}/{}/{} holds a lock for {}/{}/{}",
            source.as_str(),
            id,
            version,
            lock.source.as_str(),
            lock.id,
            lock.version
        )));
    }
    verify_lock_files(&dir, &lock).map_err(|error| mcp_error(error))?;
    checked_manifest(&dir, &lock).map_err(mcp_error)?;
    Ok(VerifiedPackage { dir, lock })
}

/// Re-hash every declared file and require an exact file set.
fn verify_lock_files(dir: &Path, lock: &PackageLock) -> Result<()> {
    let mut declared: BTreeSet<PathBuf> = BTreeSet::new();
    for entry in &lock.files {
        let relative = lock.local_relative_path(entry)?;
        let path = dir.join(&relative);
        let bytes = std::fs::read(&path).with_context(|| {
            format!(
                "package file '{}' of {}/{} is missing",
                relative, lock.id, lock.version
            )
        })?;
        let digest = sha256_hex(&bytes);
        if bytes.len() as u64 != entry.bytes || digest != entry.sha256 {
            bail!(
                "package file '{}' of {}/{} is corrupted (size {} digest {} but the lock pins \
                 {} bytes and digest {}); reinstall the package (no catalog fallback)",
                relative,
                lock.id,
                lock.version,
                bytes.len(),
                digest,
                entry.bytes,
                entry.sha256
            );
        }
        declared.insert(path);
    }
    let mut present: BTreeSet<PathBuf> = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for item in std::fs::read_dir(&current)
            .with_context(|| format!("package directory {}", current.display()))?
        {
            let item = item.with_context(|| format!("package directory {}", current.display()))?;
            let path = item.path();
            let file_type = item
                .file_type()
                .with_context(|| format!("package entry {}", path.display()))?;
            if file_type.is_symlink() {
                bail!(
                    "package directory {} contains a symlink {}",
                    dir.display(),
                    path.display()
                );
            }
            if file_type.is_dir() {
                stack.push(path);
            } else {
                present.insert(path);
            }
        }
    }
    let lock_file = lock_path(dir);
    present.remove(&lock_file);
    if present != declared {
        let extra: Vec<String> = present
            .difference(&declared)
            .map(|path| path.display().to_string())
            .collect();
        let missing: Vec<String> = declared
            .difference(&present)
            .map(|path| path.display().to_string())
            .collect();
        bail!(
            "package {}/{} file set does not match its lock (extra: {extra:?}, missing: {missing:?})",
            lock.id,
            lock.version
        );
    }
    Ok(())
}

/// List installed packages across both sources. Entries with unreadable
/// locks are reported with a `lock_error` instead of being hidden.
pub fn list_installed(home: &Path) -> Result<Vec<InstalledPackageSummary>> {
    let root = package_store_root(home);
    let mut summaries = Vec::new();
    for source in [
        ConnectorPackageSource::Official,
        ConnectorPackageSource::Custom,
    ] {
        let source_dir = root.join(source.as_str());
        let Some(ids) = std::fs::read_dir(&source_dir).ok() else {
            continue;
        };
        let mut ids: Vec<_> = ids.filter_map(Result::ok).collect();
        ids.sort_by_key(|entry| entry.file_name());
        for id_entry in ids {
            let id = id_entry.file_name().to_string_lossy().to_string();
            let Some(versions) = std::fs::read_dir(id_entry.path()).ok() else {
                continue;
            };
            let mut versions: Vec<_> = versions.filter_map(Result::ok).collect();
            versions.sort_by_key(|entry| entry.file_name());
            for version_entry in versions {
                let version = version_entry.file_name().to_string_lossy().to_string();
                if version.starts_with(STAGING_PREFIX) {
                    continue;
                }
                let dir = version_entry.path();
                match read_lock(&dir) {
                    Ok(lock) => summaries.push(InstalledPackageSummary {
                        source: source.as_str().to_owned(),
                        id: lock.id.clone(),
                        version: lock.version.clone(),
                        name: lock.name.clone(),
                        summary: lock.summary.clone(),
                        protocol: lock.protocol.clone(),
                        base_url: lock.base_url.clone(),
                        auth_type: lock.auth_type.clone(),
                        capabilities: lock.capabilities.clone(),
                        files: lock.files.len(),
                        installed_at: Some(lock.installed_at),
                        lock_error: None,
                    }),
                    Err(error) => summaries.push(InstalledPackageSummary {
                        source: source.as_str().to_owned(),
                        id: id.clone(),
                        version: version.clone(),
                        name: String::new(),
                        summary: String::new(),
                        protocol: String::new(),
                        base_url: String::new(),
                        auth_type: String::new(),
                        capabilities: Vec::new(),
                        files: 0,
                        installed_at: None,
                        lock_error: Some(error.to_string()),
                    }),
                }
            }
        }
    }
    Ok(summaries)
}

/// Remove an installed package directory. The caller must first verify no
/// connector instance still references it. Credential profiles are never
/// touched by this operation.
pub fn uninstall_package(
    home: &Path,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
) -> Result<()> {
    let dir = package_dir(home, source, id, version);
    let canonical = std::fs::canonicalize(&dir)
        .with_context(|| format!("package {id}/{version} is not installed"))?;
    let root = std::fs::canonicalize(&package_store_root(home)).context("package store root")?;
    if !canonical.starts_with(&root) {
        bail!("package path escapes the package store");
    }
    std::fs::remove_dir_all(&canonical)
        .with_context(|| format!("remove package {}", canonical.display()))?;
    // Drop now-empty parent directories when possible; ignore failures.
    if let Some(parent) = canonical.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Staged packages and upgrade/rollback planning
// ---------------------------------------------------------------------------

/// A version entry downloaded and verified into a temporary directory.
/// Used by upgrade planning (`stage, verify, build operations`) and by the
/// commit path before the atomic store rename. Staging itself never
/// authenticates anywhere: only anonymous catalog downloads happen.
pub struct StagedPackage {
    /// Temporary staging directory; removed when dropped unless consumed.
    staging: tempfile::TempDir,
    pub lock: PackageLock,
    /// Parsed OpenAPI document from the staged schema file.
    pub document: Value,
    /// Operation inventory extracted from `document`.
    pub operations: BTreeMap<String, OperationFacts>,
}

impl StagedPackage {
    /// Absolute path of a version-local staged file.
    pub fn local_path(&self, relative: &str) -> PathBuf {
        self.staging.path().join(relative)
    }
}

/// The manifest-relative path of the OpenAPI schema inside a package.
/// The catalog contract has no dedicated schema-path field in the index, so
/// the lock records the fixed stage-1 layout: `openapi.yaml` beside the
/// manifest unless the manifest declares another `apiSchema` file. The lock
/// is built from the index, whose files always include the schema document
/// pinned by digest; we locate it by asking the manifest.
const DEFAULT_SCHEMA_FILE: &str = "openapi.yaml";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    format_version: u32,
    id: String,
    version: String,
    protocol: String,
    base_url: String,
    auth: HttpConnectorAuth,
    api_schema: Option<String>,
}

/// Never derive consent from the lock's type alone, even for an old v1 lock.
fn checked_manifest(dir: &Path, lock: &PackageLock) -> Result<String> {
    validate_package_target(&lock.base_url)?;
    let bytes = std::fs::read(dir.join("connector.yaml")).context("missing package manifest")?;
    let manifest: Manifest = serde_yaml::from_slice(&bytes)
        .map_err(|_| anyhow!("invalid package manifest or auth declaration"))?;
    if manifest.format_version != 1
        || manifest.id != lock.id
        || manifest.version != lock.version
        || manifest.protocol != "openapi3"
        || manifest.protocol != lock.protocol
        || manifest.base_url != lock.base_url
        || &manifest.auth != lock.declaration()?
    {
        bail!("package manifest does not match the locked identity, target or auth");
    }
    let schema = manifest
        .api_schema
        .unwrap_or_else(|| DEFAULT_SCHEMA_FILE.into());
    for segment in schema.split('/') {
        validate_path_segment(segment)?;
    }
    if schema.eq_ignore_ascii_case(PACKAGE_LOCK_FILE) {
        bail!("manifest apiSchema collides with the local lock file name");
    }
    Ok(schema)
}

/// Convert a parsed YAML value into the JSON value the runtime and the UXC
/// adapters consume. OpenAPI allows non-string mapping keys (for example
/// numeric response codes), which JSON represents as strings.
fn yaml_value_to_json(value: serde_yaml::Value) -> Result<Value> {
    use serde_yaml::Value as Yaml;
    Ok(match value {
        Yaml::Null => Value::Null,
        Yaml::Bool(flag) => Value::Bool(flag),
        Yaml::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Value::Number(integer.into())
            } else if let Some(unsigned) = number.as_u64() {
                Value::Number(unsigned.into())
            } else if let Some(float) = number.as_f64() {
                serde_json::Number::from_f64(float)
                    .map(Value::Number)
                    .ok_or_else(|| anyhow!("non-finite YAML number"))?
            } else {
                bail!("unsupported YAML number");
            }
        }
        Yaml::String(text) => Value::String(text),
        Yaml::Sequence(items) => Value::Array(
            items
                .into_iter()
                .map(yaml_value_to_json)
                .collect::<Result<_>>()?,
        ),
        Yaml::Mapping(mapping) => {
            let mut object = serde_json::Map::new();
            for (key, item) in mapping {
                let key = match key {
                    Yaml::String(text) => text,
                    Yaml::Number(number) => number.to_string(),
                    Yaml::Bool(flag) => flag.to_string(),
                    _ => bail!("unsupported YAML mapping key"),
                };
                object.insert(key, yaml_value_to_json(item)?);
            }
            Value::Object(object)
        }
        Yaml::Tagged(tagged) => yaml_value_to_json(tagged.value)?,
    })
}

/// Parse a local OpenAPI schema file. Stage-1 catalog packages store the
/// schema as YAML, while the UXC OpenAPI adapter only reads JSON schema
/// files, so the runtime parses the local file itself and hands the
/// normalized JSON document to callers.
fn parse_package_schema(bytes: &[u8], relative: &str, target: &str) -> Result<Value> {
    let raw = std::str::from_utf8(bytes)
        .with_context(|| format!("package OpenAPI schema '{relative}' is not valid UTF-8"))?;
    let document: Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(json_error) => {
            let yaml = serde_yaml::from_str::<serde_yaml::Value>(raw).map_err(|yaml_error| {
                anyhow!("not valid JSON ({json_error}) or YAML ({yaml_error})")
            })?;
            yaml_value_to_json(yaml)?
        }
    };
    if !document
        .get("openapi")
        .and_then(Value::as_str)
        .is_some_and(|version| version.starts_with("3."))
        || document.get("swagger").is_some()
    {
        bail!("package requires an OpenAPI 3 document");
    }
    if document.get("servers").is_some()
        && document.pointer("/servers/0/url").and_then(Value::as_str) != Some(target)
    {
        bail!("OpenAPI server does not match the confirmed package target");
    }
    Ok(document)
}

/// Load and parse the OpenAPI document of a package through the UXC adapter
/// (local file locator; no network). Validates that the document's first
/// server matches the package's locked base URL.
pub async fn load_package_document(package: &VerifiedPackage) -> Result<Value> {
    read_package_document(package)
}

fn read_package_document(package: &VerifiedPackage) -> Result<Value> {
    let schema_relative = checked_manifest(&package.dir, &package.lock)?;
    let path = package.schema_locator(&schema_relative)?;
    let bytes = std::fs::read(&path).with_context(|| {
        format!(
            "package {}/{} OpenAPI schema '{}' is unreadable",
            package.lock.id, package.lock.version, schema_relative
        )
    })?;
    parse_package_schema(&bytes, &schema_relative, &package.lock.base_url).map_err(|error| {
        anyhow!(
            "package {}/{} OpenAPI schema '{}' is unreadable: {error}",
            package.lock.id,
            package.lock.version,
            schema_relative
        )
    })
}

/// Facts describing one OpenAPI operation.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct OperationFacts {
    pub method: String,
    pub path: String,
    /// `parameters` array (or null) for change detection.
    pub parameters: Value,
    /// `requestBody` object (or null) for change detection.
    pub request_body: Value,
}

const HTTP_METHODS: [&str; 7] = ["get", "put", "post", "delete", "options", "head", "patch"];

/// Extract the operation inventory (operationId -> facts) from an OpenAPI
/// document. Operations without an operationId are ignored; stage-1 catalog
/// validation already rejects them.
pub fn operation_inventory(document: &Value) -> BTreeMap<String, OperationFacts> {
    let mut operations = BTreeMap::new();
    let Some(paths) = document.get("paths").and_then(Value::as_object) else {
        return operations;
    };
    for (path, item) in paths {
        let Some(methods) = item.as_object() else {
            continue;
        };
        for (method, operation) in methods {
            if !HTTP_METHODS.contains(&method.as_str()) {
                continue;
            }
            let Some(operation) = operation.as_object() else {
                continue;
            };
            let Some(operation_id) = operation
                .get("operationId")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            operations.insert(
                operation_id,
                OperationFacts {
                    method: method.to_ascii_uppercase(),
                    path: path.clone(),
                    parameters: operation.get("parameters").cloned().unwrap_or(Value::Null),
                    request_body: operation.get("requestBody").cloned().unwrap_or(Value::Null),
                },
            );
        }
    }
    operations
}

/// Difference between the current and target package of one connector
/// instance, including the effect on effective bindings.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct PackageSwitchDiff {
    pub connector_id: String,
    pub from_version: String,
    pub to_version: String,
    /// Target address change, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_change: Option<TargetChange>,
    /// Auth type change, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_change: Option<AuthChange>,
    pub operations_added: Vec<OperationFacts>,
    pub operations_removed: Vec<OperationFacts>,
    pub operations_changed: Vec<ChangedOperation>,
    /// New operations that an existing binding would already cover after
    /// the switch: wildcard grants, or exact grants issued earlier for the
    /// same operation id. Each must be confirmed item by item.
    pub newly_covered_operations: Vec<String>,
    /// Currently granted operation ids that no longer exist in the target.
    pub grants_becoming_inert: Vec<String>,
    /// Bindings that reference this instance (agent id and grant summary).
    pub bindings: Vec<BindingEffect>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct TargetChange {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct AuthChange {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct ChangedOperation {
    pub operation_id: String,
    /// Fields whose JSON value differs: `method`, `path`, `parameters`,
    /// `request_body`.
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct BindingEffect {
    pub agent_id: String,
    pub tools: Vec<String>,
    pub wildcard: bool,
}

fn facts_fields_changed(
    operation_id: &str,
    current: &OperationFacts,
    target: &OperationFacts,
) -> Option<ChangedOperation> {
    let mut fields = Vec::new();
    if current.method != target.method {
        fields.push("method".to_owned());
    }
    if current.path != target.path {
        fields.push("path".to_owned());
    }
    if current.parameters != target.parameters {
        fields.push("parameters".to_owned());
    }
    if current.request_body != target.request_body {
        fields.push("request_body".to_owned());
    }
    if fields.is_empty() {
        None
    } else {
        Some(ChangedOperation {
            operation_id: operation_id.to_owned(),
            fields,
        })
    }
}

/// Compute the diff for switching one instance from its current package
/// (lock + operation inventory) to a target (lock + operation inventory),
/// given the instance's effective bindings. Pure: callers load the documents.
pub fn compute_switch_diff(
    connector_id: &str,
    current_lock: &PackageLock,
    current_ops: &BTreeMap<String, OperationFacts>,
    target_lock: &PackageLock,
    target_ops: &BTreeMap<String, OperationFacts>,
    bindings: &[ConnectorBindingConfigFile],
) -> PackageSwitchDiff {
    let mut operations_added = Vec::new();
    let mut operations_removed = Vec::new();
    let mut operations_changed = Vec::new();
    for (operation_id, facts) in target_ops {
        match current_ops.get(operation_id) {
            None => operations_added.push(facts.clone()),
            Some(current_facts) => {
                if let Some(changed) = facts_fields_changed(operation_id, current_facts, facts) {
                    operations_changed.push(changed);
                }
            }
        }
    }
    for (operation_id, facts) in current_ops {
        if !target_ops.contains_key(operation_id) {
            operations_removed.push(facts.clone());
        }
    }
    // New operations an existing binding would already cover after the
    // switch: wildcard grants, or exact grants issued earlier for the same
    // operation id. Each must be confirmed item by item.
    let mut newly_covered: BTreeSet<String> = BTreeSet::new();
    let mut inert: BTreeSet<String> = BTreeSet::new();
    let mut binding_effects = Vec::new();
    for binding in bindings
        .iter()
        .filter(|binding| binding.connector_id == connector_id)
    {
        let wildcard = binding.tools.iter().any(|tool| tool == "*");
        binding_effects.push(BindingEffect {
            agent_id: binding.agent_id.clone(),
            tools: binding.tools.clone(),
            wildcard,
        });
        for tool in &binding.tools {
            if tool == "*" {
                for operation_id in target_ops.keys() {
                    if !current_ops.contains_key(operation_id) {
                        newly_covered.insert(operation_id.clone());
                    }
                }
            } else if !target_ops.contains_key(tool) {
                inert.insert(tool.clone());
            } else if !current_ops.contains_key(tool) {
                newly_covered.insert(tool.clone());
            }
        }
    }
    PackageSwitchDiff {
        connector_id: connector_id.to_owned(),
        from_version: current_lock.version.clone(),
        to_version: target_lock.version.clone(),
        target_change: (current_lock.base_url != target_lock.base_url).then(|| TargetChange {
            from: current_lock.base_url.clone(),
            to: target_lock.base_url.clone(),
        }),
        auth_change: (current_lock.declaration().ok() != target_lock.declaration().ok()).then(
            || AuthChange {
                from: current_lock.auth_type.clone(),
                to: target_lock.auth_type.clone(),
            },
        ),
        operations_added,
        operations_removed,
        operations_changed,
        newly_covered_operations: newly_covered.into_iter().collect(),
        grants_becoming_inert: inert.into_iter().collect(),
        bindings: binding_effects,
    }
}

/// Stage one catalog version into a temporary directory: download and verify
/// every file, parse the OpenAPI document, and extract the operation
/// inventory. Stage beside the target for atomic rename, without publishing
/// a version or using credentials.
pub async fn stage_version(
    http: &reqwest::Client,
    home: &Path,
    origin: &str,
    source: ConnectorPackageSource,
    connector: &CatalogConnectorEntry,
    entry: &CatalogVersionEntry,
) -> Result<StagedPackage> {
    entry.check_compatibility()?;
    let staging = staging_directory(&package_dir(home, source, &connector.id, &entry.version))?;
    let files = download_version_files(http, origin, entry, staging.path()).await?;
    let lock = lock_from_entries(origin, source, connector, entry, files);
    let lock_bytes = serde_json::to_vec_pretty(&lock).context("serialize package lock")?;
    write_package_file(staging.path(), PACKAGE_LOCK_FILE, &lock_bytes)?;
    let schema_relative = checked_manifest(staging.path(), &lock)?;
    let schema_path = std::fs::canonicalize(staging.path().join(&schema_relative))
        .with_context(|| format!("staged schema '{schema_relative}' is missing"))?;
    let schema_bytes = std::fs::read(&schema_path)
        .with_context(|| format!("staged schema '{schema_relative}' is missing"))?;
    let document =
        parse_package_schema(&schema_bytes, &schema_relative, &lock.base_url).map_err(|error| {
            anyhow!(
                "staged package {}/{} OpenAPI schema is unreadable: {error}",
                connector.id,
                entry.version
            )
        })?;
    let operations = operation_inventory(&document);
    Ok(StagedPackage {
        staging,
        lock,
        document,
        operations,
    })
}

/// Commit a staged package into the package store (atomic rename). The
/// instance configuration switch happens afterwards in one transaction; if
/// that transaction fails, the installed-but-unreferenced package is a
/// harmless leftover and the old version keeps serving.
pub fn commit_staged_package(
    home: &Path,
    staged: &StagedPackage,
) -> Result<(
    InstallOutcome,
    PackageLock,
    BTreeMap<String, OperationFacts>,
)> {
    let target = package_dir(
        home,
        staged.lock.source,
        &staged.lock.id,
        &staged.lock.version,
    );
    let outcome = if target.try_exists().context("package store")? {
        InstallOutcome::AlreadyPresent
    } else {
        std::fs::rename(staged.staging.path(), &target)
            .with_context(|| format!("commit package into {}", target.display()))?;
        InstallOutcome::Installed
    };
    // Both paths must return facts about the installed bytes, not the download.
    let package = load_package(
        home,
        staged.lock.source,
        &staged.lock.id,
        &staged.lock.version,
    )?;
    if !lock_files_equal(&package.lock, &staged.lock) {
        bail!(
            "package {}/{} is already installed with different content; \
             a released version is immutable and cannot be overwritten",
            staged.lock.id,
            staged.lock.version
        );
    }
    let document = read_package_document(&package).map_err(mcp_error)?;
    Ok((outcome, package.lock, operation_inventory(&document)))
}

fn lock_files_equal(left: &PackageLock, right: &PackageLock) -> bool {
    left.id == right.id
        && left.version == right.version
        && left.protocol == right.protocol
        && left.base_url == right.base_url
        && left.declaration().ok() == right.declaration().ok()
        && left.capabilities == right.capabilities
        && left.files.len() == right.files.len()
        && left
            .files
            .iter()
            .zip(right.files.iter())
            .all(|(a, b)| a.path == b.path && a.bytes == b.bytes && a.sha256 == b.sha256)
}

/// Inspect an installed package for planning: verify it, load its document,
/// and extract the operation inventory.
pub async fn inspect_installed(
    home: &Path,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
) -> Result<(VerifiedPackage, Value, BTreeMap<String, OperationFacts>), McpHostError> {
    let package = load_package(home, source, id, version)?;
    let document = load_package_document(&package).await.map_err(mcp_error)?;
    let operations = operation_inventory(&document);
    Ok((package, document, operations))
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use axum::{routing::get, Router};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const V1_MANIFEST: &str = include_str!("../../../../connectors/billing/1.0.0/connector.yaml");
    const V1_SCHEMA: &str = include_str!("../../../../connectors/billing/1.0.0/openapi.yaml");
    const V1_README: &str = include_str!("../../../../connectors/billing/1.0.0/README.md");
    const V2_MANIFEST: &str = include_str!("../../../../connectors/billing/2.0.0/connector.yaml");
    const V2_SCHEMA: &str = include_str!("../../../../connectors/billing/2.0.0/openapi.yaml");
    const V2_README: &str = include_str!("../../../../connectors/billing/2.0.0/README.md");

    fn billing_files() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            (
                "billing/1.0.0/connector.yaml",
                V1_MANIFEST.as_bytes().to_vec(),
            ),
            ("billing/1.0.0/openapi.yaml", V1_SCHEMA.as_bytes().to_vec()),
            ("billing/1.0.0/README.md", V1_README.as_bytes().to_vec()),
            (
                "billing/2.0.0/connector.yaml",
                V2_MANIFEST.as_bytes().to_vec(),
            ),
            ("billing/2.0.0/openapi.yaml", V2_SCHEMA.as_bytes().to_vec()),
            ("billing/2.0.0/README.md", V2_README.as_bytes().to_vec()),
        ]
    }

    fn version_entry(version: &str, files: &[(&str, Vec<u8>)]) -> Value {
        json!({
            "version": version,
            "protocol": "openapi3",
            "baseUrl": if version == "1.0.0" {
                "https://api.billing.example.com"
            } else {
                "https://api.billing-v2.example.com"
            },
            "auth": {"type": "bearer"},
            "requires": {"capabilities": ["http", "openapi3"]},
            "description": "README.md",
            "files": files.iter().map(|(path, bytes)| json!({
                "path": path, "bytes": bytes.len(), "sha256": sha256_hex(bytes),
            })).collect::<Vec<_>>(),
            "operations": if version == "1.0.0" {
                json!([{"method": "GET", "path": "/invoices", "operationId": "listInvoices"}])
            } else {
                json!([
                    {"method": "GET", "path": "/invoices", "operationId": "listInvoices"},
                    {"method": "POST", "path": "/invoices", "operationId": "createInvoice"},
                ])
            },
        })
    }

    fn billing_index() -> Value {
        let files = billing_files();
        let v1: Vec<(&str, Vec<u8>)> = files[..3].to_vec();
        let v2: Vec<(&str, Vec<u8>)> = files[3..].to_vec();
        json!({
            "schema": 1,
            "basePath": "/connectors/",
            "source": {"repo": "holon-run/holon", "ref": "main", "sha": "0".repeat(40)},
            "connectors": [{
                "id": "billing",
                "name": "Billing",
                "summary": "Example billing service.",
                "versions": [
                    version_entry("1.0.0", &v1),
                    version_entry("2.0.0", &v2),
                ],
            }],
        })
    }

    /// Serve a fixture catalog; returns the origin URL and a request counter.
    async fn serve_catalog(
        index: Value,
        files: Vec<(&'static str, Vec<u8>)>,
    ) -> (String, Arc<AtomicUsize>) {
        let counter = Arc::new(AtomicUsize::new(0));
        let served: HashMap<String, Arc<Vec<u8>>> = files
            .into_iter()
            .map(|(path, bytes)| (format!("/connectors/{path}"), Arc::new(bytes)))
            .collect();
        let served = Arc::new(served);
        let counter_for_router = counter.clone();
        let index_json = Arc::new(index);
        let app = Router::new().route(
            "/connectors/{*path}",
            get(
                move |axum::extract::Path(path): axum::extract::Path<String>| async move {
                    counter_for_router.fetch_add(1, Ordering::SeqCst);
                    let path = format!("/connectors/{path}");
                    if path == "/connectors/index.json" {
                        return axum::Json((*index_json).clone()).into_response();
                    }
                    match served.get(&path) {
                        Some(bytes) => axum::http::Response::builder()
                            .status(200)
                            .body(axum::body::Body::from((**bytes).clone()))
                            .unwrap(),
                        None => axum::http::Response::builder()
                            .status(404)
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), counter)
    }

    async fn install_billing_v1(home: &Path, origin: &str) -> PackageLock {
        let http = catalog_http_client().unwrap();
        let index = fetch_catalog_index(&http, origin).await.unwrap();
        let (connector, entry, _) = index.version("billing", Some("1.0.0")).unwrap();
        let (outcome, lock) = install_version(
            &http,
            home,
            origin,
            ConnectorPackageSource::Official,
            connector,
            entry,
        )
        .await
        .unwrap();
        assert!(matches!(outcome, InstallOutcome::Installed));
        lock
    }

    #[tokio::test]
    async fn install_verifies_and_locks_the_package() {
        let home = tempfile::tempdir().unwrap();
        let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
        let lock = install_billing_v1(home.path(), &origin).await;
        assert_eq!(lock.id, "billing");
        assert_eq!(lock.version, "1.0.0");
        assert_eq!(lock.base_url, "https://api.billing.example.com");
        assert_eq!(lock.auth_type, "bearer");
        assert_eq!(lock.files.len(), 3);
        let dir = package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        );
        assert!(dir.join("connector.yaml").exists());
        assert!(dir.join("openapi.yaml").exists());
        assert!(dir.join(PACKAGE_LOCK_FILE).exists());
        // Listing works from the local store with no origin.
        let packages = list_installed(home.path()).unwrap();
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].id, "billing");
        assert_eq!(packages[0].version, "1.0.0");
        assert!(packages[0].lock_error.is_none());
    }

    #[tokio::test]
    async fn install_is_idempotent_for_the_same_digests() {
        let home = tempfile::tempdir().unwrap();
        let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
        install_billing_v1(home.path(), &origin).await;
        let http = catalog_http_client().unwrap();
        let index = fetch_catalog_index(&http, &origin).await.unwrap();
        let (connector, entry, _) = index.version("billing", Some("1.0.0")).unwrap();
        let (outcome, _) = install_version(
            &http,
            home.path(),
            &origin,
            ConnectorPackageSource::Official,
            connector,
            entry,
        )
        .await
        .unwrap();
        assert!(matches!(outcome, InstallOutcome::AlreadyPresent));

        let schema = package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .join("openapi.yaml");
        std::fs::remove_file(&schema).unwrap();
        let error = install_version(
            &http,
            home.path(),
            &origin,
            ConnectorPackageSource::Official,
            connector,
            entry,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("openapi.yaml"), "{error}");
        assert!(!schema.exists(), "must not repair an immutable version");
    }

    #[tokio::test]
    async fn a_known_same_version_with_a_different_digest_is_rejected() {
        let home = tempfile::tempdir().unwrap();
        let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
        install_billing_v1(home.path(), &origin).await;
        // The catalog now claims different content for the same version.
        let mut tampered = billing_files();
        tampered[1].1[0] ^= 0x01;
        let index = {
            let files = billing_files();
            let v1: Vec<(&str, Vec<u8>)> = files[..3].to_vec();
            let v2: Vec<(&str, Vec<u8>)> = files[3..].to_vec();
            let mut index = billing_index();
            let versions = index["connectors"][0]["versions"].as_array_mut().unwrap();
            versions[0] = version_entry("1.0.0", &tampered[..3].to_vec());
            let _ = (v1, v2);
            index
        };
        let (tampered_origin, _counter) = serve_catalog(index, tampered).await;
        let http = catalog_http_client().unwrap();
        let index = fetch_catalog_index(&http, &tampered_origin).await.unwrap();
        let (connector, entry, _) = index.version("billing", Some("1.0.0")).unwrap();
        let error = install_version(
            &http,
            home.path(),
            &tampered_origin,
            ConnectorPackageSource::Official,
            connector,
            entry,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("different content"),
            "unexpected error: {error}"
        );
        // The installed package still verifies.
        load_package(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .unwrap();
    }

    #[test]
    fn catalog_rejects_malformed_or_unsupported_auth_without_echoing_it() {
        for auth in [
            json!({"type":"unknown"}),
            json!({"type":"basic","password":"fixture-private"}),
            json!({"type":"headers","fields":[],"headers":[]}),
            json!({"type":"headers","fields":[{"name":"key","sensitive":true}],
                "headers":[{"name":"Host","template":"{{key}}"}]}),
        ] {
            let mut index = billing_index();
            index["connectors"][0]["versions"][0]["auth"] = auth;
            let error =
                parse_catalog_index(DEFAULT_CATALOG_ORIGIN, &serde_json::to_vec(&index).unwrap())
                    .unwrap_err();
            assert!(!format!("{error:#}").contains("fixture-private"));
        }
    }

    #[tokio::test]
    async fn verified_manifest_must_match_index_and_local_lock() {
        let home = tempfile::tempdir().unwrap();
        let (origin, _) = serve_catalog(billing_index(), billing_files()).await;
        let http = catalog_http_client().unwrap();
        let index = fetch_catalog_index(&http, &origin).await.unwrap();
        let (connector, entry, _) = index.version("billing", Some("1.0.0")).unwrap();
        let mut changed = entry.clone();
        changed.auth = HttpConnectorAuth::Basic {};
        let source = ConnectorPackageSource::Official;
        assert!(
            install_version(&http, home.path(), &origin, source, connector, &changed)
                .await
                .is_err()
        );
        let dir = package_dir(home.path(), source, "billing", "1.0.0");
        assert!(!dir.exists());
        let mut lock = install_billing_v1(home.path(), &origin).await;
        lock.auth_type = "none".into();
        lock.auth = None;
        std::fs::write(lock_path(&dir), serde_json::to_vec(&lock).unwrap()).unwrap();
        assert!(load_package(home.path(), source, "billing", "1.0.0").is_err());
    }

    #[test]
    fn compatibility_rejects_unknown_protocol_auth_and_capabilities() {
        let entry = CatalogVersionEntry {
            version: "1.0.0".into(),
            protocol: "grpc".into(),
            base_url: "https://api.billing.example.com".into(),
            auth: HttpConnectorAuth::Basic {},
            capabilities: vec!["http".into(), "grpc".into()],
            files: vec![],
            operations: vec![],
        };
        let error = entry.check_compatibility().unwrap_err();
        let message = error.to_string();
        assert!(message.contains("protocol"));
        let entry = CatalogVersionEntry {
            protocol: "openapi3".into(),
            auth: HttpConnectorAuth::Headers {
                fields: vec![],
                headers: vec![],
            },
            capabilities: vec!["http".into()],
            ..entry.clone()
        };
        assert!(entry
            .check_compatibility()
            .unwrap_err()
            .to_string()
            .contains("auth"));
        let entry = CatalogVersionEntry {
            auth: HttpConnectorAuth::None {},
            capabilities: vec!["http".into(), "websocket".into()],
            ..entry
        };
        assert!(entry
            .check_compatibility()
            .unwrap_err()
            .to_string()
            .contains("capabilities"));
    }

    #[tokio::test]
    async fn corrupted_local_copies_fail_closed_without_origin_requests() {
        let home = tempfile::tempdir().unwrap();
        let (origin, counter) = serve_catalog(billing_index(), billing_files()).await;
        install_billing_v1(home.path(), &origin).await;
        // Corrupt one stored byte.
        let schema_path = package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .join("openapi.yaml");
        let mut bytes = std::fs::read(&schema_path).unwrap();
        bytes[10] ^= 0x01;
        std::fs::write(&schema_path, bytes).unwrap();
        let error = load_package(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("corrupted"), "unexpected error: {message}");
        assert!(message.contains("no catalog fallback"));
        // Loading a package is a pure local read: the origin server stayed
        // idle even though it is up.
        let requests_after_install = counter.load(Ordering::SeqCst);
        load_package(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .unwrap_err();
        assert_eq!(counter.load(Ordering::SeqCst), requests_after_install);
    }

    #[tokio::test]
    async fn extra_undeclared_files_fail_the_file_set_check() {
        let home = tempfile::tempdir().unwrap();
        let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
        install_billing_v1(home.path(), &origin).await;
        let dir = package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        );
        std::fs::write(dir.join("stray.txt"), b"undeclared").unwrap();
        let error = load_package(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("file set"));
    }

    #[tokio::test]
    async fn package_documents_and_operations_load_offline() {
        let home = tempfile::tempdir().unwrap();
        let (origin, counter) = serve_catalog(billing_index(), billing_files()).await;
        install_billing_v1(home.path(), &origin).await;
        let requests_before = counter.load(Ordering::SeqCst);
        let (package, document, operations) = inspect_installed(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .await
        .unwrap();
        assert_eq!(package.lock.version, "1.0.0");
        assert_eq!(document["info"]["title"], "Billing API");
        assert_eq!(operations.keys().collect::<Vec<_>>(), vec!["listInvoices"]);
        // Zero origin requests for the offline load.
        assert_eq!(counter.load(Ordering::SeqCst), requests_before);
    }

    #[tokio::test]
    async fn switch_diff_covers_target_auth_operations_and_bindings() {
        let home = tempfile::tempdir().unwrap();
        let (origin, _counter) = serve_catalog(billing_index(), billing_files()).await;
        install_billing_v1(home.path(), &origin).await;
        let http = catalog_http_client().unwrap();
        let index = fetch_catalog_index(&http, &origin).await.unwrap();
        let (connector, entry, _) = index.version("billing", Some("2.0.0")).unwrap();
        let staged = stage_version(
            &http,
            home.path(),
            &origin,
            ConnectorPackageSource::Official,
            connector,
            entry,
        )
        .await
        .unwrap();
        let target = package_dir(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "2.0.0",
        );
        assert_eq!(staged.staging.path().parent(), target.parent());
        assert_eq!(list_installed(home.path()).unwrap().len(), 1);
        let (_current, _document, current_ops) = inspect_installed(
            home.path(),
            ConnectorPackageSource::Official,
            "billing",
            "1.0.0",
        )
        .await
        .unwrap();
        let bindings = vec![ConnectorBindingConfigFile {
            agent_id: "agent-1".into(),
            connector_id: "billing".into(),
            tools: vec!["*".into()],
            events: vec![],
        }];
        let diff = compute_switch_diff(
            "billing",
            &staged.lock,
            &staged.operations,
            &staged.lock,
            &staged.operations,
            &bindings,
        );
        // Self-diff: nothing added, nothing removed.
        assert!(diff.operations_added.is_empty());
        // Real diff against v1:
        let current_lock = {
            let (package, _, _) = inspect_installed(
                home.path(),
                ConnectorPackageSource::Official,
                "billing",
                "1.0.0",
            )
            .await
            .unwrap();
            package.lock
        };
        let diff = compute_switch_diff(
            "billing",
            &current_lock,
            &current_ops,
            &staged.lock,
            &staged.operations,
            &bindings,
        );
        assert_eq!(
            diff.target_change.unwrap().to,
            "https://api.billing-v2.example.com"
        );
        assert!(diff.auth_change.is_none());
        assert_eq!(diff.operations_added.len(), 1);
        assert_eq!(diff.operations_added[0].method, "POST");
        assert_eq!(diff.operations_added[0].path, "/invoices");
        assert_eq!(
            diff.newly_covered_operations,
            vec!["createInvoice".to_owned()]
        );
        assert_eq!(diff.bindings.len(), 1);
        assert!(diff.bindings[0].wildcard);
    }
}
