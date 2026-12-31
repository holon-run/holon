//! Shared OAuth 2.0 protocol helpers for remote MCP / HTTP connectors.
//!
//! Used by both `holon config credentials oauth` (CLI) and the control-plane
//! Connector Package OAuth authorization flows (Device Code and Authorization
//! Code + PKCE). Keeps discovery, URL validation, dynamic client registration,
//! PKCE session state, device code polling, and error redaction in one place.

pub mod session;

use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use holon_config::{OAuthCredentialState, OAuthTokenAuthMethod as AuthMethod};
use reqwest::{Client, Response, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

const MAX_RESPONSE: usize = 128 * 1024;
const CLIENT_NAME: &str = "Holon";

/// Maximum lifetime accepted for an OAuth device code login session (15 minutes).
pub const DEVICE_LOGIN_MAX_TTL_SECONDS: u64 = 15 * 60;

// Error codes repeated from a rejected registration. Anything else in an error
// body stays unreported because a provider may echo credentials there.
const REGISTRATION_ERRORS: &[&str] = &[
    "invalid_redirect_uri",
    "invalid_client_metadata",
    "invalid_software_statement",
    "unapproved_software_statement",
    "invalid_client",
    "invalid_request",
    "invalid_scope",
    "invalid_token",
    "unauthorized_client",
    "unsupported_grant_type",
    "server_error",
    "temporarily_unavailable",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthFlow {
    AuthorizationCode,
    DeviceCode,
    ClientCredentials,
}

#[derive(Debug, Clone, Default)]
pub struct OAuthDiscoveryOptions {
    pub endpoint: String,
    pub issuer: Option<String>,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    pub registration_endpoint: Option<String>,
    pub device_authorization_endpoint: Option<String>,
    pub resource_metadata_url: Option<String>,
    pub client_id: Option<String>,
}

#[derive(Default, Deserialize)]
struct ResourceMetadata {
    resource: String,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
struct ServerMetadata {
    issuer: String,
    authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
    registration_endpoint: Option<String>,
    device_authorization_endpoint: Option<String>,
    code_challenge_methods_supported: Option<Vec<String>>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
    response_types_supported: Option<Vec<String>>,
    grant_types_supported: Option<Vec<String>>,
    scopes_supported: Option<Vec<String>>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

pub struct OAuthProvider {
    pub issuer: Option<String>,
    /// Issuer verified against a fetched authorization server metadata document.
    pub verified_issuer: Option<String>,
    pub resource: Url,
    pub authorize: Option<Url>,
    pub token: Url,
    pub register: Option<Url>,
    pub device: Option<Url>,
    pub require_issuer: bool,
    pub scopes_supported: Option<Vec<String>>,
    pub response_types_supported: Option<Vec<String>>,
    pub grant_types_supported: Option<Vec<String>>,
    auth_methods: Option<Vec<String>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthIdentity {
    pub id: String,
    pub secret: Option<String>,
    pub method: AuthMethod,
}

#[derive(Deserialize)]
struct Registration {
    client_id: String,
    client_secret: Option<String>,
    token_endpoint_auth_method: Option<AuthMethod>,
}

#[derive(Deserialize)]
struct RegistrationError {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

#[derive(Deserialize)]
pub struct OAuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_type: String,
    pub expires_in: Option<i64>,
    pub scope: Option<String>,
}

#[derive(Deserialize)]
pub struct OAuthDeviceAuthorization {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    #[serde(default = "device_interval")]
    pub interval: u64,
}

pub struct ValidatedDeviceAuthorization {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: Url,
    pub verification_uri_complete: Option<Url>,
    pub expires_in: u64,
    pub interval: u64,
}

fn device_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct OAuthError {
    error: String,
}

pub enum OAuthTokenResult {
    Issued(OAuthToken),
    Pending,
    SlowDown,
    Denied,
    Expired,
}

pub fn http_client() -> Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| anyhow!("could not initialize OAuth HTTP client"))
}

pub fn validate_url(value: &str, label: &'static str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| anyhow!("invalid {label} URL"))?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => IpAddr::from(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::from(ip).is_loopback(),
        _ => false,
    };
    if url.host().is_none()
        || !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        bail!("{label} must use HTTPS or literal loopback HTTP, without userinfo or a fragment");
    }
    Ok(url)
}

pub fn validate_registration_redirect_uri(value: &str) -> Result<Url> {
    let redirect = validate_url(value, "registration redirect URI")?;
    if redirect.query().is_some() {
        bail!("OAuth registration redirect URI must not include a query");
    }
    Ok(redirect)
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let is_cgnat = a == 100 && (b & 0b1100_0000) == 64;
    let is_ietf_protocol = a == 192 && b == 0 && c == 0;
    let is_benchmarking = a == 198 && (b == 18 || b == 19);
    let is_reserved = a >= 240;
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || a == 0
        || is_cgnat
        || is_ietf_protocol
        || is_benchmarking
        || is_reserved)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_public_ipv4(mapped);
    }
    let seg0 = ip.segments()[0];
    let seg1 = ip.segments()[1];
    let is_ula = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    let is_site_local = (seg0 & 0xffc0) == 0xfec0;
    let is_documentation = seg0 == 0x2001 && seg1 == 0x0db8;
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_ula
        || is_link_local
        || is_site_local
        || is_documentation)
}

/// Returns `true` only for globally routable public IP addresses.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

/// Strict public-HTTPS validator for package-declared OAuth fallback endpoints
/// and issuers: rejects non-HTTPS schemes, userinfo, query, fragment,
/// whitespace/control characters, local/internal hostnames, and non-public IPs.
pub fn validate_public_https_oauth_url(value: &str, label: &'static str) -> Result<Url> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
        bail!("invalid {label} URL");
    }
    let url = Url::parse(value).map_err(|_| anyhow!("invalid {label} URL"))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("{label} must use public HTTPS without userinfo, query, or fragment");
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => {
            if !is_public_ipv4(ip) {
                bail!("{label} must not target loopback, private, or non-public IP addresses");
            }
        }
        Some(url::Host::Ipv6(ip)) => {
            if !is_public_ipv6(ip) {
                bail!("{label} must not target loopback, private, or non-public IP addresses");
            }
        }
        Some(url::Host::Domain(domain)) => {
            let normalized = domain.trim_end_matches('.').to_ascii_lowercase();
            if normalized.is_empty()
                || !normalized.contains('.')
                || normalized == "localhost"
                || normalized.ends_with(".localhost")
                || normalized.ends_with(".local")
                || normalized.ends_with(".internal")
            {
                bail!("{label} must target a public HTTPS domain");
            }
        }
        None => bail!("invalid {label} URL"),
    }
    Ok(url)
}

#[cfg(any(test, feature = "http-test-support"))]
mod test_support {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::{Mutex, OnceLock};

    fn loopback_allowlist() -> &'static Mutex<HashSet<String>> {
        static ALLOWLIST: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        ALLOWLIST.get_or_init(|| Mutex::new(HashSet::new()))
    }

    fn dns_overrides() -> &'static Mutex<HashMap<String, Vec<IpAddr>>> {
        static OVERRIDES: OnceLock<Mutex<HashMap<String, Vec<IpAddr>>>> = OnceLock::new();
        OVERRIDES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Scoped RAII guard allowing exact loopback HTTP URLs to be used as
    /// package-declared `auth.deviceCode` fixtures in tests without weakening
    /// production public-HTTPS enforcement.
    pub struct TestLoopbackDeviceCodeGuard {
        urls: Vec<String>,
    }

    impl TestLoopbackDeviceCodeGuard {
        pub fn allow(urls: impl IntoIterator<Item = String>) -> Self {
            let urls: Vec<String> = urls.into_iter().collect();
            let mut guard = loopback_allowlist().lock().expect("loopback allowlist");
            for url in &urls {
                guard.insert(url.clone());
            }
            Self { urls }
        }
    }

    impl Drop for TestLoopbackDeviceCodeGuard {
        fn drop(&mut self) {
            let mut guard = loopback_allowlist().lock().expect("loopback allowlist");
            for url in &self.urls {
                guard.remove(url);
            }
        }
    }

    /// Scoped RAII guard overriding connect-time DNS resolution for a hostname
    /// in tests to verify non-public IP rejection.
    pub struct TestDnsOverrideGuard {
        host: String,
    }

    impl TestDnsOverrideGuard {
        pub fn new(host: impl Into<String>, ips: Vec<IpAddr>) -> Self {
            let host = host.into().to_ascii_lowercase();
            dns_overrides()
                .lock()
                .expect("dns overrides")
                .insert(host.clone(), ips);
            Self { host }
        }
    }

    impl Drop for TestDnsOverrideGuard {
        fn drop(&mut self) {
            dns_overrides()
                .lock()
                .expect("dns overrides")
                .remove(&self.host);
        }
    }

    pub(super) fn is_allowed_test_loopback(value: &str) -> bool {
        loopback_allowlist()
            .lock()
            .expect("loopback allowlist")
            .contains(value)
    }

    pub(super) fn lookup_test_dns(host: &str, port: u16) -> Option<Vec<SocketAddr>> {
        dns_overrides()
            .lock()
            .expect("dns overrides")
            .get(&host.to_ascii_lowercase())
            .map(|ips| ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect())
    }
}

#[cfg(any(test, feature = "http-test-support"))]
pub use test_support::{TestDnsOverrideGuard, TestLoopbackDeviceCodeGuard};

/// Validate a package-declared `auth.deviceCode` URL (`issuer` or
/// `deviceAuthorizationEndpoint`). Always enforces public HTTPS in production.
pub fn validate_package_device_code_url(value: &str, label: &'static str) -> Result<Url> {
    #[cfg(any(test, feature = "http-test-support"))]
    if test_support::is_allowed_test_loopback(value) {
        let url = validate_url(value, label)?;
        if url.query().is_some() || url.fragment().is_some() {
            bail!("{label} must not include a query or fragment");
        }
        return Ok(url);
    }
    validate_public_https_oauth_url(value, label)
}

/// Build an outbound HTTP client pinned to validated public IP addresses for
/// a package-declared fallback `deviceAuthorizationEndpoint`. Rejects non-HTTPS,
/// userinfo/query/fragment, redirects, and any loopback/private/local DNS answer
/// before dialing.
pub async fn public_https_client_for_url(url: &Url) -> Result<Client> {
    #[cfg(any(test, feature = "http-test-support"))]
    if test_support::is_allowed_test_loopback(url.as_str()) {
        return http_client();
    }
    let validated = validate_public_https_oauth_url(url.as_str(), "device authorization endpoint")?;
    let port = validated.port_or_known_default().unwrap_or(443);
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    match validated.host() {
        Some(url::Host::Ipv4(ip)) => {
            if !is_public_ipv4(ip) {
                bail!("device authorization endpoint resolved to a non-public IP address");
            }
        }
        Some(url::Host::Ipv6(ip)) => {
            if !is_public_ipv6(ip) {
                bail!("device authorization endpoint resolved to a non-public IP address");
            }
        }
        Some(url::Host::Domain(domain)) => {
            let resolved: Vec<SocketAddr> = {
                #[cfg(any(test, feature = "http-test-support"))]
                let injected = test_support::lookup_test_dns(domain, port);
                #[cfg(not(any(test, feature = "http-test-support")))]
                let injected: Option<Vec<SocketAddr>> = None;
                match injected {
                    Some(addrs) => addrs,
                    None => tokio::net::lookup_host((domain, port))
                        .await
                        .map_err(|_| {
                            anyhow!("could not resolve device authorization endpoint host")
                        })?
                        .collect(),
                }
            };
            if resolved.is_empty() {
                bail!("device authorization endpoint host resolved to no addresses");
            }
            if resolved.iter().any(|addr| !is_public_ip(addr.ip())) {
                bail!("device authorization endpoint resolved to a loopback, private, or non-public IP address");
            }
            builder = builder.resolve_to_addrs(domain, &resolved);
        }
        None => bail!("invalid device authorization endpoint URL"),
    }
    builder
        .build()
        .map_err(|_| anyhow!("could not initialize OAuth HTTP client"))
}

pub fn parse_scopes(values: &[String]) -> Result<Vec<String>> {
    let mut result = Vec::new();
    for token in values.iter().flat_map(|s| s.split_ascii_whitespace()) {
        if !token
            .bytes()
            .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))
        {
            bail!("invalid OAuth scope");
        }
        if !result.iter().any(|existing| existing == token) {
            result.push(token.to_owned());
        }
    }
    Ok(result)
}

fn issuer_url(value: &str) -> Result<Url> {
    let issuer = validate_url(value, "issuer")?;
    if issuer.query().is_some() {
        bail!("issuer must not include a query");
    }
    Ok(issuer)
}

fn well_known(base: &Url, name: &str, suffix: bool) -> Url {
    let mut result = base.clone();
    result.set_query(None);
    let path = base.path().trim_end_matches('/');
    result.set_path(&if suffix {
        format!("{path}/.well-known/{name}")
    } else {
        format!("/.well-known/{name}{path}")
    });
    result
}

async fn json_body<T: DeserializeOwned>(mut response: Response, stage: &str) -> Result<T> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("{stage} response read failed"))?
    {
        if bytes.len() + chunk.len() > MAX_RESPONSE {
            bail!("{stage} response exceeds size limit");
        }
        bytes.extend(chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid {stage} response"))
}

async fn send(request: reqwest::RequestBuilder, stage: &str) -> Result<Response> {
    request
        .send()
        .await
        .map_err(|_| anyhow!("{stage} request failed"))
}

async fn success<T: DeserializeOwned>(response: Response, stage: &str) -> Result<T> {
    if !response.status().is_success() {
        bail!("{stage} rejected with HTTP {}", response.status().as_u16());
    }
    json_body(response, stage).await
}

/// Describes a rejected registration without repeating server text: a provider
/// may echo credentials in an error body, so hints are authored here from the
/// known error code, the request that was sent, and one protocol field name.
async fn registration_rejected(
    response: Response,
    flow: OAuthFlow,
    sent_redirect: bool,
) -> anyhow::Error {
    let status = response.status().as_u16();
    let Some(rejected) = json_body::<RegistrationError>(response, "OAuth client registration")
        .await
        .ok()
    else {
        return anyhow!("OAuth client registration rejected with HTTP {status}");
    };
    if !REGISTRATION_ERRORS.contains(&rejected.error.as_str()) {
        return anyhow!(
            "OAuth client registration rejected with HTTP {status}; the server error code was withheld"
        );
    }
    let requires_redirect = rejected
        .error_description
        .as_deref()
        .is_some_and(|description| description.to_ascii_lowercase().contains("redirect_uri"));
    // A redirect URI complaint about a request that sent none is a request for
    // one; only a URI that was sent can have been rejected as invalid.
    let redirect_rejected = requires_redirect || rejected.error == "invalid_redirect_uri";
    let hint = if redirect_rejected && !sent_redirect {
        match flow {
            OAuthFlow::DeviceCode => "the server requires a non-empty `redirect_uris` array during registration; pass --registration-redirect-uri",
            OAuthFlow::AuthorizationCode => "the server requires a non-empty `redirect_uris` array during registration; pass --redirect-uri",
            OAuthFlow::ClientCredentials => "the server requires a non-empty `redirect_uris` array during registration, which this flow does not send",
        }
    } else if redirect_rejected {
        "the server rejected the redirect URI registered for this client"
    } else if flow == OAuthFlow::DeviceCode
        && !sent_redirect
        && rejected.error == "invalid_client_metadata"
    {
        "the server rejected the client metadata sent during dynamic registration; if it requires a registration-only redirect URI, pass --registration-redirect-uri"
    } else {
        "the server rejected the client metadata sent during dynamic registration"
    };
    anyhow!(
        "OAuth client registration rejected with HTTP {status} ({}); {hint}",
        rejected.error
    )
}

async fn optional_metadata<T: DeserializeOwned>(http: &Client, url: Url) -> Result<Option<T>> {
    let response = send(http.get(url), "OAuth discovery").await?;
    if response.status().is_success() {
        return json_body(response, "OAuth discovery").await.map(Some);
    }
    if matches!(response.status().as_u16(), 404 | 405 | 410) {
        return Ok(None);
    }
    bail!(
        "OAuth discovery rejected with HTTP {}",
        response.status().as_u16()
    );
}

fn resource_metadata_challenge(response: &Response) -> Result<Option<Url>> {
    // RFC 9728's resource_metadata value is an HTTP quoted-string URI.
    for header in response
        .headers()
        .get_all(reqwest::header::WWW_AUTHENTICATE)
    {
        let Ok(value) = header.to_str() else { continue };
        let Some((scheme, parameters)) = value.split_once(char::is_whitespace) else {
            continue;
        };
        if !scheme.eq_ignore_ascii_case("bearer") {
            continue;
        }
        for parameter in parameters.split(',') {
            let Some((name, value)) = parameter.split_once('=') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("resource_metadata") {
                let value = value
                    .trim()
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .ok_or_else(|| anyhow!("invalid OAuth resource metadata challenge"))?;
                return validate_url(value, "resource metadata").map(Some);
            }
        }
    }
    Ok(None)
}

async fn discover_resource(
    http: &Client,
    resource: &Url,
    options: &OAuthDiscoveryOptions,
) -> Result<Option<ResourceMetadata>> {
    if let Some(metadata) = &options.resource_metadata_url {
        return success(
            send(
                http.get(validate_url(metadata, "resource metadata")?),
                "OAuth discovery",
            )
            .await?,
            "OAuth discovery",
        )
        .await
        .map(Some);
    }
    let response = send(http.get(resource.clone()), "MCP resource probe").await?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        if let Some(metadata) = resource_metadata_challenge(&response)? {
            return success(
                send(http.get(metadata), "OAuth discovery").await?,
                "OAuth discovery",
            )
            .await
            .map(Some);
        }
    }
    let at_path = well_known(resource, "oauth-protected-resource", false);
    if let Some(metadata) = optional_metadata(http, at_path.clone()).await? {
        return Ok(Some(metadata));
    }
    let mut origin = at_path.clone();
    origin.set_path("/.well-known/oauth-protected-resource");
    if origin != at_path {
        return optional_metadata(http, origin).await;
    }
    Ok(None)
}

pub async fn discover(
    http: &Client,
    options: &OAuthDiscoveryOptions,
    flow: OAuthFlow,
) -> Result<OAuthProvider> {
    let resource = validate_url(&options.endpoint, "MCP resource")?;
    let explicit = options.token_endpoint.is_some()
        && (options.client_id.is_some() || options.registration_endpoint.is_some())
        && match flow {
            OAuthFlow::AuthorizationCode => options.authorization_endpoint.is_some(),
            OAuthFlow::DeviceCode => options.device_authorization_endpoint.is_some(),
            OAuthFlow::ClientCredentials => true,
        };
    let metadata =
        if options.resource_metadata_url.is_some() || (options.issuer.is_none() && !explicit) {
            discover_resource(http, &resource, options).await?
        } else {
            None
        };
    let (advertised_issuer, resource_scopes) = if let Some(metadata) = metadata {
        if validate_url(&metadata.resource, "advertised resource")? != resource {
            bail!("OAuth protected resource metadata does not match --endpoint");
        }
        (
            metadata.authorization_servers.into_iter().next(),
            metadata.scopes_supported,
        )
    } else {
        (None, None)
    };
    let issuer = options.issuer.as_ref().or(advertised_issuer.as_ref());
    let (server, verified_issuer) = if let Some(issuer) = &issuer {
        let issuer_url = issuer_url(issuer)?;
        let mut metadata: Option<ServerMetadata> = None;
        for (name, suffix) in [
            ("oauth-authorization-server", false),
            ("openid-configuration", false),
            ("openid-configuration", true),
        ] {
            if let Some(found) =
                optional_metadata(http, well_known(&issuer_url, name, suffix)).await?
            {
                metadata = Some(found);
                break;
            }
        }
        if let Some(metadata) = metadata {
            if metadata.issuer != issuer.as_str() {
                bail!("OAuth authorization server metadata issuer does not match discovery");
            }
            let verified = metadata.issuer.clone();
            (metadata, Some(verified))
        } else {
            (ServerMetadata::default(), None)
        }
    } else {
        (ServerMetadata::default(), None)
    };
    if flow == OAuthFlow::AuthorizationCode
        && server
            .code_challenge_methods_supported
            .as_ref()
            .is_some_and(|methods| !methods.iter().any(|m| m == "S256"))
    {
        bail!("OAuth authorization server does not support PKCE S256");
    }
    let endpoint = |override_url: &Option<String>, advertised: Option<String>, label| {
        override_url
            .as_ref()
            .or(advertised.as_ref())
            .map(|value| validate_url(value, label))
            .transpose()
    };
    let scopes_supported = resource_scopes
        .filter(|scopes| scopes.iter().any(|scope| !scope.trim().is_empty()))
        .or_else(|| {
            server
                .scopes_supported
                .filter(|scopes| scopes.iter().any(|scope| !scope.trim().is_empty()))
        });
    Ok(OAuthProvider {
        require_issuer: server.authorization_response_iss_parameter_supported,
        issuer: issuer.cloned(),
        verified_issuer,
        resource,
        authorize: endpoint(
            &options.authorization_endpoint,
            server.authorization_endpoint,
            "authorization endpoint",
        )?,
        token: endpoint(
            &options.token_endpoint,
            server.token_endpoint,
            "token endpoint",
        )?
        .ok_or_else(|| {
            anyhow!("OAuth token endpoint not found; supply --issuer or --token-endpoint")
        })?,
        register: endpoint(
            &options.registration_endpoint,
            server.registration_endpoint,
            "registration endpoint",
        )?,
        device: endpoint(
            &options.device_authorization_endpoint,
            server.device_authorization_endpoint,
            "device authorization endpoint",
        )?,
        scopes_supported,
        response_types_supported: server.response_types_supported,
        grant_types_supported: server.grant_types_supported,
        auth_methods: server.token_endpoint_auth_methods_supported,
    })
}

impl OAuthProvider {
    pub fn supports_device_code(&self) -> bool {
        self.device.is_some()
    }

    pub fn supports_public_client(&self) -> bool {
        self.auth_methods
            .as_ref()
            .is_none_or(|methods| methods.iter().any(|method| method == "none"))
    }

    /// Whether this discovered OAuth provider supports headless Authorization
    /// Code + PKCE S256 using public dynamic client registration (no
    /// preconfigured client_id/secret).
    pub fn supports_authorization_code_gui(&self) -> bool {
        self.authorize.is_some()
            && self.register.is_some()
            && self.supports_public_client()
            && self
                .response_types_supported
                .as_ref()
                .is_none_or(|types| types.iter().any(|item| item == "code"))
            && self
                .grant_types_supported
                .as_ref()
                .is_none_or(|grants| grants.iter().any(|grant| grant == "authorization_code"))
    }

    pub fn supports_response_type(&self, response_type: &str) -> bool {
        self.response_types_supported
            .as_ref()
            .is_some_and(|types| types.iter().any(|item| item == response_type))
    }

    pub fn metadata_excludes_device_code(&self) -> bool {
        self.grant_types_supported.as_ref().is_some_and(|grants| {
            !grants
                .iter()
                .any(|grant| grant == "urn:ietf:params:oauth:grant-type:device_code")
        })
    }

    /// `redirect` is registration metadata only: the flow's callback for
    /// `authorization_code`, or a registration-only URI for `device_code`.
    pub async fn identity(
        &self,
        http: &Client,
        id: Option<String>,
        secret: Option<String>,
        flow: OAuthFlow,
        redirect: Option<&Url>,
    ) -> Result<OAuthIdentity> {
        let supports = |method: &str| {
            self.auth_methods
                .as_ref()
                .is_none_or(|methods| methods.iter().any(|m| m == method))
        };
        if let Some(id) = id {
            if id.trim().is_empty()
                || id.chars().any(char::is_control)
                || secret.as_ref().is_some_and(|s| s.trim().is_empty())
            {
                bail!("invalid OAuth client credentials");
            }
            let method = match (&secret, flow) {
                (Some(_), _) if supports("client_secret_basic") => AuthMethod::ClientSecretBasic,
                (Some(_), _) if supports("client_secret_post") => AuthMethod::ClientSecretPost,
                (None, flow) if flow != OAuthFlow::ClientCredentials && supports("none") => {
                    AuthMethod::None
                }
                _ => bail!("OAuth flow has no compatible client authentication method"),
            };
            return Ok(OAuthIdentity { id, secret, method });
        }
        let endpoint = self.register.as_ref().ok_or_else(|| {
            anyhow!("OAuth client registration endpoint not found; supply --client-id")
        })?;
        let (grant, method) = match flow {
            OAuthFlow::AuthorizationCode => ("authorization_code", AuthMethod::None),
            OAuthFlow::DeviceCode => (
                "urn:ietf:params:oauth:grant-type:device_code",
                AuthMethod::None,
            ),
            OAuthFlow::ClientCredentials if supports("client_secret_basic") => {
                ("client_credentials", AuthMethod::ClientSecretBasic)
            }
            OAuthFlow::ClientCredentials if supports("client_secret_post") => {
                ("client_credentials", AuthMethod::ClientSecretPost)
            }
            _ => bail!("OAuth flow has no compatible registration method"),
        };
        if method == AuthMethod::None && !supports("none") {
            bail!("OAuth authorization server does not advertise public clients; supply --client-id and client secret");
        }
        if flow == OAuthFlow::DeviceCode {
            if let Some(uri) = redirect {
                validate_registration_redirect_uri(uri.as_str())?;
            }
        }
        let response_types = match flow {
            OAuthFlow::AuthorizationCode => vec!["code"],
            OAuthFlow::DeviceCode if redirect.is_some() && self.supports_response_type("code") => {
                vec!["code"]
            }
            OAuthFlow::DeviceCode | OAuthFlow::ClientCredentials => vec![],
        };
        let mut request = json!({
            "client_name": CLIENT_NAME,
            "grant_types": if flow == OAuthFlow::ClientCredentials { vec![grant] } else { vec![grant, "refresh_token"] },
            "token_endpoint_auth_method": method,
            "response_types": response_types,
        });
        if let Some(redirect) = redirect {
            request["redirect_uris"] = json!([redirect.as_str()]);
        }
        let response = send(
            http.post(endpoint.clone()).json(&request),
            "OAuth client registration",
        )
        .await?;
        if !response.status().is_success() {
            return Err(registration_rejected(response, flow, redirect.is_some()).await);
        }
        let registered: Registration = success(response, "OAuth client registration").await?;
        if registered.client_id.trim().is_empty()
            || registered.client_id.chars().any(char::is_control)
            || registered
                .token_endpoint_auth_method
                .is_some_and(|actual| actual != method)
            || (method != AuthMethod::None
                && registered
                    .client_secret
                    .as_ref()
                    .is_none_or(|s| s.trim().is_empty()))
        {
            bail!("OAuth dynamic registration returned incompatible client credentials");
        }
        Ok(OAuthIdentity {
            id: registered.client_id,
            secret: registered.client_secret,
            method,
        })
    }
}

pub async fn request_device_code(
    http: &Client,
    endpoint: &Url,
    identity: &OAuthIdentity,
    resource: &Url,
    scopes: &[String],
) -> Result<OAuthDeviceAuthorization> {
    let mut form = vec![
        ("client_id", identity.id.as_str()),
        ("resource", resource.as_str()),
    ];
    let scope = scopes.join(" ");
    if !scope.is_empty() {
        form.push(("scope", &scope));
    }
    success(
        send(
            http.post(endpoint.clone()).form(&form),
            "OAuth device authorization",
        )
        .await?,
        "OAuth device authorization",
    )
    .await
}

pub fn validate_device_authorization(
    device: OAuthDeviceAuthorization,
) -> Result<ValidatedDeviceAuthorization> {
    let verification_uri = validate_url(&device.verification_uri, "device verification URI")?;
    let verification_uri_complete = device
        .verification_uri_complete
        .as_deref()
        .map(|value| validate_url(value, "device verification URI"))
        .transpose()?;
    if device.device_code.trim().is_empty()
        || device.user_code.trim().is_empty()
        || device
            .user_code
            .chars()
            .any(|c| c.is_control() || (c.is_whitespace() && c != ' '))
        || device.expires_in == 0
    {
        bail!("invalid OAuth device authorization response");
    }
    Ok(ValidatedDeviceAuthorization {
        device_code: device.device_code,
        user_code: device.user_code,
        verification_uri,
        verification_uri_complete,
        expires_in: device.expires_in.min(DEVICE_LOGIN_MAX_TTL_SECONDS),
        interval: device.interval.clamp(1, DEVICE_LOGIN_MAX_TTL_SECONDS),
    })
}

pub async fn token_request(
    http: &Client,
    endpoint: &Url,
    identity: &OAuthIdentity,
    mut form: Vec<(&str, &str)>,
    poll: bool,
) -> Result<OAuthTokenResult> {
    let request = identity.method.authenticate(
        http.post(endpoint.clone()),
        &mut form,
        Some(&identity.id),
        identity.secret.as_deref(),
    )?;
    let response = send(request.form(&form), "OAuth token").await?;
    if response.status().is_success() {
        let token: OAuthToken = json_body(response, "OAuth token").await?;
        if token.access_token.trim().is_empty()
            || !token.token_type.eq_ignore_ascii_case("bearer")
            || reqwest::header::HeaderValue::from_str(&token.access_token).is_err()
            || token.expires_in.is_some_and(|value| value < 0)
        {
            bail!("OAuth token response did not contain a valid bearer token");
        }
        return Ok(OAuthTokenResult::Issued(token));
    }
    let status = response.status().as_u16();
    if poll && status == 400 {
        if let Ok(error) = json_body::<OAuthError>(response, "OAuth token").await {
            match error.error.as_str() {
                "authorization_pending" => return Ok(OAuthTokenResult::Pending),
                "slow_down" => return Ok(OAuthTokenResult::SlowDown),
                "access_denied" => return Ok(OAuthTokenResult::Denied),
                "expired_token" => return Ok(OAuthTokenResult::Expired),
                _ => {}
            }
        }
    }
    bail!("OAuth token request rejected with HTTP {status}");
}

pub fn build_token_state(
    endpoint: &Url,
    resource: Option<&str>,
    identity: OAuthIdentity,
    requested_scopes: Vec<String>,
    previous_refresh: Option<String>,
    token: OAuthToken,
) -> Result<OAuthCredentialState> {
    let actual_scopes = match token.scope {
        Some(scope) => parse_scopes(&[scope])?,
        None => requested_scopes,
    };
    Ok(OAuthCredentialState {
        token_endpoint: Some(endpoint.to_string()),
        client_id: Some(identity.id),
        client_secret: identity.secret,
        token_endpoint_auth_method: Some(identity.method),
        resource: resource.map(str::to_owned),
        access_token: Some(token.access_token),
        refresh_token: token
            .refresh_token
            .filter(|s| !s.trim().is_empty())
            .or(previous_refresh),
        token_type: Some(token.token_type),
        scopes: actual_scopes,
        expires_at: token
            .expires_in
            .map(|seconds| Utc::now().timestamp().saturating_add(seconds)),
    })
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
