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
use anyhow::{anyhow, bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use holon_config::{
    http_auth_templates, openapi_package_templates, validate_http_material,
    ConnectorBindingConfigFile, ConnectorPackageMcpTransport, ConnectorPackageProtocol,
    ConnectorPackageSource, CredentialKind, CredentialProfileFile, HttpConnectorAuth,
    HttpCredentialBinding,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

/// Built-in catalog origin: the docs website published from this repository.
pub const DEFAULT_CATALOG_ORIGIN: &str = "https://holon.run";
/// Built-in official category vocabulary and default official-id fallback map.
/// Shared with the website build from the single source of truth in
/// `connectors/categories.json`.
const EMBEDDED_OFFICIAL_CATEGORIES_JSON: &str =
    include_str!("../../../../connectors/categories.json");
const MAX_CATEGORIES: usize = 3;
const MAX_CATEGORY_LEN: usize = 32;

#[derive(Debug, Clone, Deserialize)]
struct OfficialCategoryFile {
    schema: u32,
    categories: Vec<OfficialCategoryDefinition>,
    defaults: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
struct OfficialCategoryDefinition {
    slug: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

fn official_category_registry() -> &'static OfficialCategoryFile {
    static REGISTRY: OnceLock<OfficialCategoryFile> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let parsed: OfficialCategoryFile = serde_json::from_str(EMBEDDED_OFFICIAL_CATEGORIES_JSON)
            .expect("embedded connectors/categories.json must be valid JSON");
        assert_eq!(
            parsed.schema, 1,
            "embedded connectors/categories.json schema must be 1"
        );
        let mut known_slugs = BTreeSet::new();
        for entry in &parsed.categories {
            validate_category_slug(&entry.slug)
                .expect("embedded connectors/categories.json slug must be valid");
            assert!(
                known_slugs.insert(entry.slug.as_str()),
                "embedded connectors/categories.json must not contain duplicate slugs"
            );
            let _ = &entry.labels;
        }
        for (id, categories) in &parsed.defaults {
            assert!(
                !categories.is_empty() && categories.len() <= MAX_CATEGORIES,
                "embedded default categories for {id} must contain 1..={MAX_CATEGORIES} slugs"
            );
            let mut seen = BTreeSet::new();
            for slug in categories {
                validate_category_slug(slug).expect("embedded default category slug must be valid");
                assert!(
                    known_slugs.contains(slug.as_str()),
                    "embedded default category {slug} for {id} must be registered"
                );
                assert!(
                    seen.insert(slug.as_str()),
                    "embedded default categories for {id} must be distinct"
                );
            }
        }
        parsed
    })
}

/// Validate a single connector category slug: 1..=32 ASCII characters matching
/// `^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$`. Consumers accept any syntactically valid
/// slug (including future terms not yet in `connectors/categories.json`).
pub fn validate_category_slug(slug: &str) -> Result<()> {
    if slug.is_empty() || slug.len() > MAX_CATEGORY_LEN || !slug.is_ascii() {
        bail!(
            "invalid category slug '{slug}': expected 1-{MAX_CATEGORY_LEN} ASCII characters \
             matching ^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$"
        );
    }
    let bytes = slug.as_bytes();
    if !bytes[0].is_ascii_lowercase() || bytes[bytes.len() - 1] == b'-' {
        bail!(
            "invalid category slug '{slug}': expected 1-{MAX_CATEGORY_LEN} ASCII characters \
             matching ^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$"
        );
    }
    let mut prev_hyphen = false;
    for &byte in &bytes[1..] {
        if byte == b'-' {
            if prev_hyphen {
                bail!(
                    "invalid category slug '{slug}': expected 1-{MAX_CATEGORY_LEN} ASCII characters \
                     matching ^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$"
                );
            }
            prev_hyphen = true;
        } else if byte.is_ascii_lowercase() || byte.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            bail!(
                "invalid category slug '{slug}': expected 1-{MAX_CATEGORY_LEN} ASCII characters \
                 matching ^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$"
            );
        }
    }
    Ok(())
}

fn validate_json_categories(value: &Value, context: &str) -> Result<Vec<String>> {
    let Some(items) = value.as_array() else {
        bail!("{context} categories must be a non-empty array of 1 to {MAX_CATEGORIES} distinct slugs");
    };
    if items.is_empty() || items.len() > MAX_CATEGORIES {
        bail!("{context} categories must contain 1 to {MAX_CATEGORIES} distinct slugs");
    }
    let mut result = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for item in items {
        let Some(slug) = item.as_str() else {
            bail!("{context} categories items must be strings (no null or implicit conversion)");
        };
        validate_category_slug(slug)
            .with_context(|| format!("{context} contains invalid category slug"))?;
        if !seen.insert(slug.to_owned()) {
            bail!("{context} categories contains duplicate slug '{slug}'");
        }
        result.push(slug.to_owned());
    }
    Ok(result)
}

fn validate_yaml_categories(value: &serde_yaml::Value, context: &str) -> Result<Vec<String>> {
    let Some(items) = value.as_sequence() else {
        bail!("{context} categories must be a non-empty array of 1 to {MAX_CATEGORIES} distinct slugs");
    };
    if items.is_empty() || items.len() > MAX_CATEGORIES {
        bail!("{context} categories must contain 1 to {MAX_CATEGORIES} distinct slugs");
    }
    let mut result = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for item in items {
        let Some(slug) = item.as_str() else {
            bail!("{context} categories items must be strings (no null or implicit conversion)");
        };
        validate_category_slug(slug)
            .with_context(|| format!("{context} contains invalid category slug"))?;
        if !seen.insert(slug.to_owned()) {
            bail!("{context} categories contains duplicate slug '{slug}'");
        }
        result.push(slug.to_owned());
    }
    Ok(result)
}

/// True only for the built-in official catalog origin (`https://holon.run`).
/// Default official-id category fallbacks are restricted strictly to this origin
/// so third-party origins with colliding connector ids are never labeled.
pub fn is_official_catalog_origin(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin.trim()) else {
        return false;
    };
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("holon.run"))
        && matches!(url.port(), None | Some(443))
        && matches!(url.path(), "" | "/")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Default display categories for a checked-in official connector id when its
/// manifest does not declare explicit `categories`. Display-only; never written
/// back to public index, package files, locks, or raw caches.
pub fn official_default_categories(connector_id: &str) -> Vec<String> {
    official_category_registry()
        .defaults
        .get(connector_id)
        .cloned()
        .unwrap_or_default()
}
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
/// Cap for one catalog-level connector icon. Icons are optional presentation
/// metadata fetched only when the control UI requests them.
pub const MAX_CATALOG_ICON_BYTES: u64 = 64 * 1024;
const CATALOG_ICON_SIZE: u32 = 128;

/// Capabilities required by OpenAPI 3 HTTP packages.
pub const OPENAPI3_CAPABILITIES: [&str; 2] = ["http", "openapi3"];
/// Capabilities required by MCP stdio packages (both required).
pub const MCP_CAPABILITIES: [&str; 2] = ["mcp", "mcp-stdio"];
/// Capabilities required by Remote MCP Streamable HTTP packages (both required).
pub const MCP_STREAMABLE_HTTP_CAPABILITIES: [&str; 2] = ["mcp", "mcp-streamable-http"];
/// Capabilities required by GraphQL packages (both required).
pub const GRAPHQL_CAPABILITIES: [&str; 2] = ["http", "graphql"];
/// Capabilities required by JSON-RPC packages (both required).
pub const JSONRPC_CAPABILITIES: [&str; 2] = ["http", "jsonrpc"];
/// Capabilities this client build can execute (compatibility check input).
pub const CLIENT_CAPABILITIES: [&str; 7] = [
    "http",
    "openapi3",
    "mcp",
    "mcp-stdio",
    "mcp-streamable-http",
    "graphql",
    "jsonrpc",
];

/// Explicit operator-facing warning displayed before launch approval for MCP
/// stdio package instances.
pub const MCP_PACKAGE_EXECUTION_WARNING: &str =
    "Approving launch runs the declared local command directly without a shell; depending on \
     the command, it may access the network and execute local code.";

/// Error returned whenever an incompatible legacy MCP definition using
/// `plugin.id`/`plugin.version` is encountered in the catalog, manifest, or
/// local package store. Holon never guesses commands, rewrites definitions, or
/// carries over prior launch approvals.
pub const LEGACY_MCP_FORMAT_REINSTALL_MESSAGE: &str =
    "legacy MCP package definition using 'plugin' is incompatible with the command/args \
     contract; uninstall and reinstall an updated package version (Holon never guesses \
     commands, rewrites definitions, or carries over prior launch approvals)";

/// Keys forbidden anywhere in catalog manifests or index entries because
/// definitions are auditable templates and never carry shell wrappers,
/// arbitrary environment maps, or download/install directives.
/// `command` and `args` are allowed only at the top level of `mcp` entries;
/// `env` is allowed only inside `config[]` and `credentials[]` items of `mcp`
/// entries; `path` is allowed only inside `files[]` and `operations[]`.
const FORBIDDEN_MANIFEST_KEYS: &[&str] = &[
    "command",
    "cmd",
    "script",
    "shell",
    "exec",
    "executable",
    "binary",
    "args",
    "argv",
    "env",
    "environment",
    "url",
    "download",
    "downloadUrl",
    "install",
    "installer",
    "npm",
    "npx",
    "package",
    "image",
    "container",
    "pull",
    "path",
];

const SHELL_COMMANDS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "csh",
    "tcsh",
    "fish",
    "cmd",
    "cmd.exe",
    "powershell",
    "powershell.exe",
    "pwsh",
    "pwsh.exe",
];

const FORBIDDEN_ENV_VARS: &[&str] = &[
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "NODE_OPTIONS",
    "NODE_PATH",
    "NODE_EXTRA_CA_CERTS",
    "NODE_TLS_REJECT_UNAUTHORIZED",
    "NODE_USE_ENV_PROXY",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "PERL5OPT",
    "PERL5LIB",
    "RUBYOPT",
    "RUBYLIB",
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
    "IFS",
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TMP",
    "TEMP",
    "PWD",
    "OLDPWD",
    "HOLON_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

const RESERVED_FIELD_NAMES: &[&str] = &[
    "secret",
    "material",
    "token",
    "username",
    "password",
    "access_token",
    "refresh_token",
];

fn default_true() -> bool {
    true
}

/// Allowed typed configuration field kinds for MCP stdio packages.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpConfigFieldType {
    String,
    Integer,
    Boolean,
    Enum,
}

/// One typed configuration field declared by an MCP stdio package.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConfigFieldSpec {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: McpConfigFieldType,
    /// Declared child-process environment variable that receives this field's value.
    pub env: String,
    /// Whether this configuration field must have a value (explicit or default)
    /// before launch approval and execution.
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// One credential slot declared by an MCP stdio package (names, requiredness,
/// and child-process env targets only; values stay in the host credential store).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpCredentialSlotSpec {
    pub name: String,
    pub sensitive: bool,
    /// Declared child-process environment variable that receives this secret value.
    pub env: String,
    /// Whether this credential slot must be populated before launch approval and
    /// execution (defaults to `true`).
    #[serde(default = "default_true")]
    pub required: bool,
}

/// MCP feature areas an MCP stdio package may request.
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum McpPermission {
    Tools,
    Resources,
    Prompts,
}

impl McpPermission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Resources => "resources",
            Self::Prompts => "prompts",
        }
    }
}

/// Protocol-specific declarative metadata for an `mcp` + `stdio` package.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpPackageSpec {
    pub transport: String,
    /// Literal executable name or path launched directly without a shell.
    pub command: String,
    /// Literal argv elements passed verbatim without shell parsing or interpolation.
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config: Vec<McpConfigFieldSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<McpCredentialSlotSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<McpPermission>,
}

/// Protocol-specific declarative metadata for a Remote MCP (`mcp` +
/// `streamable_http`) package. Carries no local command, args, config, or
/// credential slots.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteMcpPackageSpec {
    pub transport: String,
    pub permissions: Vec<McpPermission>,
}

/// Catalog entry skipped during forward-compatible index consumption because
/// its protocol or MCP transport is newer than this client build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedCatalogEntry {
    pub id: String,
    pub protocol: String,
    pub transport: Option<String>,
}

/// Resolved launch parameters for an approved MCP stdio package instance,
/// ready to feed directly into the shared standard stdio launch chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMcpStdioLaunch {
    pub command: String,
    pub args: Vec<String>,
    pub env_overrides: HashMap<String, String>,
}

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
// Catalog index (schema v1, protocol-branched single array since stage 5)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawOpenApiVersionEntry {
    version: String,
    base_url: Value,
    auth: HttpConnectorAuth,
    requires: Value,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    files: Vec<RawIndexFile>,
    #[serde(default)]
    operations: Vec<RawIndexOperation>,
    #[serde(default)]
    source_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawMcpVersionEntry {
    version: String,
    transport: String,
    command: String,
    args: Vec<String>,
    requires: Value,
    #[serde(default)]
    config: Vec<McpConfigFieldSpec>,
    #[serde(default)]
    credentials: Vec<McpCredentialSlotSpec>,
    #[serde(default)]
    permissions: Vec<McpPermission>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    files: Vec<RawIndexFile>,
    #[serde(default)]
    source_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRemoteMcpVersionEntry {
    version: String,
    transport: String,
    base_url: Value,
    auth: HttpConnectorAuth,
    permissions: Vec<McpPermission>,
    requires: Value,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    files: Vec<RawIndexFile>,
    #[serde(default)]
    source_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawGraphqlVersionEntry {
    version: String,
    base_url: Value,
    auth: HttpConnectorAuth,
    requires: Value,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    files: Vec<RawIndexFile>,
    #[serde(default)]
    source_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawJsonrpcVersionEntry {
    version: String,
    base_url: Value,
    api_schema: Value,
    auth: HttpConnectorAuth,
    requires: Value,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    files: Vec<RawIndexFile>,
    #[serde(default)]
    methods: Vec<String>,
    #[serde(default)]
    source_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIndexFile {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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
    /// Connectors skipped during index consumption because their `protocol` or
    /// consistent MCP `transport` is unknown to this client build.
    pub skipped_unsupported: BTreeMap<String, UnsupportedCatalogEntry>,
}

/// One catalog connector with its version entries.
#[derive(Debug, Clone)]
pub struct CatalogConnectorEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub protocol: String,
    /// Canonical catalog-relative PNG path (`icons/<id>.png`) for an optional
    /// service logo. Official indexes omit the optional `icon` field for
    /// compatibility, so the canonical convention is always resolved here.
    /// Never written to package locks or install state.
    pub icon_path: Option<String>,
    /// Effective display categories: explicit index categories take precedence;
    /// otherwise official-source default mapping by id; empty if uncategorized
    /// or non-official source. Display-only and never written to locks.
    pub categories: Vec<String>,
    pub versions: Vec<CatalogVersionEntry>,
}

/// One validated version entry from the index.
#[derive(Debug, Clone)]
pub struct CatalogVersionEntry {
    pub version: String,
    pub protocol: String,
    pub base_url: String,
    pub api_schema: Option<String>,
    pub auth: Option<HttpConnectorAuth>,
    pub capabilities: Vec<String>,
    pub files: Vec<CatalogFileEntry>,
    pub operations: Vec<CatalogOperationSummary>,
    pub methods: Vec<String>,
    pub mcp: Option<McpPackageSpec>,
    pub remote_mcp: Option<RemoteMcpPackageSpec>,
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
    /// Find one connector by id. Explicitly rejects connectors that were
    /// skipped as unsupported by this client build.
    pub fn connector(&self, id: &str) -> Result<&CatalogConnectorEntry> {
        if let Some(entry) = self.connectors.get(id) {
            return Ok(entry);
        }
        if let Some(unsupported) = self.skipped_unsupported.get(id) {
            match unsupported.transport.as_deref() {
                Some(transport) => bail!(
                    "connector '{id}' uses unsupported MCP transport '{transport}'; \
                     upgrade Holon to use this connector package"
                ),
                None => bail!(
                    "connector '{id}' uses unsupported protocol '{}'; \
                     upgrade Holon to use this connector package",
                    unsupported.protocol
                ),
            }
        }
        bail!("connector '{id}' is not in the catalog index")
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
        HttpConnectorAuth::OAuth {} => "oauth",
        HttpConnectorAuth::Basic {} => "basic",
        HttpConnectorAuth::Headers { .. } => "headers",
    }
}

impl CatalogVersionEntry {
    pub fn auth_type(&self) -> &'static str {
        self.auth.as_ref().map(auth_type).unwrap_or("")
    }

    pub fn mcp_transport(&self) -> Option<&str> {
        self.mcp
            .as_ref()
            .map(|spec| spec.transport.as_str())
            .or_else(|| self.remote_mcp.as_ref().map(|spec| spec.transport.as_str()))
    }

    /// Client compatibility check: unknown protocol, auth, capability, or
    /// invalid branch spec is rejected with zero subprocesses, never
    /// silently skipped.
    pub fn check_compatibility(&self) -> Result<()> {
        validate_branch_capabilities(&self.protocol, self.mcp_transport(), &self.capabilities)?;
        match self.protocol.as_str() {
            "openapi3" => {
                ensure!(
                    self.mcp.is_none() && self.remote_mcp.is_none(),
                    "openapi3 package must not declare mcp metadata"
                );
                validate_package_target(&self.base_url)?;
                let auth = self
                    .auth
                    .as_ref()
                    .ok_or_else(|| anyhow!("openapi3 package is missing auth declaration"))?;
                ensure!(
                    !matches!(auth, HttpConnectorAuth::OAuth {}),
                    "openapi3 packages do not support oauth auth"
                );
                http_auth_templates(auth).context("invalid package auth declaration")?;
                Ok(())
            }
            "mcp" => match (&self.mcp, &self.remote_mcp) {
                (Some(mcp), None) => {
                    ensure!(
                        self.base_url.is_empty()
                            && self.auth.is_none()
                            && self.api_schema.is_none(),
                        "mcp stdio package must not declare baseUrl, auth, or apiSchema"
                    );
                    validate_mcp_spec_shape(mcp)?;
                    Ok(())
                }
                (None, Some(remote)) => {
                    ensure!(
                        self.api_schema.is_none()
                            && self.operations.is_empty()
                            && self.methods.is_empty(),
                        "remote mcp package must not declare apiSchema, operations, or methods"
                    );
                    validate_remote_mcp_spec_shape(remote)?;
                    validate_package_target(&self.base_url)?;
                    let auth = self
                        .auth
                        .as_ref()
                        .ok_or_else(|| anyhow!("remote mcp package is missing auth declaration"))?;
                    validate_simple_http_auth(auth)?;
                    Ok(())
                }
                _ => bail!(
                    "mcp package must declare exactly one of stdio or streamable_http metadata"
                ),
            },
            "graphql" => {
                ensure!(
                    self.mcp.is_none()
                        && self.remote_mcp.is_none()
                        && self.api_schema.is_none()
                        && self.operations.is_empty()
                        && self.methods.is_empty(),
                    "graphql package must not declare apiSchema, operations, methods, or mcp metadata"
                );
                validate_package_target(&self.base_url)?;
                let auth = self
                    .auth
                    .as_ref()
                    .ok_or_else(|| anyhow!("graphql package is missing auth declaration"))?;
                validate_simple_http_auth(auth)?;
                Ok(())
            }
            "jsonrpc" => {
                ensure!(
                    self.mcp.is_none() && self.remote_mcp.is_none() && self.operations.is_empty(),
                    "jsonrpc package must not declare openapi operations or mcp metadata"
                );
                validate_package_target(&self.base_url)?;
                let auth = self
                    .auth
                    .as_ref()
                    .ok_or_else(|| anyhow!("jsonrpc package is missing auth declaration"))?;
                validate_simple_http_auth(auth)?;
                let schema_file = self
                    .api_schema
                    .as_deref()
                    .ok_or_else(|| anyhow!("jsonrpc package is missing apiSchema declaration"))?;
                validate_jsonrpc_api_schema_path(schema_file)?;
                validate_jsonrpc_methods(&self.methods)?;
                Ok(())
            }
            other => bail!(
                "connector package requires unsupported protocol '{other}' \
                 (this client supports openapi3, mcp, graphql, and jsonrpc)"
            ),
        }
    }
}

fn validate_simple_http_auth(auth: &HttpConnectorAuth) -> Result<()> {
    match auth {
        HttpConnectorAuth::None {} | HttpConnectorAuth::Bearer {} | HttpConnectorAuth::OAuth {} => {
            Ok(())
        }
        _ => bail!(
            "this connector protocol supports only 'none', 'bearer', or 'oauth' authentication"
        ),
    }
}

pub fn validate_remote_mcp_spec_shape(spec: &RemoteMcpPackageSpec) -> Result<()> {
    ensure!(
        spec.transport == "streamable_http",
        "unsupported Remote MCP transport '{}' (expected 'streamable_http')",
        spec.transport
    );
    ensure!(
        spec.permissions == [McpPermission::Tools],
        "Remote MCP packages must declare permissions: [tools] exactly"
    );
    Ok(())
}

fn validate_jsonrpc_api_schema_path(schema: &str) -> Result<()> {
    ensure!(!schema.is_empty(), "jsonrpc apiSchema must not be empty");
    for segment in schema.split('/') {
        validate_path_segment(segment)?;
    }
    ensure!(
        !schema.eq_ignore_ascii_case("connector.yaml")
            && !schema.eq_ignore_ascii_case(PACKAGE_LOCK_FILE),
        "apiSchema must not reference the manifest or lock file"
    );
    ensure!(
        schema.ends_with(".json"),
        "jsonrpc apiSchema must be a self-contained OpenRPC .json file"
    );
    Ok(())
}

fn validate_jsonrpc_methods(methods: &[String]) -> Result<()> {
    ensure!(
        !methods.is_empty(),
        "jsonrpc package must declare at least one valid OpenRPC method"
    );
    let mut seen = BTreeSet::new();
    for name in methods {
        ensure!(
            !name.is_empty() && !name.chars().any(|c| c.is_control() || c.is_whitespace()),
            "invalid OpenRPC method name '{name}'"
        );
        ensure!(
            seen.insert(name.as_str()),
            "duplicate OpenRPC method name '{name}'"
        );
    }
    Ok(())
}

fn is_valid_discriminator(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let bytes = value.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        || !(bytes[bytes.len() - 1].is_ascii_lowercase() || bytes[bytes.len() - 1].is_ascii_digit())
    {
        return false;
    }
    let mut prev_sep = false;
    for &b in bytes {
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_sep = false;
        } else if matches!(b, b'_' | b'-') {
            if prev_sep {
                return false;
            }
            prev_sep = true;
        } else {
            return false;
        }
    }
    true
}

fn validate_identifier_name(name: &str, subject: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !RESERVED_FIELD_NAMES.contains(&name);
    ensure!(valid, "invalid or reserved {subject} name '{name}'");
    Ok(())
}

fn validate_branch_capabilities(
    protocol: &str,
    mcp_transport: Option<&str>,
    capabilities: &[String],
) -> Result<()> {
    ensure!(
        !capabilities.is_empty(),
        "package declares no required capabilities"
    );
    let mut seen = BTreeSet::new();
    let check_exact = |allowed: &[&str], label: &str| -> Result<()> {
        let allowed_set: BTreeSet<&str> = allowed.iter().copied().collect();
        let mut local = BTreeSet::new();
        for capability in capabilities {
            ensure!(
                local.insert(capability.as_str()),
                "duplicate required capability '{capability}'"
            );
            if !allowed_set.contains(capability.as_str()) {
                bail!(
                    "capability '{capability}' is not allowed for {label} packages \
                     (allowed: {allowed:?})"
                );
            }
        }
        ensure!(
            local == allowed_set,
            "{label} packages must require exactly the capabilities {allowed:?}"
        );
        Ok(())
    };
    match (protocol, mcp_transport) {
        ("openapi3", _) => {
            let allowed: BTreeSet<&str> = OPENAPI3_CAPABILITIES.iter().copied().collect();
            for capability in capabilities {
                ensure!(
                    seen.insert(capability.as_str()),
                    "duplicate required capability '{capability}'"
                );
                if !allowed.contains(capability.as_str()) {
                    bail!(
                        "capability '{capability}' is not allowed for openapi3 packages \
                         (allowed: {OPENAPI3_CAPABILITIES:?})"
                    );
                }
            }
            Ok(())
        }
        ("mcp", Some("stdio")) => check_exact(&MCP_CAPABILITIES, "mcp/stdio"),
        ("mcp", Some("streamable_http")) => {
            check_exact(&MCP_STREAMABLE_HTTP_CAPABILITIES, "mcp/streamable_http")
        }
        ("mcp", other) => bail!(
            "unsupported MCP transport {:?} (expected 'stdio' or 'streamable_http')",
            other
        ),
        ("graphql", _) => check_exact(&GRAPHQL_CAPABILITIES, "graphql"),
        ("jsonrpc", _) => check_exact(&JSONRPC_CAPABILITIES, "jsonrpc"),
        (other, _) => bail!(
            "connector package requires unsupported protocol '{other}' \
             (this client supports openapi3, mcp, graphql, and jsonrpc)"
        ),
    }
}

fn command_basename(command: &str) -> String {
    let leaf = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(command)
        .to_ascii_lowercase();
    leaf.strip_suffix(".cmd")
        .or_else(|| leaf.strip_suffix(".bat"))
        .or_else(|| leaf.strip_suffix(".exe"))
        .unwrap_or(&leaf)
        .to_owned()
}

fn is_valid_pinned_npm_spec(spec: &str) -> bool {
    let Some((name, version)) = spec.rsplit_once('@') else {
        return false;
    };
    if name.is_empty() || ConnectorPackageSource::validate_package_version(version).is_err() {
        return false;
    }
    if let Some(rest) = name.strip_prefix('@') {
        let Some((scope, pkg)) = rest.split_once('/') else {
            return false;
        };
        let valid_part = |part: &str| {
            !part.is_empty()
                && part.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
                })
        };
        valid_part(scope) && valid_part(pkg)
    } else {
        name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
    }
}

fn is_valid_pinned_py_spec(spec: &str) -> bool {
    let Some((name, version)) = spec.split_once("==") else {
        return false;
    };
    !name.is_empty()
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && ConnectorPackageSource::validate_package_version(version).is_ok()
}

fn validate_package_runner_args(command: &str, args: &[String]) -> Result<()> {
    let runner = command_basename(command);
    match runner.as_str() {
        "npx" | "bunx" | "pnpx" => {
            let mut specs: Vec<&str> = Vec::new();
            let mut idx = 0;
            while idx < args.len() {
                let arg = args[idx].as_str();
                if arg == "--" {
                    break;
                }
                if matches!(arg, "-c" | "--call") {
                    bail!("{runner} shell execution flag '{arg}' is not allowed");
                }
                if matches!(arg, "-p" | "--package") {
                    let Some(spec) = args.get(idx + 1) else {
                        bail!("{runner} flag '{arg}' requires an exact pinned package spec");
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
                if arg.starts_with('-') {
                    idx += 1;
                    continue;
                }
                if specs.is_empty() {
                    specs.push(arg);
                }
                break;
            }
            ensure!(
                !specs.is_empty(),
                "{runner} must specify an exact pinned package version (name@MAJOR.MINOR.PATCH)"
            );
            for spec in specs {
                ensure!(
                    is_valid_pinned_npm_spec(spec),
                    "{runner} package '{spec}' must pin an exact three-part version \
                     (name@MAJOR.MINOR.PATCH; floating tags and ranges are not allowed)"
                );
            }
        }
        "npm" | "pnpm" | "yarn" => {
            if let Some((sub, rest)) = args.split_first() {
                if (runner == "npm" && sub == "exec")
                    || ((runner == "pnpm" || runner == "yarn") && sub == "dlx")
                {
                    validate_package_runner_args("npx", rest)?;
                }
            }
        }
        "uvx" | "pipx" => {
            let tail = if runner == "pipx" && args.first().map(String::as_str) == Some("run") {
                &args[1..]
            } else {
                args
            };
            let mut specs: Vec<&str> = Vec::new();
            let mut idx = 0;
            while idx < tail.len() {
                let arg = tail[idx].as_str();
                if arg == "--" {
                    break;
                }
                if matches!(arg, "--from" | "--spec") {
                    let Some(spec) = tail.get(idx + 1) else {
                        bail!("{runner} flag '{arg}' requires an exact pinned package spec");
                    };
                    specs.push(spec.as_str());
                    idx += 2;
                    continue;
                }
                if let Some(spec) = arg
                    .strip_prefix("--from=")
                    .or_else(|| arg.strip_prefix("--spec="))
                {
                    specs.push(spec);
                    idx += 1;
                    continue;
                }
                if arg.starts_with('-') {
                    idx += 1;
                    continue;
                }
                if specs.is_empty() {
                    specs.push(arg);
                }
                break;
            }
            ensure!(
                !specs.is_empty(),
                "{runner} must specify an exact pinned package version (name==MAJOR.MINOR.PATCH)"
            );
            for spec in specs {
                ensure!(
                    is_valid_pinned_py_spec(spec),
                    "{runner} package '{spec}' must pin an exact three-part version \
                     (name==MAJOR.MINOR.PATCH; floating specs are not allowed)"
                );
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn validate_mcp_command_and_args(command: &str, args: &[String]) -> Result<()> {
    ensure!(
        !command.trim().is_empty(),
        "MCP stdio command must not be empty"
    );
    ensure!(
        command == command.trim(),
        "MCP stdio command must not have leading or trailing whitespace"
    );
    ensure!(
        !command.chars().any(char::is_control),
        "MCP stdio command must not contain control characters"
    );
    ensure!(
        !command.contains("{{") && !command.contains("}}"),
        "MCP stdio command must be a literal string without template placeholders"
    );
    let raw_leaf = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(command)
        .to_ascii_lowercase();
    let base = command_basename(command);
    ensure!(
        !SHELL_COMMANDS.contains(&raw_leaf.as_str()) && !SHELL_COMMANDS.contains(&base.as_str()),
        "MCP stdio command '{command}' must not invoke a shell interpreter"
    );
    for (index, arg) in args.iter().enumerate() {
        ensure!(
            !arg.chars().any(char::is_control),
            "MCP stdio args[{index}] must not contain control characters"
        );
        ensure!(
            !arg.contains("{{") && !arg.contains("}}"),
            "MCP stdio args[{index}] must be a literal string without template placeholders"
        );
    }
    validate_package_runner_args(command, args)?;
    Ok(())
}

fn validate_env_var_name(env: &str, subject: &str, seen_env: &mut BTreeSet<String>) -> Result<()> {
    let valid = !env.is_empty()
        && env.len() <= 128
        && env.as_bytes()[0].is_ascii_alphabetic()
        && env
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    ensure!(valid, "invalid {subject} env target '{env}'");
    let upper = env.to_ascii_uppercase();
    ensure!(
        !FORBIDDEN_ENV_VARS.contains(&upper.as_str()),
        "{subject} env target '{env}' is reserved and cannot be overwritten"
    );
    ensure!(
        seen_env.insert(upper),
        "duplicate env target '{env}' across MCP config and credential declarations"
    );
    Ok(())
}

pub fn validate_mcp_spec_shape(spec: &McpPackageSpec) -> Result<()> {
    ensure!(
        spec.transport == "stdio",
        "unsupported MCP transport '{}' (expected 'stdio')",
        spec.transport
    );
    validate_mcp_command_and_args(&spec.command, &spec.args)?;
    let mut seen_config = BTreeSet::new();
    let mut seen_env = BTreeSet::new();
    for field in &spec.config {
        validate_identifier_name(&field.name, "MCP config field")?;
        ensure!(
            seen_config.insert(field.name.as_str()),
            "duplicate MCP config field '{}'",
            field.name
        );
        validate_env_var_name(
            &field.env,
            &format!("MCP config field '{}'", field.name),
            &mut seen_env,
        )?;
        match field.field_type {
            McpConfigFieldType::Enum => {
                ensure!(
                    !field.values.is_empty(),
                    "enum config field '{}' must declare non-empty values",
                    field.name
                );
                let mut seen_values = BTreeSet::new();
                for value in &field.values {
                    ensure!(
                        !value.trim().is_empty() && !value.chars().any(char::is_control),
                        "enum config field '{}' contains an invalid value",
                        field.name
                    );
                    ensure!(
                        seen_values.insert(value.as_str()),
                        "enum config field '{}' contains duplicate value '{value}'",
                        field.name
                    );
                }
            }
            _ => {
                ensure!(
                    field.values.is_empty(),
                    "config field '{}' must declare values only for enum type",
                    field.name
                );
            }
        }
        if let Some(default) = &field.default {
            ensure!(
                !default.trim().is_empty() && !default.chars().any(char::is_control),
                "config field '{}' has an invalid default value",
                field.name
            );
            match field.field_type {
                McpConfigFieldType::Boolean => ensure!(
                    matches!(default.as_str(), "true" | "false"),
                    "boolean config field '{}' default must be true or false",
                    field.name
                ),
                McpConfigFieldType::Integer => {
                    default.parse::<i64>().map_err(|_| {
                        anyhow!(
                            "integer config field '{}' default must be an integer",
                            field.name
                        )
                    })?;
                }
                McpConfigFieldType::Enum => ensure!(
                    field.values.iter().any(|value| value == default),
                    "enum config field '{}' default must be one of its values",
                    field.name
                ),
                McpConfigFieldType::String => {}
            }
        }
    }
    let mut seen_creds = BTreeSet::new();
    for slot in &spec.credentials {
        validate_identifier_name(&slot.name, "MCP credential slot")?;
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
        validate_env_var_name(
            &slot.env,
            &format!("MCP credential slot '{}'", slot.name),
            &mut seen_env,
        )?;
    }
    let mut seen_perms = BTreeSet::new();
    for permission in &spec.permissions {
        ensure!(
            seen_perms.insert(*permission),
            "duplicate MCP permission '{}'",
            permission.as_str()
        );
    }
    Ok(())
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

fn validate_and_map_mcp_config(
    spec: &McpPackageSpec,
    values: &BTreeMap<String, String>,
    require_complete: bool,
) -> Result<Vec<(String, String)>> {
    let declared: BTreeMap<&str, &McpConfigFieldSpec> = spec
        .config
        .iter()
        .map(|field| (field.name.as_str(), field))
        .collect();
    for key in values.keys() {
        if !declared.contains_key(key.as_str()) {
            bail!("config key '{key}' is not declared by the MCP package definition");
        }
    }
    let mut mapped = Vec::new();
    for field in &spec.config {
        let effective = values
            .get(&field.name)
            .map(String::as_str)
            .or(field.default.as_deref());
        let Some(raw) = effective else {
            if require_complete && field.required {
                bail!("missing required MCP config field '{}'", field.name);
            }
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
            }
        }
        mapped.push((field.env.clone(), raw.to_owned()));
    }
    Ok(mapped)
}

fn validate_and_map_mcp_credentials(
    spec: &McpPackageSpec,
    profile: Option<&CredentialProfileFile>,
    require_complete: bool,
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
        let secret = profile.and_then(|profile| extract_slot_secret(spec, profile, &slot.name));
        match secret {
            Some(value) => {
                ensure!(
                    !value.is_empty() && !value.chars().any(char::is_control),
                    "credential slot '{}' contains an invalid secret value",
                    slot.name
                );
                mapped.push((slot.env.clone(), value));
            }
            None if require_complete && slot.required => {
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

/// Validate MCP package spec, typed config, and credential profile without
/// launching any subprocess or returning raw secret values.
///
/// Pass `require_complete = false` during staged instance configuration so
/// operators can save partial config before attaching credentials; pass
/// `require_complete = true` before launch approval and before execution.
pub fn validate_mcp_package_config_and_credentials(
    spec: &McpPackageSpec,
    config_values: &BTreeMap<String, String>,
    profile: Option<&CredentialProfileFile>,
    require_complete: bool,
) -> Result<()> {
    validate_mcp_spec_shape(spec)?;
    validate_and_map_mcp_config(spec, config_values, require_complete)?;
    validate_and_map_mcp_credentials(spec, profile, require_complete)?;
    Ok(())
}

/// Resolve an approved MCP stdio package definition into literal `command`,
/// literal `args`, and declared-only child environment overrides for the shared
/// standard stdio launch path.
pub fn resolve_mcp_package_launch(
    spec: &McpPackageSpec,
    config_values: &BTreeMap<String, String>,
    profile: Option<&CredentialProfileFile>,
) -> Result<ResolvedMcpStdioLaunch> {
    validate_mcp_spec_shape(spec)?;
    let config_env = validate_and_map_mcp_config(spec, config_values, true)?;
    let cred_env = validate_and_map_mcp_credentials(spec, profile, true)?;
    let mut env_overrides = HashMap::with_capacity(config_env.len() + cred_env.len());
    for (key, value) in config_env {
        env_overrides.insert(key, value);
    }
    for (key, value) in cred_env {
        if env_overrides
            .keys()
            .any(|existing| existing.eq_ignore_ascii_case(&key))
        {
            bail!("MCP package declares conflicting config and credential env target '{key}'");
        }
        env_overrides.insert(key, value);
    }
    Ok(ResolvedMcpStdioLaunch {
        command: spec.command.clone(),
        args: spec.args.clone(),
        env_overrides,
    })
}

/// Return true if an MCP package declares at least one required credential slot.
pub fn mcp_spec_requires_credential_profile(spec: &McpPackageSpec) -> bool {
    spec.credentials.iter().any(|slot| slot.required)
}

/// Return true if two MCP specs have different credential slot declarations
/// (names, env targets, or requiredness).
pub fn mcp_credential_mapping_changed(current: &McpPackageSpec, target: &McpPackageSpec) -> bool {
    current.credentials != target.credentials
}

fn reject_forbidden_json_keys(value: &Value, context_label: &str, is_mcp: bool) -> Result<()> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if is_mcp
                    && matches!(context_label, "catalog version" | "manifest")
                    && key == "plugin"
                {
                    bail!("{LEGACY_MCP_FORMAT_REINSTALL_MESSAGE}");
                }
                if FORBIDDEN_MANIFEST_KEYS.contains(&key.as_str()) {
                    // `path` is legal inside `files[]` and `operations[]`.
                    if key == "path" && matches!(context_label, "file" | "operation") {
                        continue;
                    }
                    // `command` and `args` are legal at the top level of MCP entries.
                    if is_mcp
                        && matches!(context_label, "catalog version" | "manifest")
                        && matches!(key.as_str(), "command" | "args")
                    {
                        continue;
                    }
                    // `env` is legal inside MCP `config[]` and `credentials[]` items only.
                    if is_mcp && matches!(context_label, "config" | "credentials") && key == "env" {
                        continue;
                    }
                    bail!(
                        "{context_label} must not declare command, script, argument, environment, \
                         or download field '{key}'"
                    );
                }
                let child_label = match key.as_str() {
                    "files" => "file",
                    "operations" => "operation",
                    other => other,
                };
                reject_forbidden_json_keys(child, child_label, is_mcp)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                reject_forbidden_json_keys(item, context_label, is_mcp)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_required_capabilities(
    requires: &Value,
    connector_id: &str,
    version: &str,
) -> Result<Vec<String>> {
    let Some(obj) = requires.as_object() else {
        bail!("catalog entry {connector_id}/{version} requires must be an object");
    };
    if obj.keys().any(|key| key != "capabilities") {
        bail!("catalog entry {connector_id}/{version} requires supports only 'capabilities'");
    }
    let Some(items) = obj.get("capabilities").and_then(Value::as_array) else {
        bail!("catalog entry {connector_id}/{version} declares no required capabilities");
    };
    let mut capabilities = Vec::with_capacity(items.len());
    for item in items {
        let Some(cap) = item.as_str().filter(|s| !s.is_empty()) else {
            bail!("catalog entry {connector_id}/{version} contains an invalid capability");
        };
        capabilities.push(cap.to_owned());
    }
    if capabilities.is_empty() {
        bail!("catalog entry {connector_id}/{version} declares no required capabilities");
    }
    Ok(capabilities)
}

fn validate_index_files(
    connector_id: &str,
    version: &str,
    raw_files: Vec<RawIndexFile>,
) -> Result<Vec<CatalogFileEntry>> {
    if raw_files.is_empty() {
        bail!("catalog entry {connector_id}/{version} lists no files");
    }
    if raw_files.len() > MAX_PACKAGE_FILES {
        bail!(
            "catalog entry {connector_id}/{version} lists too many files (max {MAX_PACKAGE_FILES})"
        );
    }
    let prefix = format!("{connector_id}/{version}/");
    let mut total_bytes = 0u64;
    let mut files = Vec::with_capacity(raw_files.len());
    for file in raw_files {
        if !file.path.starts_with(&prefix)
            || file.path.len() == prefix.len()
            || file.path.contains('\\')
            || file.sha256.len() != 64
            || !file.sha256.chars().all(|c| c.is_ascii_hexdigit())
            || file.bytes == 0
            || file.bytes > MAX_PACKAGE_FILE_BYTES
        {
            bail!(
                "catalog entry {connector_id}/{version} has an invalid file record '{}'",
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
            "catalog entry {connector_id}/{version} is too large ({total_bytes} bytes, max {MAX_PACKAGE_TOTAL_BYTES})"
        );
    }
    Ok(files)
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

/// Parse and validate a fetched index document against the single-array
/// protocol-branched v1 contract, with forward-compatible skipping of unknown
/// `protocol` entries and consistent-but-unknown MCP `transport` entries.
pub fn parse_catalog_index(origin: &str, bytes: &[u8]) -> Result<CatalogIndex> {
    let root: Value =
        serde_json::from_slice(bytes).map_err(|_| anyhow!("invalid catalog index JSON"))?;
    let Some(root_obj) = root.as_object() else {
        bail!("catalog index must be a JSON object");
    };
    if root_obj.contains_key("mcp") {
        bail!(
            "catalog index must not carry a top-level 'mcp' array; use the single \
             protocol-branched 'connectors' array"
        );
    }
    for key in root_obj.keys() {
        if !matches!(
            key.as_str(),
            "schema" | "basePath" | "source" | "connectors"
        ) {
            bail!("catalog index contains unknown top-level field '{key}'");
        }
    }
    let schema = root_obj.get("schema").unwrap_or(&Value::Null);
    if schema.as_i64() != Some(1) {
        bail!("catalog index schema {schema} is unsupported (expected 1)");
    }
    let base_path = root_obj.get("basePath").unwrap_or(&Value::Null);
    if base_path.as_str() != Some(CATALOG_BASE_PATH) {
        bail!("catalog index basePath {base_path} is unsupported (expected {CATALOG_BASE_PATH})");
    }
    let Some(raw_connectors) = root_obj.get("connectors").and_then(Value::as_array) else {
        bail!("catalog index must contain a non-empty 'connectors' array");
    };
    if raw_connectors.is_empty() {
        bail!("catalog index 'connectors' array must not be empty");
    }

    let source_is_official_repo = root_obj
        .get("source")
        .and_then(Value::as_object)
        .and_then(|source| source.get("repo"))
        .and_then(Value::as_str)
        .is_none_or(|repo| repo == "holon-run/holon");
    let allow_official_fallback = is_official_catalog_origin(origin) && source_is_official_repo;

    let mut seen_ids = BTreeSet::new();
    let mut connectors = BTreeMap::new();
    let mut skipped_unsupported = BTreeMap::new();
    for raw_connector in raw_connectors {
        let Some(conn_obj) = raw_connector.as_object() else {
            bail!("catalog connector entry must be a JSON object");
        };
        for key in conn_obj.keys() {
            if !matches!(
                key.as_str(),
                "id" | "name" | "summary" | "categories" | "icon" | "protocol" | "versions"
            ) {
                if FORBIDDEN_MANIFEST_KEYS.contains(&key.as_str()) {
                    bail!(
                        "catalog connector entry must not declare command, script, argument, \
                         environment, or download field '{key}'"
                    );
                }
                bail!("catalog connector entry contains unknown field '{key}'");
            }
        }
        let id = validate_index_string(conn_obj.get("id").unwrap_or(&Value::Null), "id")?;
        ConnectorPackageSource::validate_package_id(&id)?;
        if !seen_ids.insert(id.clone()) {
            bail!("catalog index contains duplicate connector id '{id}'");
        }
        let name = validate_index_string(conn_obj.get("name").unwrap_or(&Value::Null), "name")?;
        let summary =
            validate_index_string(conn_obj.get("summary").unwrap_or(&Value::Null), "summary")?;
        let expected_icon = format!("icons/{id}.png");
        let icon_path = match conn_obj.get("icon") {
            Some(raw_icon) => {
                let path = validate_index_string(raw_icon, "icon")?;
                ensure!(
                    path == expected_icon,
                    "catalog connector '{id}' icon must be '{expected_icon}'"
                );
                Some(path)
            }
            None => Some(expected_icon),
        };
        let explicit_categories = match conn_obj.get("categories") {
            Some(raw_categories) => Some(validate_json_categories(
                raw_categories,
                &format!("catalog connector '{id}'"),
            )?),
            None => None,
        };
        let protocol =
            validate_index_string(conn_obj.get("protocol").unwrap_or(&Value::Null), "protocol")?;
        if !is_valid_discriminator(&protocol) {
            bail!("catalog connector '{id}' declares invalid protocol '{protocol}'");
        }
        let Some(raw_versions) = conn_obj.get("versions").and_then(Value::as_array) else {
            bail!("catalog connector '{id}' has no versions");
        };
        if raw_versions.is_empty() {
            bail!("catalog connector '{id}' has no versions");
        }

        // Validate common version structure and discriminator consistency
        // before dispatching, including for skipped unknown branches.
        let mut seen_versions = BTreeSet::new();
        let mut mcp_transport: Option<String> = None;
        for raw_version in raw_versions {
            let Some(ver_obj) = raw_version.as_object() else {
                bail!("catalog connector '{id}' version entry must be a JSON object");
            };
            if let Some(version_protocol) = ver_obj.get("protocol") {
                bail!(
                    "catalog connector '{id}' version entry must not declare its own protocol \
                     ({version_protocol}); protocol is fixed per connector id"
                );
            }
            if ver_obj.contains_key("categories") {
                bail!(
                    "catalog connector '{id}' version entry must not declare 'categories'; \
                     categories belong on the connector entry only"
                );
            }
            let version =
                validate_index_string(ver_obj.get("version").unwrap_or(&Value::Null), "version")?;
            ConnectorPackageSource::validate_package_version(&version)?;
            if !seen_versions.insert(version) {
                bail!("catalog connector '{id}' lists duplicate version");
            }
            if protocol == "mcp" {
                let transport = validate_index_string(
                    ver_obj.get("transport").unwrap_or(&Value::Null),
                    "transport",
                )?;
                if !is_valid_discriminator(&transport) {
                    bail!("catalog connector '{id}' declares invalid MCP transport '{transport}'");
                }
                match &mcp_transport {
                    None => mcp_transport = Some(transport),
                    Some(existing) if existing != &transport => {
                        bail!(
                            "catalog MCP connector '{id}' switches transport across versions \
                             ('{existing}' -> '{transport}'); an MCP id must keep one transport"
                        );
                    }
                    Some(_) => {}
                }
            }
        }

        // Forward-compatible skipping: unknown protocol or consistent-but-unknown
        // MCP transport is isolated without decoding version-specific fields.
        if !matches!(
            protocol.as_str(),
            "openapi3" | "mcp" | "graphql" | "jsonrpc"
        ) {
            skipped_unsupported.insert(
                id.clone(),
                UnsupportedCatalogEntry {
                    id,
                    protocol,
                    transport: None,
                },
            );
            continue;
        }
        if protocol == "mcp" {
            let transport = mcp_transport.as_deref().unwrap_or_default();
            if !matches!(transport, "stdio" | "streamable_http") {
                skipped_unsupported.insert(
                    id.clone(),
                    UnsupportedCatalogEntry {
                        id,
                        protocol,
                        transport: Some(transport.to_owned()),
                    },
                );
                continue;
            }
        }

        let mut versions = Vec::with_capacity(raw_versions.len());
        for raw_version in raw_versions {
            let is_mcp_stdio = protocol == "mcp" && mcp_transport.as_deref() == Some("stdio");
            reject_forbidden_json_keys(raw_version, "catalog version", is_mcp_stdio)?;

            let parsed_version = match (protocol.as_str(), mcp_transport.as_deref()) {
                ("openapi3", _) => {
                    let entry: RawOpenApiVersionEntry = serde_json::from_value(raw_version.clone())
                        .map_err(|_| {
                            anyhow!(
                                "invalid openapi3 catalog entry or unsupported auth declaration"
                            )
                        })?;
                    let _ = (&entry.description, &entry.source_path);
                    ConnectorPackageSource::validate_package_version(&entry.version)?;
                    let base_url = validate_index_string(&entry.base_url, "baseUrl")?;
                    validate_package_target(&base_url)?;
                    http_auth_templates(&entry.auth).context("invalid catalog auth declaration")?;
                    let capabilities =
                        parse_required_capabilities(&entry.requires, &id, &entry.version)?;
                    validate_branch_capabilities("openapi3", None, &capabilities)?;
                    let files = validate_index_files(&id, &entry.version, entry.files)?;
                    CatalogVersionEntry {
                        version: entry.version,
                        protocol: protocol.clone(),
                        base_url,
                        api_schema: None,
                        auth: Some(entry.auth),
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
                        methods: Vec::new(),
                        mcp: None,
                        remote_mcp: None,
                    }
                }
                ("mcp", Some("stdio")) => {
                    let entry: RawMcpVersionEntry = serde_json::from_value(raw_version.clone())
                        .map_err(|error| anyhow!("invalid mcp stdio catalog entry: {error}"))?;
                    let _ = (&entry.description, &entry.source_path);
                    ConnectorPackageSource::validate_package_version(&entry.version)?;
                    let capabilities =
                        parse_required_capabilities(&entry.requires, &id, &entry.version)?;
                    validate_branch_capabilities("mcp", Some("stdio"), &capabilities)?;
                    let spec = McpPackageSpec {
                        transport: entry.transport,
                        command: entry.command,
                        args: entry.args,
                        config: entry.config,
                        credentials: entry.credentials,
                        permissions: entry.permissions,
                    };
                    validate_mcp_spec_shape(&spec)?;
                    let files = validate_index_files(&id, &entry.version, entry.files)?;
                    CatalogVersionEntry {
                        version: entry.version,
                        protocol: protocol.clone(),
                        base_url: String::new(),
                        api_schema: None,
                        auth: None,
                        capabilities,
                        files,
                        operations: Vec::new(),
                        methods: Vec::new(),
                        mcp: Some(spec),
                        remote_mcp: None,
                    }
                }
                ("mcp", Some("streamable_http")) => {
                    let entry: RawRemoteMcpVersionEntry =
                        serde_json::from_value(raw_version.clone()).map_err(|error| {
                            anyhow!("invalid remote mcp catalog entry: {error}")
                        })?;
                    let _ = (&entry.description, &entry.source_path);
                    ConnectorPackageSource::validate_package_version(&entry.version)?;
                    let base_url = validate_index_string(&entry.base_url, "baseUrl")?;
                    validate_package_target(&base_url)?;
                    validate_simple_http_auth(&entry.auth)?;
                    let capabilities =
                        parse_required_capabilities(&entry.requires, &id, &entry.version)?;
                    validate_branch_capabilities("mcp", Some("streamable_http"), &capabilities)?;
                    let spec = RemoteMcpPackageSpec {
                        transport: entry.transport,
                        permissions: entry.permissions,
                    };
                    validate_remote_mcp_spec_shape(&spec)?;
                    let files = validate_index_files(&id, &entry.version, entry.files)?;
                    CatalogVersionEntry {
                        version: entry.version,
                        protocol: protocol.clone(),
                        base_url,
                        api_schema: None,
                        auth: Some(entry.auth),
                        capabilities,
                        files,
                        operations: Vec::new(),
                        methods: Vec::new(),
                        mcp: None,
                        remote_mcp: Some(spec),
                    }
                }
                ("graphql", _) => {
                    let entry: RawGraphqlVersionEntry = serde_json::from_value(raw_version.clone())
                        .map_err(|error| anyhow!("invalid graphql catalog entry: {error}"))?;
                    let _ = (&entry.description, &entry.source_path);
                    ConnectorPackageSource::validate_package_version(&entry.version)?;
                    let base_url = validate_index_string(&entry.base_url, "baseUrl")?;
                    validate_package_target(&base_url)?;
                    validate_simple_http_auth(&entry.auth)?;
                    let capabilities =
                        parse_required_capabilities(&entry.requires, &id, &entry.version)?;
                    validate_branch_capabilities("graphql", None, &capabilities)?;
                    let files = validate_index_files(&id, &entry.version, entry.files)?;
                    CatalogVersionEntry {
                        version: entry.version,
                        protocol: protocol.clone(),
                        base_url,
                        api_schema: None,
                        auth: Some(entry.auth),
                        capabilities,
                        files,
                        operations: Vec::new(),
                        methods: Vec::new(),
                        mcp: None,
                        remote_mcp: None,
                    }
                }
                ("jsonrpc", _) => {
                    let entry: RawJsonrpcVersionEntry = serde_json::from_value(raw_version.clone())
                        .map_err(|error| anyhow!("invalid jsonrpc catalog entry: {error}"))?;
                    let _ = (&entry.description, &entry.source_path);
                    ConnectorPackageSource::validate_package_version(&entry.version)?;
                    let base_url = validate_index_string(&entry.base_url, "baseUrl")?;
                    validate_package_target(&base_url)?;
                    let api_schema = validate_index_string(&entry.api_schema, "apiSchema")?;
                    validate_jsonrpc_api_schema_path(&api_schema)?;
                    validate_simple_http_auth(&entry.auth)?;
                    validate_jsonrpc_methods(&entry.methods)?;
                    let capabilities =
                        parse_required_capabilities(&entry.requires, &id, &entry.version)?;
                    validate_branch_capabilities("jsonrpc", None, &capabilities)?;
                    let files = validate_index_files(&id, &entry.version, entry.files)?;
                    let expected_file = format!("{id}/{}/{api_schema}", entry.version);
                    ensure!(
                        files.iter().any(|f| f.path == expected_file),
                        "jsonrpc catalog entry {id}/{} apiSchema '{api_schema}' is not listed in files",
                        entry.version
                    );
                    CatalogVersionEntry {
                        version: entry.version,
                        protocol: protocol.clone(),
                        base_url,
                        api_schema: Some(api_schema),
                        auth: Some(entry.auth),
                        capabilities,
                        files,
                        operations: Vec::new(),
                        methods: entry.methods,
                        mcp: None,
                        remote_mcp: None,
                    }
                }
                _ => unreachable!("protocol and transport checked above"),
            };
            versions.push(parsed_version);
        }
        versions.sort_by(|a, b| compare_versions(&a.version, &b.version));
        let categories = match explicit_categories {
            Some(explicit) => explicit,
            None if allow_official_fallback => official_default_categories(&id),
            None => Vec::new(),
        };
        connectors.insert(
            id.clone(),
            CatalogConnectorEntry {
                id,
                name,
                summary,
                protocol,
                icon_path,
                categories,
                versions,
            },
        );
    }
    Ok(CatalogIndex {
        origin: origin.to_owned(),
        connectors,
        skipped_unsupported,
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

/// Fetch one catalog-level connector icon as PNG bytes from the catalog origin.
///
/// The URL is derived from the validated `icon` field (`icons/<id>.png`) under
/// the fixed catalog base path; callers cannot supply an arbitrary URL. The
/// response is capped and shape-checked so malformed assets fall back to the
/// protocol icon in UI clients.
pub async fn fetch_catalog_icon(
    http: &reqwest::Client,
    origin: &str,
    connector_id: &str,
    icon_path: &str,
) -> Result<Option<Vec<u8>>> {
    ConnectorPackageSource::validate_package_id(connector_id)?;
    let expected = format!("icons/{connector_id}.png");
    ensure!(
        icon_path == expected,
        "catalog connector '{connector_id}' icon path must be '{expected}'"
    );
    let url = format!("{origin}{CATALOG_BASE_PATH}{icon_path}");
    let response = http
        .get(&url)
        .send()
        .await
        .with_context(|| format!("catalog icon {url} is unreachable"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        bail!("catalog icon fetch failed: {url} returned HTTP {status}");
    }
    if let Some(declared) = response.content_length() {
        ensure!(
            declared <= MAX_CATALOG_ICON_BYTES,
            "catalog icon {url} declares {declared} bytes, over the {MAX_CATALOG_ICON_BYTES} byte cap"
        );
    }
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("catalog icon {url} read failed"))?
    {
        ensure!(
            bytes.len() as u64 + chunk.len() as u64 <= MAX_CATALOG_ICON_BYTES,
            "catalog icon {url} exceeds the {MAX_CATALOG_ICON_BYTES} byte cap"
        );
        bytes.extend_from_slice(&chunk);
    }
    validate_catalog_icon_bytes(&bytes)
        .with_context(|| format!("catalog icon {url} is invalid"))?;
    Ok(Some(bytes))
}

/// Validate that catalog icon bytes are a 128x128 PNG.
pub fn validate_catalog_icon_bytes(bytes: &[u8]) -> Result<()> {
    ensure!(
        (bytes.len() as u64) <= MAX_CATALOG_ICON_BYTES,
        "catalog icon exceeds {MAX_CATALOG_ICON_BYTES} bytes"
    );
    ensure!(
        bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR",
        "catalog icon must be a PNG image"
    );
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    ensure!(
        width == CATALOG_ICON_SIZE && height == CATALOG_ICON_SIZE,
        "catalog icon must be {CATALOG_ICON_SIZE}x{CATALOG_ICON_SIZE} (got {width}x{height})"
    );
    Ok(())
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
    #[serde(default)]
    pub base_url: String,
    /// Relative path of the verified local schema file (required for `jsonrpc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_schema: Option<String>,
    #[serde(default)]
    pub auth_type: String,
    /// Original v1 locks only carried the type for anonymous and bearer packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<HttpConnectorAuth>,
    /// Protocol-specific declarative metadata for `protocol: mcp` + `stdio` packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpPackageSpec>,
    /// Protocol-specific declarative metadata for `protocol: mcp` + `streamable_http` packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_mcp: Option<RemoteMcpPackageSpec>,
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
    pub fn is_mcp(&self) -> bool {
        self.protocol == "mcp"
    }

    pub fn is_mcp_stdio(&self) -> bool {
        self.protocol == "mcp" && self.mcp.is_some() && self.remote_mcp.is_none()
    }

    pub fn is_remote_mcp(&self) -> bool {
        self.protocol == "mcp" && self.remote_mcp.is_some() && self.mcp.is_none()
    }

    pub fn is_openapi(&self) -> bool {
        self.protocol == "openapi3"
    }

    pub fn is_graphql(&self) -> bool {
        self.protocol == "graphql"
    }

    pub fn is_jsonrpc(&self) -> bool {
        self.protocol == "jsonrpc"
    }

    pub fn uses_dynamic_tools(&self) -> bool {
        self.is_mcp() || self.is_graphql()
    }

    pub fn package_protocol(&self) -> Result<ConnectorPackageProtocol> {
        ConnectorPackageProtocol::parse(&self.protocol).ok_or_else(|| {
            anyhow!(
                "package {}/{} declares unsupported protocol '{}'",
                self.id,
                self.version,
                self.protocol
            )
        })
    }

    pub fn mcp_transport(&self) -> Option<ConnectorPackageMcpTransport> {
        if self.is_mcp_stdio() {
            Some(ConnectorPackageMcpTransport::Stdio)
        } else if self.is_remote_mcp() {
            Some(ConnectorPackageMcpTransport::StreamableHttp)
        } else {
            None
        }
    }

    pub fn mcp_transport_str(&self) -> Option<&str> {
        self.mcp
            .as_ref()
            .map(|spec| spec.transport.as_str())
            .or_else(|| self.remote_mcp.as_ref().map(|spec| spec.transport.as_str()))
    }

    pub fn mcp_spec(&self) -> Result<&McpPackageSpec> {
        ensure!(
            self.is_mcp_stdio(),
            "package {}/{} is not an MCP stdio package",
            self.id,
            self.version
        );
        self.mcp.as_ref().ok_or_else(|| {
            anyhow!(
                "MCP stdio package lock {}/{} is missing its mcp declaration",
                self.id,
                self.version
            )
        })
    }

    pub fn remote_mcp_spec(&self) -> Result<&RemoteMcpPackageSpec> {
        ensure!(
            self.is_remote_mcp(),
            "package {}/{} is not a Remote MCP package",
            self.id,
            self.version
        );
        self.remote_mcp.as_ref().ok_or_else(|| {
            anyhow!(
                "Remote MCP package lock {}/{} is missing its remote_mcp declaration",
                self.id,
                self.version
            )
        })
    }

    fn declaration(&self) -> Result<&HttpConnectorAuth> {
        if self.is_mcp_stdio() {
            bail!("HTTP auth declaration is not valid for MCP stdio packages");
        }
        let auth = match (&self.auth, self.auth_type.as_str()) {
            (None, "none") if self.is_openapi() => &HttpConnectorAuth::None {},
            (None, "bearer") if self.is_openapi() => &HttpConnectorAuth::Bearer {},
            (Some(auth), kind) if auth_type(auth) == kind => auth,
            _ => bail!("missing or inconsistent package auth declaration"),
        };
        if self.is_openapi() {
            openapi_package_templates(auth)?;
        } else {
            validate_simple_http_auth(auth)?;
        }
        Ok(auth)
    }

    /// Metadata for a local consent prompt; never a grant to read credentials.
    pub fn credential_binding(&self) -> Result<HttpCredentialBinding> {
        ensure!(
            !self.is_mcp_stdio(),
            "HTTP credential binding is not valid for MCP stdio packages"
        );
        Ok(HttpCredentialBinding {
            target: self.base_url.clone(),
            auth: self.declaration()?.clone(),
        })
    }

    /// Validate the actual profile against the verified declaration. None means
    /// no reference, not a missing entry in the credential store.
    pub fn validate_credential(&self, profile: Option<&CredentialProfileFile>) -> Result<()> {
        if self.is_mcp_stdio() {
            let spec = self.mcp_spec()?;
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
                    bail!("MCP package declares no credential slots and cannot attach a credential profile");
                }
            }
            return Ok(());
        }
        let auth = self.declaration()?;
        if self.is_remote_mcp() {
            if let Some(profile) = profile {
                ensure!(
                    profile.http_binding.is_none() && profile.headers.is_empty(),
                    "Remote MCP package cannot reuse a credential profile bound to an HTTP target"
                );
            }
        }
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
                    && profile.oauth.is_none() =>
            {
                Ok(())
            }
            ("bearer", _) => bail!(
                "package requires a bearer token profile without other credentials or mappings"
            ),
            ("oauth", Some(profile))
                if profile.kind == CredentialKind::OAuth
                    && profile.oauth.is_some()
                    && profile
                        .oauth
                        .as_ref()
                        .and_then(|oauth| oauth.access_token.as_deref())
                        .is_some_and(|token| !token.trim().is_empty()) =>
            {
                Ok(())
            }
            ("oauth", _) => bail!("package requires a host-managed OAuth credential profile"),
            ("basic" | "headers", Some(profile))
                if self.is_openapi() && profile.kind == CredentialKind::ApiKey =>
            {
                // Legacy profiles also store canonical templates. Reject arbitrary
                // extra headers, but never send the stored mapping to a package.
                if !profile.headers.is_empty() {
                    let binding = profile
                        .http_binding
                        .as_ref()
                        .context("unexpected extra headers")?;
                    ensure!(
                        profile.headers == http_auth_templates(&binding.auth)?,
                        "conflicting stored HTTP headers"
                    );
                }
                validate_http_material(profile, &index_auth(auth))
            }
            _ => bail!("package requires a compatible HTTP api_key profile"),
        }
    }

    pub(super) fn http_header_templates(&self) -> Result<BTreeMap<String, String>> {
        openapi_package_templates(self.declaration()?)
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

/// Optional OAuth 2.0 Device Code fallback metadata declared by an official
/// Remote MCP (`mcp` + `streamable_http`) `auth: oauth` manifest.
///
/// Verified against `connector.yaml`'s SHA-256 lock on every package load and
/// never persisted in `index.json` so older clients remain compatible.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteMcpOAuthDeviceCodeConfig {
    pub issuer: String,
    pub device_authorization_endpoint: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum RemoteMcpManifestAuth {
    None {},
    Bearer {},
    OAuth {
        #[serde(default, rename = "deviceCode")]
        device_code: Option<RemoteMcpOAuthDeviceCodeConfig>,
    },
}

impl RemoteMcpManifestAuth {
    fn as_simple_auth(&self) -> HttpConnectorAuth {
        match self {
            Self::None {} => HttpConnectorAuth::None {},
            Self::Bearer {} => HttpConnectorAuth::Bearer {},
            Self::OAuth { .. } => HttpConnectorAuth::OAuth {},
        }
    }

    fn device_code(&self) -> Option<&RemoteMcpOAuthDeviceCodeConfig> {
        match self {
            Self::OAuth { device_code } => device_code.as_ref(),
            Self::None {} | Self::Bearer {} => None,
        }
    }
}

fn validate_remote_mcp_device_code(config: &RemoteMcpOAuthDeviceCodeConfig) -> Result<()> {
    crate::mcp::oauth::validate_package_device_code_url(
        &config.issuer,
        "package auth.deviceCode.issuer",
    )?;
    crate::mcp::oauth::validate_package_device_code_url(
        &config.device_authorization_endpoint,
        "package auth.deviceCode.deviceAuthorizationEndpoint",
    )?;
    Ok(())
}

/// An installed package verified against its local lock.
#[derive(Debug, Clone)]
pub struct VerifiedPackage {
    pub dir: PathBuf,
    pub lock: PackageLock,
    /// Verified `auth.deviceCode` fallback metadata from `connector.yaml`,
    /// populated only for official Remote MCP OAuth packages.
    pub oauth_device_code: Option<RemoteMcpOAuthDeviceCodeConfig>,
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

/// Public projection of the closed declaration, never the credential store.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct PackageHttpAuth {
    pub target: String,
    pub auth_type: String,
    pub headers: Vec<PackageHttpHeader>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct PackageHttpHeader {
    pub name: String,
    pub template: String,
}

impl PackageHttpAuth {
    pub fn from_declaration(target: &str, auth: &HttpConnectorAuth) -> Option<Self> {
        openapi_package_templates(auth).ok()?;
        let headers = match auth {
            HttpConnectorAuth::None {} => vec![],
            HttpConnectorAuth::Basic {}
            | HttpConnectorAuth::Bearer {}
            | HttpConnectorAuth::OAuth {} => vec![PackageHttpHeader {
                name: "Authorization".into(),
                template: if matches!(auth, HttpConnectorAuth::Basic {}) {
                    "Basic base64({{username}}:{{password}})"
                } else {
                    "Bearer {{token}}"
                }
                .into(),
            }],
            HttpConnectorAuth::Headers { headers, .. } => headers
                .iter()
                .map(|h| PackageHttpHeader {
                    name: h.name.clone(),
                    template: h.template.clone(),
                })
                .collect(),
        };
        Some(Self {
            target: target.to_owned(),
            auth_type: auth_type(auth).to_owned(),
            headers,
        })
    }
}

impl PackageLock {
    pub fn http_auth(&self) -> Option<PackageHttpAuth> {
        PackageHttpAuth::from_declaration(&self.base_url, self.declaration().ok()?)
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_schema: Option<String>,
    pub auth_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_auth: Option<PackageHttpAuth>,
    pub capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpPackageSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_mcp: Option<RemoteMcpPackageSpec>,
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
        api_schema: entry.api_schema.clone(),
        auth_type: entry.auth_type().to_owned(),
        auth: entry.auth.clone(),
        mcp: entry.mcp.clone(),
        remote_mcp: entry.remote_mcp.clone(),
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
    let raw: Value = serde_json::from_slice(&bytes).context("package lock is not valid JSON")?;
    if raw.get("protocol").and_then(Value::as_str) == Some("mcp") {
        let has_mcp = raw.get("mcp").is_some_and(|v| !v.is_null());
        let has_remote = raw.get("remote_mcp").is_some_and(|v| !v.is_null());
        if has_mcp && has_remote {
            bail!("MCP package lock cannot declare both stdio and streamable_http specs");
        }
        if let Some(mcp_obj) = raw.get("mcp").and_then(Value::as_object) {
            if mcp_obj.contains_key("plugin")
                || !mcp_obj.contains_key("command")
                || !mcp_obj.contains_key("args")
            {
                bail!("{LEGACY_MCP_FORMAT_REINSTALL_MESSAGE}");
            }
        } else if !has_remote {
            bail!("MCP package lock is missing its transport specification");
        }
    }
    let lock: PackageLock =
        serde_json::from_value(raw).context("package lock is not valid JSON")?;
    if lock.schema != 1 {
        bail!(
            "package lock schema {} is unsupported (expected 1)",
            lock.schema
        );
    }
    Ok(lock)
}

/// The v1 index describes only credential inputs. After validation, braces
/// distinguish field references from public literals unambiguously.
fn index_auth(auth: &HttpConnectorAuth) -> HttpConnectorAuth {
    let mut projected = auth.clone();
    if let HttpConnectorAuth::Headers { headers, .. } = &mut projected {
        headers.retain(|header| header.template.contains('{'));
    }
    projected
}

/// True when the local lock pins exactly the index entry's file set.
fn lock_matches_entry(lock: &PackageLock, entry: &CatalogVersionEntry) -> bool {
    let protocol_match = match lock.protocol.as_str() {
        "openapi3" => {
            lock.base_url == entry.base_url
                && lock.declaration().map(index_auth).ok().as_ref() == entry.auth.as_ref()
                && lock.mcp.is_none()
                && entry.mcp.is_none()
                && lock.remote_mcp.is_none()
                && entry.remote_mcp.is_none()
        }
        "mcp" => {
            if lock.is_mcp_stdio() {
                lock.mcp == entry.mcp
                    && lock.remote_mcp.is_none()
                    && entry.remote_mcp.is_none()
                    && lock.auth.is_none()
                    && entry.auth.is_none()
            } else if lock.is_remote_mcp() {
                lock.remote_mcp == entry.remote_mcp
                    && lock.mcp.is_none()
                    && entry.mcp.is_none()
                    && lock.base_url == entry.base_url
                    && lock.declaration().ok() == entry.auth.as_ref()
            } else {
                false
            }
        }
        "graphql" => {
            lock.base_url == entry.base_url
                && lock.declaration().ok() == entry.auth.as_ref()
                && lock.api_schema.is_none()
                && entry.api_schema.is_none()
                && lock.mcp.is_none()
                && lock.remote_mcp.is_none()
        }
        "jsonrpc" => {
            lock.base_url == entry.base_url
                && lock.api_schema == entry.api_schema
                && lock.declaration().ok() == entry.auth.as_ref()
                && lock.mcp.is_none()
                && lock.remote_mcp.is_none()
        }
        _ => false,
    };
    lock.protocol == entry.protocol
        && protocol_match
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
            if package.lock.is_openapi() {
                load_package_document(&package).await.map_err(mcp_error)?;
            } else if package.lock.is_jsonrpc() {
                load_package_openrpc_document(&package)
                    .await
                    .map_err(mcp_error)?;
            }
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

/// Best-effort read of a package's persisted `package-lock.json` without
/// hashing local files. Used only by fail-safe downgrade paths (such as
/// revoking launch approval) that must still succeed when local package files
/// are missing, corrupted, or in an incompatible legacy format.
pub fn read_lock_best_effort(
    home: &Path,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
) -> Option<PackageLock> {
    ConnectorPackageSource::validate_package_id(id).ok()?;
    ConnectorPackageSource::validate_package_version(version).ok()?;
    let dir = package_dir(home, source, id, version);
    let lock = read_lock(&dir).ok()?;
    (lock.source == source && lock.id == id && lock.version == version).then_some(lock)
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
    validate_branch_capabilities(&lock.protocol, lock.mcp_transport_str(), &lock.capabilities)
        .map_err(mcp_error)?;
    verify_lock_files(&dir, &lock).map_err(|error| mcp_error(error))?;
    let manifest = checked_manifest(&dir, &lock).map_err(mcp_error)?;
    let mut oauth_device_code = None;
    match manifest {
        CheckedManifest::OpenApi { .. } => {}
        CheckedManifest::McpStdio(spec) => {
            if lock.source != ConnectorPackageSource::Official {
                return Err(mcp_error(
                    "custom packages cannot declare executable MCP stdio definitions",
                ));
            }
            validate_mcp_spec_shape(&spec).map_err(mcp_error)?;
        }
        CheckedManifest::RemoteMcp { spec, device_code } => {
            if lock.source != ConnectorPackageSource::Official {
                return Err(mcp_error(
                    "custom packages support OpenAPI 3 definitions only",
                ));
            }
            validate_remote_mcp_spec_shape(&spec).map_err(mcp_error)?;
            oauth_device_code = device_code;
        }
        CheckedManifest::Graphql => {
            if lock.source != ConnectorPackageSource::Official {
                return Err(mcp_error(
                    "custom packages support OpenAPI 3 definitions only",
                ));
            }
        }
        CheckedManifest::Jsonrpc { .. } => {
            if lock.source != ConnectorPackageSource::Official {
                return Err(mcp_error(
                    "custom packages support OpenAPI 3 definitions only",
                ));
            }
            let verified = VerifiedPackage {
                dir: dir.clone(),
                lock: lock.clone(),
                oauth_device_code: None,
            };
            read_package_openrpc_document(&verified).map_err(mcp_error)?;
        }
    }
    Ok(VerifiedPackage {
        dir,
        lock,
        oauth_device_code,
    })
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
                        transport: lock.mcp_transport_str().map(str::to_owned),
                        base_url: lock.base_url.clone(),
                        api_schema: lock.api_schema.clone(),
                        auth_type: lock.auth_type.clone(),
                        http_auth: lock.http_auth(),
                        capabilities: lock.capabilities.clone(),
                        mcp: lock.mcp.clone(),
                        remote_mcp: lock.remote_mcp.clone(),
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
                        transport: None,
                        base_url: String::new(),
                        api_schema: None,
                        auth_type: String::new(),
                        http_auth: None,
                        capabilities: Vec::new(),
                        mcp: None,
                        remote_mcp: None,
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

#[derive(Debug, Clone)]
enum CheckedManifest {
    OpenApi {
        api_schema: String,
        auth: HttpConnectorAuth,
    },
    McpStdio(McpPackageSpec),
    RemoteMcp {
        spec: RemoteMcpPackageSpec,
        device_code: Option<RemoteMcpOAuthDeviceCodeConfig>,
    },
    Graphql,
    Jsonrpc {
        api_schema: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ManifestRequires {
    capabilities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpenApiManifest {
    format_version: u32,
    id: String,
    version: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    categories: Option<Vec<String>>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    protocol: String,
    base_url: String,
    auth: HttpConnectorAuth,
    api_schema: Option<String>,
    #[serde(default)]
    requires: Option<ManifestRequires>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct McpManifest {
    format_version: u32,
    id: String,
    version: String,
    name: String,
    summary: String,
    #[serde(default)]
    categories: Option<Vec<String>>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    protocol: String,
    transport: String,
    command: String,
    args: Vec<String>,
    #[serde(default)]
    config: Vec<McpConfigFieldSpec>,
    #[serde(default)]
    credentials: Vec<McpCredentialSlotSpec>,
    #[serde(default)]
    permissions: Vec<McpPermission>,
    requires: ManifestRequires,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoteMcpManifest {
    format_version: u32,
    id: String,
    version: String,
    name: String,
    summary: String,
    #[serde(default)]
    categories: Option<Vec<String>>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    protocol: String,
    transport: String,
    base_url: String,
    auth: RemoteMcpManifestAuth,
    permissions: Vec<McpPermission>,
    requires: ManifestRequires,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GraphqlManifest {
    format_version: u32,
    id: String,
    version: String,
    name: String,
    summary: String,
    #[serde(default)]
    categories: Option<Vec<String>>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    protocol: String,
    base_url: String,
    auth: HttpConnectorAuth,
    requires: ManifestRequires,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct JsonrpcManifest {
    format_version: u32,
    id: String,
    version: String,
    name: String,
    summary: String,
    #[serde(default)]
    categories: Option<Vec<String>>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    protocol: String,
    base_url: String,
    api_schema: String,
    auth: HttpConnectorAuth,
    requires: ManifestRequires,
}

fn reject_forbidden_manifest_yaml(value: &serde_yaml::Value, is_mcp_stdio: bool) -> Result<()> {
    let json = yaml_value_to_json(value.clone())?;
    reject_forbidden_json_keys(&json, "manifest", is_mcp_stdio)
}

fn validate_optional_manifest_categories_yaml(value: &serde_yaml::Value) -> Result<()> {
    if let Some(mapping) = value.as_mapping() {
        let key = serde_yaml::Value::String("categories".to_owned());
        if let Some(raw_categories) = mapping.get(&key) {
            validate_yaml_categories(raw_categories, "package manifest")?;
        }
    }
    Ok(())
}

/// Never derive consent from the lock's type alone, even for an old v1 lock.
fn checked_manifest(dir: &Path, lock: &PackageLock) -> Result<CheckedManifest> {
    check_manifest_against(dir, lock, false)
}

fn check_manifest_against(
    dir: &Path,
    lock: &PackageLock,
    staging_from_index: bool,
) -> Result<CheckedManifest> {
    let bytes = std::fs::read(dir.join("connector.yaml")).context("missing package manifest")?;
    let raw_yaml: serde_yaml::Value =
        serde_yaml::from_slice(&bytes).map_err(|_| anyhow!("invalid package manifest YAML"))?;
    reject_forbidden_manifest_yaml(&raw_yaml, lock.is_mcp_stdio())?;
    validate_optional_manifest_categories_yaml(&raw_yaml)?;
    match lock.protocol.as_str() {
        "openapi3" => {
            validate_package_target(&lock.base_url)?;
            let manifest: OpenApiManifest = serde_yaml::from_slice(&bytes)
                .map_err(|_| anyhow!("invalid package manifest or auth declaration"))?;
            let _ = (
                &manifest.name,
                &manifest.summary,
                &manifest.categories,
                &manifest.description,
                &manifest.icon,
            );
            openapi_package_templates(&manifest.auth)?;
            // Only initial staging sees a projection. Offline loads must match
            // the entire locked declaration, including every public value.
            let auth_matches = if staging_from_index {
                &index_auth(&manifest.auth) == lock.declaration()?
            } else {
                &manifest.auth == lock.declaration()?
            };
            if manifest.format_version != 1
                || manifest.id != lock.id
                || manifest.version != lock.version
                || manifest.protocol != "openapi3"
                || manifest.protocol != lock.protocol
                || manifest.base_url != lock.base_url
                || !auth_matches
            {
                bail!("package manifest does not match the locked identity, target or auth");
            }
            if let Some(requires) = &manifest.requires {
                validate_branch_capabilities("openapi3", None, &requires.capabilities)?;
                if requires.capabilities != lock.capabilities {
                    bail!("package manifest capabilities do not match the lock");
                }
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
            Ok(CheckedManifest::OpenApi {
                api_schema: schema,
                auth: manifest.auth,
            })
        }
        "mcp" if lock.is_mcp_stdio() => {
            let locked_spec = lock.mcp_spec()?;
            let manifest: McpManifest = serde_yaml::from_slice(&bytes)
                .map_err(|error| anyhow!("invalid MCP stdio package manifest: {error}"))?;
            let _ = (
                &manifest.name,
                &manifest.summary,
                &manifest.categories,
                &manifest.description,
                &manifest.icon,
            );
            if manifest.format_version != 1
                || manifest.id != lock.id
                || manifest.version != lock.version
                || manifest.protocol != "mcp"
                || manifest.protocol != lock.protocol
            {
                bail!("MCP package manifest does not match the locked identity or protocol");
            }
            validate_branch_capabilities("mcp", Some("stdio"), &manifest.requires.capabilities)?;
            if manifest.requires.capabilities != lock.capabilities {
                bail!("MCP package manifest capabilities do not match the lock");
            }
            let spec = McpPackageSpec {
                transport: manifest.transport,
                command: manifest.command,
                args: manifest.args,
                config: manifest.config,
                credentials: manifest.credentials,
                permissions: manifest.permissions,
            };
            validate_mcp_spec_shape(&spec)?;
            if &spec != locked_spec {
                bail!("MCP package manifest does not match the locked command, args, config, credentials, or permissions");
            }
            Ok(CheckedManifest::McpStdio(spec))
        }
        "mcp" if lock.is_remote_mcp() => {
            validate_package_target(&lock.base_url)?;
            let locked_spec = lock.remote_mcp_spec()?;
            let manifest: RemoteMcpManifest = serde_yaml::from_slice(&bytes)
                .map_err(|error| anyhow!("invalid Remote MCP package manifest: {error}"))?;
            let _ = (
                &manifest.name,
                &manifest.summary,
                &manifest.categories,
                &manifest.description,
                &manifest.icon,
            );
            let simple_auth = manifest.auth.as_simple_auth();
            if manifest.format_version != 1
                || manifest.id != lock.id
                || manifest.version != lock.version
                || manifest.protocol != "mcp"
                || manifest.protocol != lock.protocol
                || manifest.base_url != lock.base_url
                || &simple_auth != lock.declaration()?
            {
                bail!("Remote MCP package manifest does not match the locked identity, target, or auth");
            }
            validate_simple_http_auth(&simple_auth)?;
            let device_code = if let Some(device_code) = manifest.auth.device_code() {
                if lock.source != ConnectorPackageSource::Official {
                    bail!("auth.deviceCode is only allowed for official Remote MCP OAuth packages");
                }
                validate_remote_mcp_device_code(device_code)?;
                Some(device_code.clone())
            } else {
                None
            };
            validate_branch_capabilities(
                "mcp",
                Some("streamable_http"),
                &manifest.requires.capabilities,
            )?;
            if manifest.requires.capabilities != lock.capabilities {
                bail!("Remote MCP package manifest capabilities do not match the lock");
            }
            let spec = RemoteMcpPackageSpec {
                transport: manifest.transport,
                permissions: manifest.permissions,
            };
            validate_remote_mcp_spec_shape(&spec)?;
            if &spec != locked_spec {
                bail!("Remote MCP package manifest does not match the locked transport or permissions");
            }
            Ok(CheckedManifest::RemoteMcp { spec, device_code })
        }
        "graphql" => {
            validate_package_target(&lock.base_url)?;
            let manifest: GraphqlManifest = serde_yaml::from_slice(&bytes)
                .map_err(|error| anyhow!("invalid GraphQL package manifest: {error}"))?;
            let _ = (
                &manifest.name,
                &manifest.summary,
                &manifest.categories,
                &manifest.description,
                &manifest.icon,
            );
            if manifest.format_version != 1
                || manifest.id != lock.id
                || manifest.version != lock.version
                || manifest.protocol != "graphql"
                || manifest.protocol != lock.protocol
                || manifest.base_url != lock.base_url
                || &manifest.auth != lock.declaration()?
            {
                bail!(
                    "GraphQL package manifest does not match the locked identity, target, or auth"
                );
            }
            validate_simple_http_auth(&manifest.auth)?;
            validate_branch_capabilities("graphql", None, &manifest.requires.capabilities)?;
            if manifest.requires.capabilities != lock.capabilities {
                bail!("GraphQL package manifest capabilities do not match the lock");
            }
            Ok(CheckedManifest::Graphql)
        }
        "jsonrpc" => {
            validate_package_target(&lock.base_url)?;
            let manifest: JsonrpcManifest = serde_yaml::from_slice(&bytes)
                .map_err(|error| anyhow!("invalid JSON-RPC package manifest: {error}"))?;
            let _ = (
                &manifest.name,
                &manifest.summary,
                &manifest.categories,
                &manifest.description,
                &manifest.icon,
            );
            if manifest.format_version != 1
                || manifest.id != lock.id
                || manifest.version != lock.version
                || manifest.protocol != "jsonrpc"
                || manifest.protocol != lock.protocol
                || manifest.base_url != lock.base_url
                || &manifest.auth != lock.declaration()?
            {
                bail!(
                    "JSON-RPC package manifest does not match the locked identity, target, or auth"
                );
            }
            validate_simple_http_auth(&manifest.auth)?;
            validate_jsonrpc_api_schema_path(&manifest.api_schema)?;
            if lock.api_schema.as_deref() != Some(manifest.api_schema.as_str()) {
                bail!("JSON-RPC package manifest apiSchema does not match the lock");
            }
            validate_branch_capabilities("jsonrpc", None, &manifest.requires.capabilities)?;
            if manifest.requires.capabilities != lock.capabilities {
                bail!("JSON-RPC package manifest capabilities do not match the lock");
            }
            Ok(CheckedManifest::Jsonrpc {
                api_schema: manifest.api_schema,
            })
        }
        other => bail!("unsupported package protocol '{other}'"),
    }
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

/// Parse and validate a version-local OpenRPC JSON document for a `jsonrpc`
/// package. Strict UTF-8 JSON only: rejects external `$ref`, unresolved local
/// `$ref`, cross-origin `servers`, and documents without at least one valid
/// unique method.
fn parse_openrpc_schema(bytes: &[u8], relative: &str, target: &str) -> Result<Value> {
    let raw = std::str::from_utf8(bytes)
        .with_context(|| format!("package OpenRPC schema '{relative}' is not valid UTF-8"))?;
    let document: Value = serde_json::from_str(raw)
        .with_context(|| format!("package OpenRPC schema '{relative}' is not valid JSON"))?;
    ensure!(
        document.is_object(),
        "package OpenRPC schema '{relative}' must be a JSON object"
    );
    let openrpc = document
        .get("openrpc")
        .and_then(Value::as_str)
        .unwrap_or_default();
    ensure!(
        openrpc.starts_with("1."),
        "package requires an OpenRPC 1.x JSON document"
    );
    reject_external_and_unresolved_references(&document)?;
    validate_openrpc_package_servers(&document, target)?;
    let methods = document
        .get("methods")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("OpenRPC schema must declare at least one valid method"))?;
    ensure!(
        !methods.is_empty(),
        "OpenRPC schema must declare at least one valid method"
    );
    let mut seen_methods = BTreeSet::new();
    for (index, method) in methods.iter().enumerate() {
        let Some(obj) = method.as_object() else {
            bail!("OpenRPC methods[{index}] must be an object");
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            bail!("OpenRPC methods[{index}] is missing a string name");
        };
        ensure!(
            !name.is_empty() && !name.chars().any(|c| c.is_control() || c.is_whitespace()),
            "OpenRPC methods[{index}] has invalid method name '{name}'"
        );
        ensure!(
            seen_methods.insert(name),
            "duplicate OpenRPC method name '{name}'"
        );
        if let Some(params) = obj.get("params") {
            let Some(params_arr) = params.as_array() else {
                bail!("OpenRPC method '{name}' params must be an array");
            };
            for (p_idx, param) in params_arr.iter().enumerate() {
                let Some(param_obj) = param.as_object() else {
                    bail!("OpenRPC method '{name}' params[{p_idx}] must be an object");
                };
                if !param_obj.contains_key("$ref") {
                    let valid_name = param_obj
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| !n.trim().is_empty() && !n.chars().any(char::is_control));
                    ensure!(
                        valid_name,
                        "OpenRPC method '{name}' params[{p_idx}] is missing a valid name"
                    );
                }
            }
        }
    }
    Ok(document)
}

fn validate_openrpc_package_servers(document: &Value, target: &str) -> Result<()> {
    let Some(servers) = document.get("servers") else {
        return Ok(());
    };
    let endpoint = url::Url::parse(target).map_err(|_| anyhow!("invalid package target"))?;
    let servers = servers
        .as_array()
        .ok_or_else(|| anyhow!("OpenRPC servers must be an array"))?;
    for (index, server) in servers.iter().enumerate() {
        let declared = server
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("OpenRPC servers[{index}].url must be a non-empty string"))?;
        ensure!(
            !declared.contains('{') && !declared.contains('}'),
            "OpenRPC servers[{index}].url must not contain URL templates"
        );
        let resolved = match url::Url::parse(declared) {
            Ok(url) => url,
            Err(url::ParseError::RelativeUrlWithoutBase) => endpoint
                .join(declared)
                .map_err(|_| anyhow!("invalid relative OpenRPC server URL"))?,
            Err(_) => bail!("invalid OpenRPC server URL"),
        };
        ensure!(
            matches!(resolved.scheme(), "http" | "https")
                && resolved.username().is_empty()
                && resolved.password().is_none()
                && resolved.query().is_none()
                && resolved.fragment().is_none(),
            "invalid OpenRPC server URL declaration"
        );
        ensure!(
            resolved.origin() == endpoint.origin() && resolved.path() == endpoint.path(),
            "OpenRPC servers[{index}].url ({declared}) resolves to '{resolved}', which does not \
             match the confirmed package baseUrl endpoint '{endpoint}'"
        );
    }
    Ok(())
}

fn reject_external_and_unresolved_references(document: &Value) -> Result<()> {
    fn walk(root: &Value, value: &Value, location: &mut String) -> Result<()> {
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    if key == "$ref" {
                        let target = item
                            .as_str()
                            .with_context(|| format!("$ref at '{location}' is not a string"))?;
                        let Some(pointer) = target
                            .strip_prefix('#')
                            .filter(|pointer| pointer.starts_with('/'))
                        else {
                            bail!(
                                "external or invalid $ref at '{location}/$ref' ('{target}') is \
                                 rejected: packages accept self-contained in-document references only"
                            );
                        };
                        if root.pointer(pointer).is_none() {
                            bail!("unresolved local $ref at '{location}/$ref' ('{target}')");
                        }
                    } else {
                        location.push('/');
                        location.push_str(key);
                        walk(root, item, location)?;
                        let keep = location.len() - key.len() - 1;
                        location.truncate(keep);
                    }
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    let label = index.to_string();
                    location.push('/');
                    location.push_str(&label);
                    walk(root, item, location)?;
                    let keep = location.len() - label.len() - 1;
                    location.truncate(keep);
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut location = String::new();
    walk(document, document, &mut location)
}

/// Load and parse the verified local OpenRPC JSON document of a `jsonrpc`
/// package (offline; zero network requests).
pub async fn load_package_openrpc_document(package: &VerifiedPackage) -> Result<Value> {
    read_package_openrpc_document(package)
}

fn read_package_openrpc_document(package: &VerifiedPackage) -> Result<Value> {
    let CheckedManifest::Jsonrpc {
        api_schema: schema_relative,
    } = checked_manifest(&package.dir, &package.lock)?
    else {
        bail!(
            "package {}/{} is not a JSON-RPC package and has no OpenRPC document",
            package.lock.id,
            package.lock.version
        );
    };
    let path = package.schema_locator(&schema_relative)?;
    let bytes = std::fs::read(&path).with_context(|| {
        format!(
            "package {}/{} OpenRPC schema '{}' is unreadable",
            package.lock.id, package.lock.version, schema_relative
        )
    })?;
    parse_openrpc_schema(&bytes, &schema_relative, &package.lock.base_url).map_err(|error| {
        anyhow!(
            "package {}/{} OpenRPC schema '{}' is unreadable: {error}",
            package.lock.id,
            package.lock.version,
            schema_relative
        )
    })
}

/// Extract the method inventory (method name -> facts) from a validated
/// OpenRPC JSON document.
pub fn openrpc_operation_inventory(document: &Value) -> BTreeMap<String, OperationFacts> {
    let mut operations = BTreeMap::new();
    let Some(methods) = document.get("methods").and_then(Value::as_array) else {
        return operations;
    };
    for method in methods {
        let Some(obj) = method.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        operations.insert(
            name.to_owned(),
            OperationFacts {
                method: "JSON-RPC".to_owned(),
                path: name.to_owned(),
                parameters: obj.get("params").cloned().unwrap_or(Value::Null),
                request_body: obj.get("result").cloned().unwrap_or(Value::Null),
            },
        );
    }
    operations
}

/// Load and parse the OpenAPI document of a package through the UXC adapter
/// (local file locator; no network). Validates that the document's first
/// server matches the package's locked base URL.
pub async fn load_package_document(package: &VerifiedPackage) -> Result<Value> {
    read_package_document(package)
}

fn read_package_document(package: &VerifiedPackage) -> Result<Value> {
    let CheckedManifest::OpenApi {
        api_schema: schema_relative,
        ..
    } = checked_manifest(&package.dir, &package.lock)?
    else {
        bail!(
            "package {}/{} is not an OpenAPI package and has no OpenAPI document",
            package.lock.id,
            package.lock.version
        );
    };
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_http: Option<PackageHttpAuth>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_http: Option<PackageHttpAuth>,
    /// Target address change, if any (OpenAPI, GraphQL, JSON-RPC, Remote MCP).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_change: Option<TargetChange>,
    /// Full declaration change, including same-type changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_change: Option<AuthChange>,
    /// Schema or description file digest change, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_change: Option<SchemaChange>,
    /// Declared stdio command or args change, if any (MCP stdio packages).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_change: Option<CommandChange>,
    /// Requested MCP permissions change, if any (MCP packages).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions_change: Option<PermissionsChange>,
    /// Declared MCP credential slot or env mapping change, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_slots_change: Option<CredentialSlotsChange>,
    /// Declared typed MCP config schema change, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_change: Option<ConfigSchemaChange>,
    /// True when the connector discovers tools dynamically at runtime (GraphQL,
    /// Remote MCP, MCP stdio), so static operation diffs are unknown rather
    /// than unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tools_unknown: bool,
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

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq, Eq)]
pub struct SchemaChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_sha256: Option<String>,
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

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq, Eq)]
pub struct CommandChange {
    pub from_command: String,
    pub from_args: Vec<String>,
    pub to_command: String,
    pub to_args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct PermissionsChange {
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct CredentialSlotsChange {
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub mapping_changed: bool,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct ConfigSchemaChange {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, PartialEq)]
pub struct ChangedOperation {
    pub operation_id: String,
    /// Fields whose JSON value differs: `method`, `path`, `parameters`,
    /// `request_body`.
    pub fields: Vec<String>,
    /// Operation facts in the current package version.
    pub from: OperationFacts,
    /// Operation facts in the target package version.
    pub to: OperationFacts,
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
            from: current.clone(),
            to: target.clone(),
        })
    }
}

fn openapi_tool_name(facts: &OperationFacts) -> String {
    format!("{}:{}", facts.method.to_ascii_lowercase(), facts.path)
}

fn primary_descriptor_file(lock: &PackageLock) -> (Option<String>, Option<String>) {
    let candidate = if let Some(schema) = &lock.api_schema {
        Some(schema.as_str())
    } else if lock.is_openapi() {
        lock.files
            .iter()
            .filter_map(|file| lock.local_relative_path(file).ok())
            .find(|rel| {
                rel.ends_with(".yaml")
                    || rel.ends_with(".yml")
                    || (rel.ends_with(".json") && !rel.eq_ignore_ascii_case(PACKAGE_LOCK_FILE))
            })
            .filter(|rel| rel != "connector.yaml")
            .and_then(|_| None)
    } else {
        lock.description.as_deref()
    };
    if let Some(rel) = candidate {
        let prefix = format!("{}/{}/", lock.id, lock.version);
        if let Some(entry) = lock
            .files
            .iter()
            .find(|f| f.path.strip_prefix(&prefix) == Some(rel))
        {
            return (Some(rel.to_owned()), Some(entry.sha256.clone()));
        }
    }
    let prefix = format!("{}/{}/", lock.id, lock.version);
    if lock.is_openapi() {
        if let Some(entry) = lock.files.iter().find(|f| {
            f.path
                .strip_prefix(&prefix)
                .is_some_and(|rel| rel != "connector.yaml" && rel != "README.md")
        }) {
            let rel = entry.path.strip_prefix(&prefix).map(str::to_owned);
            return (rel, Some(entry.sha256.clone()));
        }
    }
    if let Some(entry) = lock
        .files
        .iter()
        .find(|f| f.path.strip_prefix(&prefix) == Some("README.md"))
    {
        return (Some("README.md".to_owned()), Some(entry.sha256.clone()));
    }
    (None, None)
}

fn compute_schema_change(
    current_lock: &PackageLock,
    target_lock: &PackageLock,
) -> Option<SchemaChange> {
    let (from_file, from_sha256) = primary_descriptor_file(current_lock);
    let (to_file, to_sha256) = primary_descriptor_file(target_lock);
    if from_file != to_file || from_sha256 != to_sha256 {
        Some(SchemaChange {
            from_file,
            from_sha256,
            to_file,
            to_sha256,
        })
    } else {
        None
    }
}

/// Compute the diff for switching one instance from its current package
/// (lock + operation inventory) to a target (lock + operation inventory),
/// given the instance's effective bindings. Pure across all five branches.
pub fn compute_switch_diff(
    connector_id: &str,
    current_lock: &PackageLock,
    current_ops: &BTreeMap<String, OperationFacts>,
    target_lock: &PackageLock,
    target_ops: &BTreeMap<String, OperationFacts>,
    bindings: &[ConnectorBindingConfigFile],
) -> PackageSwitchDiff {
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
    }
    let schema_change = compute_schema_change(current_lock, target_lock);

    if current_lock.is_mcp_stdio() || target_lock.is_mcp_stdio() {
        let (command_change, permissions_change, credential_slots_change, config_change) =
            match (current_lock.mcp.as_ref(), target_lock.mcp.as_ref()) {
                (Some(current_mcp), Some(target_mcp)) => {
                    let command_change = (current_mcp.command != target_mcp.command
                        || current_mcp.args != target_mcp.args)
                        .then(|| CommandChange {
                            from_command: current_mcp.command.clone(),
                            from_args: current_mcp.args.clone(),
                            to_command: target_mcp.command.clone(),
                            to_args: target_mcp.args.clone(),
                        });

                    let from_perms: BTreeSet<String> = current_mcp
                        .permissions
                        .iter()
                        .map(|p| p.as_str().to_owned())
                        .collect();
                    let to_perms: BTreeSet<String> = target_mcp
                        .permissions
                        .iter()
                        .map(|p| p.as_str().to_owned())
                        .collect();
                    let permissions_change = (from_perms != to_perms).then(|| PermissionsChange {
                        added: to_perms.difference(&from_perms).cloned().collect(),
                        removed: from_perms.difference(&to_perms).cloned().collect(),
                        from: from_perms.into_iter().collect(),
                        to: to_perms.into_iter().collect(),
                    });

                    let from_slots: BTreeSet<String> = current_mcp
                        .credentials
                        .iter()
                        .map(|slot| slot.name.clone())
                        .collect();
                    let to_slots: BTreeSet<String> = target_mcp
                        .credentials
                        .iter()
                        .map(|slot| slot.name.clone())
                        .collect();
                    let mapping_changed = mcp_credential_mapping_changed(current_mcp, target_mcp);
                    let credential_slots_change =
                        (from_slots != to_slots || mapping_changed).then(|| {
                            CredentialSlotsChange {
                                added: to_slots.difference(&from_slots).cloned().collect(),
                                removed: from_slots.difference(&to_slots).cloned().collect(),
                                from: from_slots.into_iter().collect(),
                                to: to_slots.into_iter().collect(),
                                mapping_changed,
                            }
                        });

                    let current_cfg: BTreeMap<&str, &McpConfigFieldSpec> = current_mcp
                        .config
                        .iter()
                        .map(|field| (field.name.as_str(), field))
                        .collect();
                    let target_cfg: BTreeMap<&str, &McpConfigFieldSpec> = target_mcp
                        .config
                        .iter()
                        .map(|field| (field.name.as_str(), field))
                        .collect();
                    let mut added = Vec::new();
                    let mut removed = Vec::new();
                    let mut changed = Vec::new();
                    for (name, field) in &target_cfg {
                        match current_cfg.get(name) {
                            None => added.push((*name).to_owned()),
                            Some(prev) if prev != field => changed.push((*name).to_owned()),
                            Some(_) => {}
                        }
                    }
                    for name in current_cfg.keys() {
                        if !target_cfg.contains_key(name) {
                            removed.push((*name).to_owned());
                        }
                    }
                    let config_change =
                        (!added.is_empty() || !removed.is_empty() || !changed.is_empty())
                            .then_some(ConfigSchemaChange {
                                added,
                                removed,
                                changed,
                            });

                    (
                        command_change,
                        permissions_change,
                        credential_slots_change,
                        config_change,
                    )
                }
                _ => (None, None, None, None),
            };

        return PackageSwitchDiff {
            connector_id: connector_id.to_owned(),
            from_version: current_lock.version.clone(),
            to_version: target_lock.version.clone(),
            from_http: None,
            to_http: None,
            target_change: None,
            auth_change: None,
            schema_change,
            command_change,
            permissions_change,
            credential_slots_change,
            config_change,
            tools_unknown: true,
            operations_added: Vec::new(),
            operations_removed: Vec::new(),
            operations_changed: Vec::new(),
            newly_covered_operations: Vec::new(),
            grants_becoming_inert: Vec::new(),
            bindings: binding_effects,
        };
    }

    if current_lock.is_remote_mcp()
        || target_lock.is_remote_mcp()
        || current_lock.is_graphql()
        || target_lock.is_graphql()
    {
        let permissions_change = match (
            current_lock.remote_mcp.as_ref(),
            target_lock.remote_mcp.as_ref(),
        ) {
            (Some(cur), Some(tgt)) => {
                let from_perms: BTreeSet<String> = cur
                    .permissions
                    .iter()
                    .map(|p| p.as_str().to_owned())
                    .collect();
                let to_perms: BTreeSet<String> = tgt
                    .permissions
                    .iter()
                    .map(|p| p.as_str().to_owned())
                    .collect();
                (from_perms != to_perms).then(|| PermissionsChange {
                    added: to_perms.difference(&from_perms).cloned().collect(),
                    removed: from_perms.difference(&to_perms).cloned().collect(),
                    from: from_perms.into_iter().collect(),
                    to: to_perms.into_iter().collect(),
                })
            }
            _ => None,
        };
        return PackageSwitchDiff {
            connector_id: connector_id.to_owned(),
            from_version: current_lock.version.clone(),
            to_version: target_lock.version.clone(),
            from_http: current_lock.http_auth(),
            to_http: target_lock.http_auth(),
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
            schema_change,
            command_change: None,
            permissions_change,
            credential_slots_change: None,
            config_change: None,
            tools_unknown: true,
            operations_added: Vec::new(),
            operations_removed: Vec::new(),
            operations_changed: Vec::new(),
            newly_covered_operations: Vec::new(),
            grants_becoming_inert: Vec::new(),
            bindings: binding_effects,
        };
    }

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
    let is_jsonrpc = current_lock.is_jsonrpc() || target_lock.is_jsonrpc();
    // Map runtime tool names onto their operation identity:
    // - OpenAPI uses `method:/path` -> `operationId`
    // - JSON-RPC uses the OpenRPC method name directly
    let current_by_tool: BTreeMap<String, &str> = current_ops
        .iter()
        .map(|(operation_id, facts)| {
            let tool = if is_jsonrpc {
                operation_id.clone()
            } else {
                openapi_tool_name(facts)
            };
            (tool, operation_id.as_str())
        })
        .collect();
    let target_by_tool: BTreeMap<String, &str> = target_ops
        .iter()
        .map(|(operation_id, facts)| {
            let tool = if is_jsonrpc {
                operation_id.clone()
            } else {
                openapi_tool_name(facts)
            };
            (tool, operation_id.as_str())
        })
        .collect();

    // New operations an existing binding would already cover after the
    // switch: wildcard grants, or exact grants matching a target operation
    // they did not already cover in the current version. Each must be
    // confirmed item by item.
    let mut newly_covered: BTreeSet<String> = BTreeSet::new();
    let mut inert: BTreeSet<String> = BTreeSet::new();
    for binding in bindings
        .iter()
        .filter(|binding| binding.connector_id == connector_id)
    {
        for tool in &binding.tools {
            if tool == "*" {
                for operation_id in target_ops.keys() {
                    if !current_ops.contains_key(operation_id) {
                        newly_covered.insert(operation_id.clone());
                    }
                }
            } else if let Some(&target_operation_id) = target_by_tool.get(tool.as_str()) {
                if current_by_tool.get(tool.as_str()).copied() != Some(target_operation_id) {
                    newly_covered.insert(target_operation_id.to_owned());
                }
            } else {
                let inert_id = current_by_tool
                    .get(tool.as_str())
                    .copied()
                    .unwrap_or(tool.as_str());
                inert.insert(inert_id.to_owned());
            }
        }
    }
    PackageSwitchDiff {
        connector_id: connector_id.to_owned(),
        from_version: current_lock.version.clone(),
        to_version: target_lock.version.clone(),
        from_http: current_lock.http_auth(),
        to_http: target_lock.http_auth(),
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
        schema_change,
        command_change: None,
        permissions_change: None,
        credential_slots_change: None,
        config_change: None,
        tools_unknown: false,
        operations_added,
        operations_removed,
        operations_changed,
        newly_covered_operations: newly_covered.into_iter().collect(),
        grants_becoming_inert: inert.into_iter().collect(),
        bindings: binding_effects,
    }
}

/// Stage one catalog version into a temporary directory: download and verify
/// every file, validate the manifest (and parse the OpenAPI or OpenRPC
/// document when applicable). Stage beside the target for atomic rename,
/// without publishing a version, starting any plugin, contacting any service
/// endpoint, or using credentials.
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
    let mut lock = lock_from_entries(origin, source, connector, entry, files);
    let manifest = check_manifest_against(staging.path(), &lock, true)?;
    if let CheckedManifest::OpenApi { auth, .. } = &manifest {
        lock.auth = Some(auth.clone());
    }
    let lock_bytes = serde_json::to_vec_pretty(&lock).context("serialize package lock")?;
    write_package_file(staging.path(), PACKAGE_LOCK_FILE, &lock_bytes)?;
    let (document, operations) = match manifest {
        CheckedManifest::OpenApi {
            api_schema: schema_relative,
            ..
        } => {
            let schema_path = std::fs::canonicalize(staging.path().join(&schema_relative))
                .with_context(|| format!("staged schema '{schema_relative}' is missing"))?;
            let schema_bytes = std::fs::read(&schema_path)
                .with_context(|| format!("staged schema '{schema_relative}' is missing"))?;
            let document = parse_package_schema(&schema_bytes, &schema_relative, &lock.base_url)
                .map_err(|error| {
                    anyhow!(
                        "staged package {}/{} OpenAPI schema is unreadable: {error}",
                        connector.id,
                        entry.version
                    )
                })?;
            let operations = operation_inventory(&document);
            (document, operations)
        }
        CheckedManifest::Jsonrpc {
            api_schema: schema_relative,
        } => {
            let schema_path = std::fs::canonicalize(staging.path().join(&schema_relative))
                .with_context(|| format!("staged OpenRPC schema '{schema_relative}' is missing"))?;
            let schema_bytes = std::fs::read(&schema_path)
                .with_context(|| format!("staged OpenRPC schema '{schema_relative}' is missing"))?;
            let document = parse_openrpc_schema(&schema_bytes, &schema_relative, &lock.base_url)
                .map_err(|error| {
                    anyhow!(
                        "staged package {}/{} OpenRPC schema is unreadable: {error}",
                        connector.id,
                        entry.version
                    )
                })?;
            let operations = openrpc_operation_inventory(&document);
            let doc_methods: BTreeSet<&str> = operations.keys().map(String::as_str).collect();
            let index_methods: BTreeSet<&str> = entry.methods.iter().map(String::as_str).collect();
            ensure!(
                doc_methods == index_methods,
                "staged package {}/{} OpenRPC methods do not match the catalog index",
                connector.id,
                entry.version
            );
            (document, operations)
        }
        CheckedManifest::McpStdio(spec) => {
            validate_mcp_spec_shape(&spec)?;
            (Value::Null, BTreeMap::new())
        }
        CheckedManifest::RemoteMcp { spec, .. } => {
            validate_remote_mcp_spec_shape(&spec)?;
            (Value::Null, BTreeMap::new())
        }
        CheckedManifest::Graphql => (Value::Null, BTreeMap::new()),
    };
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
    let operations = if package.lock.is_openapi() {
        let document = read_package_document(&package).map_err(mcp_error)?;
        operation_inventory(&document)
    } else if package.lock.is_jsonrpc() {
        let document = read_package_openrpc_document(&package).map_err(mcp_error)?;
        openrpc_operation_inventory(&document)
    } else {
        BTreeMap::new()
    };
    Ok((outcome, package.lock, operations))
}

fn lock_files_equal(left: &PackageLock, right: &PackageLock) -> bool {
    let protocol_match = match left.protocol.as_str() {
        "openapi3" => {
            left.base_url == right.base_url
                && left.declaration().ok() == right.declaration().ok()
                && left.mcp.is_none()
                && right.mcp.is_none()
                && left.remote_mcp.is_none()
                && right.remote_mcp.is_none()
        }
        "mcp" => {
            if left.is_mcp_stdio() {
                left.mcp == right.mcp
                    && left.remote_mcp.is_none()
                    && right.remote_mcp.is_none()
                    && left.auth.is_none()
                    && right.auth.is_none()
            } else if left.is_remote_mcp() {
                left.remote_mcp == right.remote_mcp
                    && left.mcp.is_none()
                    && right.mcp.is_none()
                    && left.base_url == right.base_url
                    && left.declaration().ok() == right.declaration().ok()
            } else {
                false
            }
        }
        "graphql" => {
            left.base_url == right.base_url
                && left.declaration().ok() == right.declaration().ok()
                && left.api_schema.is_none()
                && right.api_schema.is_none()
                && left.mcp.is_none()
                && left.remote_mcp.is_none()
        }
        "jsonrpc" => {
            left.base_url == right.base_url
                && left.api_schema == right.api_schema
                && left.declaration().ok() == right.declaration().ok()
                && left.mcp.is_none()
                && left.remote_mcp.is_none()
        }
        _ => false,
    };
    left.id == right.id
        && left.version == right.version
        && left.protocol == right.protocol
        && protocol_match
        && left.capabilities == right.capabilities
        && left.files.len() == right.files.len()
        && left
            .files
            .iter()
            .zip(right.files.iter())
            .all(|(a, b)| a.path == b.path && a.bytes == b.bytes && a.sha256 == b.sha256)
}

// ---------------------------------------------------------------------------
// Custom import and export (stage 3 of #5351)
// ---------------------------------------------------------------------------

/// Import entrance for a custom package: a local file, a pasted document,
/// or an anonymous HTTPS URL. The import path decides the `custom` source;
/// a manifest never declares its own origin.
#[derive(Debug, Clone)]
pub enum CustomImportInput {
    /// Host-local file read by the daemon.
    File { path: PathBuf },
    /// Full document bytes supplied by the caller (paste or stdin).
    Document { bytes: Vec<u8> },
    /// Anonymous HTTPS (or loopback HTTP) URL fetched once with size and
    /// timeout caps; redirects are never followed.
    Url { url: String },
}

/// Operator request to import one custom package version.
#[derive(Debug, Clone)]
pub struct CustomImportRequest {
    pub id: String,
    pub version: String,
    pub name: Option<String>,
    pub summary: Option<String>,
    pub base_url: String,
    /// Only `none` and `bearer` are accepted for custom packages.
    pub auth: HttpConnectorAuth,
    pub input: CustomImportInput,
}

/// Cap for one imported OpenAPI document, matching the per-file catalog cap.
/// Public so HTTP route wiring can align its body limit with the same cap.
pub const CUSTOM_IMPORT_MAX_BYTES: u64 = MAX_PACKAGE_FILE_BYTES;
/// Longest accepted display name and summary in the generated manifest.
const CUSTOM_NAME_MAX_CHARS: usize = 128;
const CUSTOM_SUMMARY_MAX_CHARS: usize = 512;

/// Fetch one anonymous document. The client never sends credentials and
/// never follows redirects; the URL's query and fragment serve this fetch
/// only and are stripped from the persisted origin.
async fn fetch_anonymous_document(http: &reqwest::Client, url: &str) -> Result<(Vec<u8>, String)> {
    let parsed = url::Url::parse(url).map_err(|_| anyhow!("invalid import URL"))?;
    let loopback = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if !(parsed.scheme() == "https" || (parsed.scheme() == "http" && loopback)) {
        bail!("import URL must be HTTPS (or loopback HTTP) with no embedded credentials");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("import URL must not embed credentials");
    }
    let mut response = http.get(parsed.as_str()).send().await.map_err(|error| {
        let sanitized = sanitized_url(&parsed);
        let timeout = error.is_timeout();
        let connect = error.is_connect();
        let reason = sanitized_transport_reason(error);
        if timeout {
            anyhow!("import URL {sanitized} timed out")
        } else if connect {
            anyhow!("import URL {sanitized} is unreachable: {reason}")
        } else {
            anyhow!("import URL {sanitized} fetch failed: {reason}")
        }
    })?;
    let status = response.status();
    if status.is_redirection() {
        bail!("import URL returned a redirect (HTTP {status}); redirects are never followed");
    }
    if !status.is_success() {
        bail!("import URL fetch failed: HTTP {status}");
    }
    if let Some(declared) = response.content_length() {
        if declared > CUSTOM_IMPORT_MAX_BYTES {
            bail!(
                "import document declares {} bytes, over the {} byte cap",
                declared,
                CUSTOM_IMPORT_MAX_BYTES
            );
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        anyhow!(
            "import document read failed: {}",
            sanitized_transport_reason(error)
        )
    })? {
        if bytes.len() as u64 + chunk.len() as u64 > CUSTOM_IMPORT_MAX_BYTES {
            bail!(
                "import document exceeds the {} byte cap",
                CUSTOM_IMPORT_MAX_BYTES
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, sanitized_url(&parsed)))
}

/// Render one transport error's cause chain without the request URL: the
/// reqwest `Display` embeds the full URL, query included, and these
/// messages can reach HTTP responses and CLI stderr. The lifecycle RFC
/// requires sanitized URLs in error messages.
fn sanitized_transport_reason(error: reqwest::Error) -> String {
    let stripped = error.without_url();
    let mut reason = stripped.to_string();
    let mut source = std::error::Error::source(&stripped);
    while let Some(cause) = source {
        reason.push_str(": ");
        reason.push_str(&cause.to_string());
        source = cause.source();
    }
    reason
}

/// Read one import file under the shared document cap. Only regular files
/// are accepted: a FIFO or device file would block the open forever or
/// stream without end. The size is checked from metadata before the read,
/// and the read itself is capped so a file that grows after the check
/// still cannot load more than the cap into memory.
fn read_import_file(path: &Path) -> Result<Vec<u8>> {
    let metadata =
        std::fs::metadata(path).with_context(|| format!("import file {}", path.display()))?;
    if metadata.is_dir() {
        bail!("import file {} is a directory", path.display());
    }
    if !metadata.is_file() {
        bail!("import file {} is not a regular file", path.display());
    }
    if metadata.len() > CUSTOM_IMPORT_MAX_BYTES {
        bail!(
            "import file {} is {} bytes, exceeds the {} byte cap",
            path.display(),
            metadata.len(),
            CUSTOM_IMPORT_MAX_BYTES
        );
    }
    let file =
        std::fs::File::open(path).with_context(|| format!("import file {}", path.display()))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(CUSTOM_IMPORT_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("import file {}", path.display()))?;
    if bytes.len() as u64 > CUSTOM_IMPORT_MAX_BYTES {
        bail!(
            "import file {} exceeds the {} byte cap",
            path.display(),
            CUSTOM_IMPORT_MAX_BYTES
        );
    }
    Ok(bytes)
}

/// Strip userinfo, query, and fragment: the persisted origin never carries
/// sensitive URL parameters.
fn sanitized_url(url: &url::Url) -> String {
    let mut sanitized = url.clone();
    let _ = sanitized.set_username("");
    let _ = sanitized.set_password(None);
    sanitized.set_query(None);
    sanitized.set_fragment(None);
    sanitized.to_string()
}

/// Reject every reference that is not an in-document JSON pointer. The
/// position of the offending `$ref` is named so the operator can fix the
/// document; external files and network resources are never read.
fn reject_external_references(document: &Value) -> Result<()> {
    fn walk(value: &Value, location: &mut String) -> Result<()> {
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    if key == "$ref" {
                        let target = item
                            .as_str()
                            .with_context(|| format!("$ref at '{location}' is not a string"))?;
                        if !target.starts_with('#') {
                            bail!(
                                "external reference at '{location}/$ref' ('{target}') is \
                                 rejected: custom packages accept one document with \
                                 in-document references only"
                            );
                        }
                    } else {
                        location.push('/');
                        location.push_str(key);
                        walk(item, location)?;
                        let keep = location.len() - key.len() - 1;
                        location.truncate(keep);
                    }
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    let label = index.to_string();
                    location.push('/');
                    location.push_str(&label);
                    walk(item, location)?;
                    let keep = location.len() - label.len() - 1;
                    location.truncate(keep);
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut location = String::new();
    walk(document, &mut location)
}

/// Reject OpenAPI operations without an `operationId`: nothing importable
/// can be built from them, mirroring stage-1 catalog validation. Ids must
/// also be non-empty and unique: the generated manifest, bindings, and
/// grants all key operations by `operationId`, so an empty or duplicated
/// id would silently drop or misname operations.
fn reject_operations_without_ids(document: &Value) -> Result<()> {
    let Some(paths) = document.get("paths").and_then(Value::as_object) else {
        return Ok(());
    };
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (path, item) in paths {
        let Some(operations) = item.as_object() else {
            continue;
        };
        for (method, operation) in operations {
            if !HTTP_METHODS.contains(&method.as_str()) {
                continue;
            }
            let Some(operation_id) = operation
                .get("operationId")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                bail!(
                    "operation {method} {path} has no operationId; the document has no \
                     importable operations"
                );
            };
            if operation_id.trim().is_empty() {
                bail!(
                    "operation {method} {path} has an empty operationId; operation ids \
                     must be non-empty"
                );
            }
            if !seen.insert(operation_id.clone()) {
                bail!(
                    "operationId '{operation_id}' is used by more than one operation; \
                     operation ids must be unique"
                );
            }
        }
    }
    Ok(())
}

/// The manifest generated for an imported custom package. It completes the
/// stage-1 layout from the import request and the verified document.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CustomManifest {
    format_version: u32,
    id: String,
    version: String,
    name: String,
    summary: String,
    protocol: String,
    base_url: String,
    api_schema: String,
    auth: HttpConnectorAuth,
    requires: CustomManifestRequires,
}

#[derive(Serialize)]
struct CustomManifestRequires {
    capabilities: Vec<&'static str>,
}

/// Import one custom package version into the local store.
///
/// The three entrances share the stage-1 document validator and the stage-2
/// package lifecycle: the document is parsed and checked, the manifest is
/// completed from the request, the full local copy is digest-locked beside
/// it, and the staged directory is committed atomically. Importing grants
/// nothing: instances, credential profiles, and agent bindings stay separate
/// explicit steps. A same version with different content is rejected; a
/// re-import of the same content is an idempotent no-op.
pub async fn import_custom_package(
    http: &reqwest::Client,
    home: &Path,
    request: &CustomImportRequest,
) -> Result<(InstallOutcome, PackageLock)> {
    ConnectorPackageSource::validate_package_id(&request.id)?;
    ConnectorPackageSource::validate_package_version(&request.version)?;
    validate_package_target(&request.base_url)?;
    let auth = match &request.auth {
        HttpConnectorAuth::None {} | HttpConnectorAuth::Bearer {} => request.auth.clone(),
        _ => bail!(
            "custom packages support none or bearer auth only; official packages keep \
             basic and headers"
        ),
    };
    let (document_bytes, origin) = match &request.input {
        CustomImportInput::File { path } => {
            // Bounded read on the blocking pool: the size is checked from
            // metadata before any byte is read, and the async worker is
            // never blocked on filesystem IO.
            let path = path.clone();
            let bytes = tokio::task::spawn_blocking(move || read_import_file(&path))
                .await
                .map_err(|error| anyhow!("import file read task failed: {error}"))??;
            (bytes, "custom:file".to_owned())
        }
        CustomImportInput::Document { bytes } => (bytes.clone(), "custom:paste".to_owned()),
        CustomImportInput::Url { url } => fetch_anonymous_document(http, url).await?,
    };

    if document_bytes.len() as u64 > CUSTOM_IMPORT_MAX_BYTES {
        bail!(
            "import document exceeds the {} byte cap",
            CUSTOM_IMPORT_MAX_BYTES
        );
    }
    let document = parse_package_schema(&document_bytes, DEFAULT_SCHEMA_FILE, &request.base_url)?;
    reject_external_references(&document)?;
    reject_operations_without_ids(&document)?;
    let operations = operation_inventory(&document);
    if operations.is_empty() {
        bail!(
            "the document defines no operations; a custom package must expose at least \
             one operationId"
        );
    }
    let name = match &request.name {
        Some(name) => name.trim().to_owned(),
        None => document
            .pointer("/info/title")
            .and_then(Value::as_str)
            .unwrap_or(&request.id)
            .trim()
            .to_owned(),
    };
    let summary = match &request.summary {
        Some(summary) => summary.trim().to_owned(),
        None => document
            .pointer("/info/description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
    };
    if name.is_empty() || name.chars().count() > CUSTOM_NAME_MAX_CHARS {
        bail!("package name must be 1..={CUSTOM_NAME_MAX_CHARS} characters");
    }
    if summary.chars().count() > CUSTOM_SUMMARY_MAX_CHARS {
        bail!("package summary must be at most {CUSTOM_SUMMARY_MAX_CHARS} characters");
    }

    let manifest = CustomManifest {
        format_version: 1,
        id: request.id.clone(),
        version: request.version.clone(),
        name,
        summary,
        protocol: "openapi3".to_owned(),
        base_url: request.base_url.clone(),
        api_schema: DEFAULT_SCHEMA_FILE.to_owned(),
        auth: auth.clone(),
        requires: CustomManifestRequires {
            capabilities: OPENAPI3_CAPABILITIES.to_vec(),
        },
    };
    let manifest_bytes = serde_yaml::to_string(&manifest).context("serialize custom manifest")?;

    // Stage beside the target for the atomic rename; staging publishes
    // nothing and authorizes nothing.
    let staging = staging_directory(&package_dir(
        home,
        ConnectorPackageSource::Custom,
        &request.id,
        &request.version,
    ))?;
    let prefix = format!("{}/{}/", request.id, request.version);
    let mut files = Vec::with_capacity(2);
    for (relative, bytes) in [
        (DEFAULT_SCHEMA_FILE, document_bytes.as_slice()),
        ("connector.yaml", manifest_bytes.as_bytes()),
    ] {
        write_package_file(staging.path(), relative, bytes)?;
        files.push(LockFileEntry {
            path: format!("{prefix}{relative}"),
            bytes: bytes.len() as u64,
            sha256: sha256_hex(bytes),
        });
    }
    let lock = PackageLock {
        schema: 1,
        source: ConnectorPackageSource::Custom,
        origin,
        id: request.id.clone(),
        version: request.version.clone(),
        name: manifest.name.clone(),
        summary: manifest.summary.clone(),
        protocol: manifest.protocol.clone(),
        base_url: manifest.base_url.clone(),
        api_schema: None,
        auth_type: auth_type(&auth).to_owned(),
        auth: Some(auth),
        mcp: None,
        remote_mcp: None,
        capabilities: OPENAPI3_CAPABILITIES
            .iter()
            .map(|value| value.to_string())
            .collect(),
        description: None,
        files,
        installed_at: Utc::now(),
    };
    let lock_bytes = serde_json::to_vec_pretty(&lock).context("serialize package lock")?;
    write_package_file(staging.path(), PACKAGE_LOCK_FILE, &lock_bytes)?;
    // The staged copy must pass the same checks every load performs.
    checked_manifest(staging.path(), &lock)?;
    let staged = StagedPackage {
        staging,
        lock,
        document,
        operations,
    };
    let (outcome, lock, _) = commit_staged_package(home, &staged)?;
    Ok((outcome, lock))
}

/// One file of a package export: version-local path plus bytes. Exports
/// carry declarative files only; the local lock file, credential profiles,
/// grants, and bindings are never included.
#[derive(Debug, Clone)]
pub struct ExportedPackageFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

/// Export the secret-free files of an installed package for contribution.
/// The package is fully re-verified first; a corrupted copy cannot export.
pub async fn export_package(
    home: &Path,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
) -> Result<Vec<ExportedPackageFile>, McpHostError> {
    let package = load_package(home, source, id, version)?;
    let mut files = Vec::with_capacity(package.lock.files.len());
    for entry in &package.lock.files {
        let relative = package
            .lock
            .local_relative_path(entry)
            .map_err(|error| mcp_error(error))?;
        let bytes = std::fs::read(package.local_path(&relative)).map_err(|error| {
            mcp_error(format!(
                "package file '{relative}' of {}/{} is unreadable: {error}",
                package.lock.id, package.lock.version
            ))
        })?;
        files.push(ExportedPackageFile {
            path: relative,
            bytes,
        });
    }
    Ok(files)
}

/// Inspect an installed package for planning: verify it, and for OpenAPI or
/// JSON-RPC packages load its local document and extract the operation
/// inventory. Dynamic-discovery packages never probe endpoints or spawn
/// processes during planning.
pub async fn inspect_installed(
    home: &Path,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
) -> Result<(VerifiedPackage, Value, BTreeMap<String, OperationFacts>), McpHostError> {
    let package = load_package(home, source, id, version)?;
    if package.lock.is_openapi() {
        let document = load_package_document(&package).await.map_err(mcp_error)?;
        let operations = operation_inventory(&document);
        Ok((package, document, operations))
    } else if package.lock.is_jsonrpc() {
        let document = load_package_openrpc_document(&package)
            .await
            .map_err(mcp_error)?;
        let operations = openrpc_operation_inventory(&document);
        Ok((package, document, operations))
    } else {
        Ok((package, Value::Null, BTreeMap::new()))
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod categories_tests;
#[cfg(all(test, holon_lib_test_shard = "d"))]
mod mcp_stdio_tests;
#[cfg(all(test, holon_lib_test_shard = "d"))]
mod multi_protocol_tests;
#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
