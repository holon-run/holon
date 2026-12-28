//! Shared OAuth 2.0 protocol helpers for remote MCP / HTTP connectors.
//!
//! Used by both `holon config credentials oauth` (CLI) and the control-plane
//! Connector Package OAuth Device Code authorization flow. Keeps discovery,
//! URL validation, dynamic client registration, device code polling, and
//! error redaction in one place.

use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use holon_config::{OAuthCredentialState, OAuthTokenAuthMethod as AuthMethod};
use reqwest::{Client, Response, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;
use std::{net::IpAddr, time::Duration};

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
    scopes_supported: Option<Vec<String>>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

pub struct OAuthProvider {
    pub issuer: Option<String>,
    pub resource: Url,
    pub authorize: Option<Url>,
    pub token: Url,
    pub register: Option<Url>,
    pub device: Option<Url>,
    pub require_issuer: bool,
    pub scopes_supported: Option<Vec<String>>,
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
    let server = if let Some(issuer) = &issuer {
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
        if let Some(metadata) = &metadata {
            if metadata.issuer != issuer.as_str() {
                bail!("OAuth authorization server metadata issuer does not match discovery");
            }
        }
        metadata.unwrap_or_default()
    } else {
        ServerMetadata::default()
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
        auth_methods: server.token_endpoint_auth_methods_supported,
    })
}

impl OAuthProvider {
    pub fn supports_device_code(&self) -> bool {
        self.device.is_some()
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
        let mut request = json!({
            "client_name": CLIENT_NAME,
            "grant_types": if flow == OAuthFlow::ClientCredentials { vec![grant] } else { vec![grant, "refresh_token"] },
            "token_endpoint_auth_method": method,
            "response_types": if flow == OAuthFlow::AuthorizationCode { vec!["code"] } else { vec![] },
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
