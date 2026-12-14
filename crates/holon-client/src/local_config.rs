//! Pinned transport for the CLI's probe-then-update configuration commands.

use std::{ffi::OsStr, io};

use super::{
    anyhow, ConnectionConfig, Context, DeserializeOwned, HttpMethod, LocalClient, LocalHttpError,
    RequestSpec, Result, TUI_LOCAL_NETWORK_POLICY,
};
use crate::wire::{
    ModelConfigMigrationReport, ModelConfigMigrationRequest, RuntimeConfigReadResponse,
    RuntimeConfigUpdateRequest, RuntimeConfigUpdateResponse, RuntimeCredentialMutationResponse,
    SetRuntimeCredentialRequest,
};

const CONFIG_PATH: &str = "/api/control/runtime/config";
const MIGRATE_PATH: &str = "/api/control/runtime/config/migrate-model-routes";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    #[cfg(unix)]
    Unix,
    Http,
}

pub struct LocalConfigClient {
    client: LocalClient,
    transport: Transport,
    endpoint: String,
}

impl LocalConfigClient {
    /// Resolve once, then probe that endpoint. `config.http_addr` is the
    /// discovered address (including the default); it isn't an explicit
    /// override unless `explicit_http` is provided.
    pub async fn probe(
        config: ConnectionConfig,
        explicit_home: bool,
        explicit_http: Option<&OsStr>,
    ) -> Result<Option<(Self, RuntimeConfigReadResponse)>> {
        let Some(client) = Self::connect(config, explicit_home, explicit_http)? else {
            return Ok(None);
        };
        let result = match client.send(RequestSpec::get(CONFIG_PATH)).await {
            Ok(body) => client.decode(&body)?,
            Err(error) if is_local_runtime_absent(&error) => return Ok(None),
            Err(error) => return Err(client.diagnostic("probe", failure_reason(&error))),
        };
        Ok(Some((client, result)))
    }

    fn connect(
        mut config: ConnectionConfig,
        explicit_home: bool,
        explicit_http: Option<&OsStr>,
    ) -> Result<Option<Self>> {
        let Some(transport) = select_transport(&config, explicit_home, explicit_http.is_some())?
        else {
            return Ok(None);
        };
        let endpoint = match transport {
            #[cfg(unix)]
            Transport::Unix => format!("unix endpoint={:?}", config.socket_path),
            Transport::Http => {
                if let Some(address) = explicit_http {
                    config.http_addr = address
                        .to_str()
                        .with_context(|| {
                            format!(
                                "http endpoint=<invalid> home={:?}: HOLON_HTTP_ADDR is not UTF-8",
                                config.home_dir
                            )
                        })?
                        .into();
                }
                config.http_addr = http_authority(&config)?;
                format!("http endpoint={}", config.http_addr)
            }
        };
        // A redirect or ambient proxy must not change the selected endpoint.
        // Keep this policy local to runtime-config operations.
        let http = reqwest::Client::builder()
            .connect_timeout(TUI_LOCAL_NETWORK_POLICY.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .retry(reqwest::retry::never())
            .build()
            .with_context(|| {
                format!(
                    "{endpoint} home={:?}: failed to build client",
                    config.home_dir
                )
            })?;
        let client = Self {
            client: LocalClient {
                config,
                http,
                remote: None,
                network: TUI_LOCAL_NETWORK_POLICY,
                caller_agent_id: None,
            },
            transport,
            endpoint,
        };
        Ok(Some(client))
    }

    /// Check locality before sending even the control token. No offline fallback, even on 404.
    pub async fn credentials(
        config: ConnectionConfig,
        explicit_home: bool,
        explicit_http: Option<&OsStr>,
        caller: Option<String>,
    ) -> Result<Self> {
        let mut client = Self::connect(config, explicit_home, explicit_http)?
            .context("no local daemon endpoint")?;
        client.check_local_transport()?;
        client.client = client.client.with_caller_agent_id(caller)?;
        client.credential_runtime().await?;
        Ok(client)
    }

    pub async fn credential_runtime(&self) -> Result<RuntimeConfigReadResponse> {
        let config: RuntimeConfigReadResponse =
            self.request("probe", RequestSpec::get(CONFIG_PATH)).await?;
        if !config.ok
            || config.config_file_path
                != holon_config::persisted_config_path(&self.client.config.home_dir)
        {
            return Err(anyhow!(
                "local daemon configuration path does not match the selected credential store"
            ));
        }
        Ok(config)
    }

    pub async fn list_runtime_credentials(
        &self,
    ) -> Result<Vec<holon_config::CredentialProfileStatus>> {
        #[derive(serde::Deserialize)]
        struct List {
            ok: bool,
            profiles: Vec<holon_config::CredentialProfileStatus>,
        }
        self.check_local_transport()?;
        let list: List = self
            .request(
                "credential list",
                RequestSpec::get("/api/control/runtime/credentials"),
            )
            .await?;
        if !list.ok {
            return Err(self.diagnostic("credential list", "request rejected"));
        }
        Ok(list.profiles)
    }

    pub async fn update_runtime_config(
        &self,
        request: &RuntimeConfigUpdateRequest,
    ) -> Result<RuntimeConfigUpdateResponse> {
        self.request("update", RequestSpec::patch_json(CONFIG_PATH, request)?)
            .await
    }

    pub async fn migrate_model_config_routes(
        &self,
        write: bool,
    ) -> Result<ModelConfigMigrationReport> {
        self.request(
            "migration",
            RequestSpec::post_json(MIGRATE_PATH, &ModelConfigMigrationRequest { write })?,
        )
        .await
    }

    pub async fn set_runtime_credential(
        &self,
        profile: &str,
        profile_request: &SetRuntimeCredentialRequest,
    ) -> Result<RuntimeCredentialMutationResponse> {
        self.mutate_credential(
            "credential set",
            RequestSpec {
                method: HttpMethod::Put,
                path: self.credential_path(profile)?,
                body: Some(
                    serde_json::to_vec(profile_request)
                        .map_err(|_| anyhow!("could not encode credential request"))?,
                ),
            },
        )
        .await
    }

    pub async fn remove_runtime_credential(
        &self,
        profile: &str,
    ) -> Result<RuntimeCredentialMutationResponse> {
        self.mutate_credential(
            "credential remove",
            RequestSpec {
                method: HttpMethod::Delete,
                path: self.credential_path(profile)?,
                body: None,
            },
        )
        .await
    }

    async fn mutate_credential(
        &self,
        action: &str,
        request: RequestSpec,
    ) -> Result<RuntimeCredentialMutationResponse> {
        let unknown = "credential commit outcome unknown; inspect the store before retrying";
        let body = self.send(request).await.map_err(|error| {
            let diagnostic = self.diagnostic(action, failure_reason(&error));
            if http_status(&error).is_some_and(|s| (400..500).contains(&s)) {
                diagnostic
            } else {
                diagnostic.context(unknown)
            }
        })?;
        let response: RuntimeCredentialMutationResponse = self.decode(&body).context(unknown)?;
        if !response.ok || response.reload_generation == 0 {
            return Err(anyhow!(unknown));
        }
        Ok(response)
    }

    fn check_local_transport(&self) -> Result<()> {
        if self.transport == Transport::Http {
            let url = url::Url::parse(&format!("http://{}", self.client.config.http_addr))?;
            if !match url.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                _ => false,
            } {
                return Err(anyhow!(
                    "credentials require a Unix socket or loopback IP address"
                ));
            }
        }
        Ok(())
    }

    fn credential_path(&self, profile: &str) -> Result<String> {
        self.check_local_transport()?;
        let profile = holon_config::normalize_credential_profile_id(profile)?;
        // Encode the whole id as one path segment, including literal slashes.
        // HTTP URL parsers normalize dot segments even when percent-encoded.
        if self.transport == Transport::Http && matches!(profile.as_str(), "." | "..") {
            return Err(anyhow!("dot-segment credential ids require a Unix socket"));
        }
        let mut path = String::from("/api/control/runtime/credentials/");
        for byte in profile.bytes() {
            use std::fmt::Write as _;
            write!(path, "%{byte:02X}").expect("writing to a String cannot fail");
        }
        Ok(path)
    }

    async fn request<T: DeserializeOwned>(&self, action: &str, request: RequestSpec) -> Result<T> {
        let body = self
            .send(request)
            .await
            .map_err(|error| self.diagnostic(action, failure_reason(&error)))?;
        self.decode(&body)
    }

    async fn send(&self, request: RequestSpec) -> Result<Vec<u8>> {
        match self.transport {
            #[cfg(unix)]
            Transport::Unix => self.client.send_unix(request, true).await,
            Transport::Http => self.client.send_http(request, true).await,
        }
    }

    fn decode<T: DeserializeOwned>(&self, body: &[u8]) -> Result<T> {
        serde_json::from_slice(body).map_err(|_| self.diagnostic("decode", "invalid response"))
    }

    fn diagnostic(&self, action: &str, reason: impl std::fmt::Display) -> anyhow::Error {
        anyhow!(
            "local daemon runtime config API {action} failed: {} home={:?}: {reason}",
            self.endpoint,
            self.client.config.home_dir
        )
    }
}

fn select_transport(
    config: &ConnectionConfig,
    explicit_home: bool,
    explicit_http: bool,
) -> Result<Option<Transport>> {
    #[cfg(unix)]
    if config.socket_path.try_exists().map_err(|error| {
        anyhow!(
            "local daemon runtime config API discovery failed: unix endpoint={:?} home={:?}: {:?}",
            config.socket_path,
            config.home_dir,
            error.kind()
        )
    })? {
        return Ok(Some(Transport::Unix));
    }
    #[cfg(not(unix))]
    let _ = config;

    Ok((!explicit_home || explicit_http).then_some(Transport::Http))
}

fn http_authority(config: &ConnectionConfig) -> Result<String> {
    let url = reqwest::Url::parse(&format!("http://{}", config.http_addr))
        .ok()
        .filter(|url| {
            url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .with_context(|| {
            format!(
                "http endpoint=<invalid> home={:?}: expected a host and port",
                config.home_dir
            )
        })?;
    Ok(format!(
        "{}:{}",
        url.host_str().unwrap_or_default(),
        url.port_or_known_default().unwrap_or(80)
    ))
}

fn http_status(error: &anyhow::Error) -> Option<u16> {
    error
        .downcast_ref::<LocalHttpError>()
        .map(|error| error.status_code)
}

fn io_kind(error: &anyhow::Error, kind: io::ErrorKind) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == kind)
    })
}

fn is_local_runtime_absent(error: &anyhow::Error) -> bool {
    match http_status(error) {
        Some(status) => status == 404,
        None => {
            io_kind(error, io::ErrorKind::ConnectionRefused)
                || io_kind(error, io::ErrorKind::NotFound)
        }
    }
}

fn failure_reason(error: &anyhow::Error) -> String {
    if let Some(status) = http_status(error) {
        return format!("HTTP {status}");
    }
    if io_kind(error, io::ErrorKind::ConnectionRefused) {
        return "connection refused".into();
    }
    if io_kind(error, io::ErrorKind::NotFound) {
        return "endpoint not found".into();
    }
    if io_kind(error, io::ErrorKind::TimedOut)
        || error.chain().any(|cause| {
            cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout)
                || cause.to_string().starts_with("timed out ")
        })
    {
        return "timed out".into();
    }
    // Neither untrusted response bodies nor request details containing
    // credentials belong in CLI diagnostics.
    "request failed".into()
}
