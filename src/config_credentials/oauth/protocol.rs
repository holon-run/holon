use anyhow::{bail, Result};
use holon::cli::{ConfigCredentialOauthFlow as Flow, ConfigCredentialOauthOptions as Options};
use holon_runtime::mcp::oauth::{self, OAuthDiscoveryOptions, OAuthFlow};
pub(super) use holon_runtime::mcp::oauth::{
    http_client as http, request_device_code as device_code, validate_url as url,
    OAuthIdentity as Identity, OAuthProvider as Provider, OAuthToken as Token,
    OAuthTokenResult as TokenResult,
};
use reqwest::{Client, Url};

pub(super) fn map_flow(flow: Flow) -> OAuthFlow {
    match flow {
        Flow::AuthorizationCode => OAuthFlow::AuthorizationCode,
        Flow::DeviceCode => OAuthFlow::DeviceCode,
        Flow::ClientCredentials => OAuthFlow::ClientCredentials,
    }
}

pub(super) async fn discover(http: &Client, options: &Options, flow: Flow) -> Result<Provider> {
    let discovery_options = OAuthDiscoveryOptions {
        endpoint: options.endpoint.clone(),
        issuer: options.issuer.clone(),
        authorization_endpoint: options.authorization_endpoint.clone(),
        token_endpoint: options.token_endpoint.clone(),
        registration_endpoint: options.registration_endpoint.clone(),
        device_authorization_endpoint: options.device_authorization_endpoint.clone(),
        resource_metadata_url: options.resource_metadata_url.clone(),
        client_id: options.client_id.clone(),
    };
    oauth::discover(http, &discovery_options, map_flow(flow)).await
}

pub(super) async fn token(
    http: &Client,
    endpoint: &Url,
    identity: &Identity,
    form: Vec<(&str, &str)>,
    poll: bool,
) -> Result<TokenResult> {
    match oauth::token_request(http, endpoint, identity, form, poll).await? {
        TokenResult::Denied => bail!("OAuth device authorization denied"),
        TokenResult::Expired => bail!("OAuth device code expired"),
        other => Ok(other),
    }
}
