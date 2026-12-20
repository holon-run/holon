use super::*;
use anyhow::Context;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TailscaleState {
    Unavailable,
    Stopped,
    LoggedOut,
    Connected,
    Serving,
    Unknown,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TailscaleServeStatus {
    pub control_authentication_available: bool,
    pub desired_enabled: bool,
    pub state: TailscaleState,
    pub available: bool,
    pub connected: bool,
    pub status_known: bool,
    pub serving: bool,
    pub conflict: bool,
    #[serde(skip)]
    #[schemars(skip)]
    legacy_serving: bool,
    pub hostname: Option<String>,
    pub serve_url: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

pub(super) trait Runner {
    fn run(&self, args: &[&str]) -> Result<Value>;
    fn command(&self, args: &[&str]) -> Result<()>;
}

struct Cli;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct DaemonStopped(String);

fn tailscale_command() -> Command {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        let candidate = std::env::var("TAILSCALE_BINARY_PATH")
            .ok()
            .into_iter()
            .chain([
                "/usr/local/bin/tailscale".into(),
                "/opt/homebrew/bin/tailscale".into(),
                "/usr/bin/tailscale".into(),
                "/Applications/Tailscale.app/Contents/MacOS/Tailscale".into(),
            ])
            .find(|path| {
                std::fs::metadata(path).is_ok_and(|metadata| {
                    metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                })
            });
        if let Some(candidate) = candidate {
            return Command::new(candidate);
        }
    }
    Command::new("tailscale")
}

impl Runner for Cli {
    fn run(&self, args: &[&str]) -> Result<Value> {
        let output = tailscale_command().args(args).output()?;
        parse_output(
            args,
            output.status.success(),
            &output.stdout,
            &output.stderr,
        )
    }

    fn command(&self, args: &[&str]) -> Result<()> {
        let output = tailscale_command().args(args).output()?;
        if !output.status.success() {
            return Err(anyhow!("Tailscale Serve operation failed"));
        }
        Ok(())
    }
}

fn parse_output(args: &[&str], success: bool, stdout: &[u8], stderr: &[u8]) -> Result<Value> {
    let parsed = serde_json::from_slice::<Value>(stdout);
    if success {
        return parsed.context("Invalid Tailscale status JSON");
    }
    let backend_status = args == ["status", "--json"];
    // Defensively accept recognized offline JSON despite a failing exit status.
    // Never accept failed Serve inspection or a failed connected-state probe.
    if backend_status
        && parsed.as_ref().is_ok_and(|status| {
            matches!(
                status["BackendState"].as_str(),
                Some("Stopped" | "NoState" | "Starting" | "NeedsLogin" | "NeedsMachineAuth")
            )
        })
    {
        return parsed.map_err(Into::into);
    }
    let stderr = String::from_utf8_lossy(stderr);
    let stdout = String::from_utf8_lossy(stdout);
    let diagnostic = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    let lower = diagnostic.to_ascii_lowercase();
    if backend_status
        && (lower.contains("tailscale is not running")
            || lower.contains("tailscaled is not running")
            || lower.contains("tailscaled does not appear to be running")
            || lower.contains(
                "failed to connect to local tailscale daemon; it doesn't appear to be running",
            ))
    {
        return Err(DaemonStopped(diagnostic.to_owned()).into());
    }
    Err(anyhow!("Tailscale status probe failed: {diagnostic}"))
}

fn inspect(
    runner: &impl Runner,
    desired_enabled: bool,
    target: &str,
    legacy_target: Option<&str>,
) -> TailscaleServeStatus {
    let mut result = TailscaleServeStatus {
        control_authentication_available: false,
        desired_enabled,
        state: TailscaleState::Unknown,
        available: true,
        connected: false,
        status_known: false,
        serving: false,
        conflict: false,
        legacy_serving: false,
        hostname: None,
        serve_url: None,
        message: "Could not check Tailscale; retry".into(),
        details: None,
    };
    let status = match runner.run(&["status", "--json"]) {
        Ok(status) => status,
        Err(error) => {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                result.available = false;
                result.state = TailscaleState::Unavailable;
                result.message =
                    "Tailscale CLI not found (optional); install it or configure its path".into();
            } else if error.downcast_ref::<DaemonStopped>().is_some() {
                result.state = TailscaleState::Stopped;
                result.message = "Start Tailscale to connect".into();
            }
            if result.state == TailscaleState::Unknown {
                result.details = Some(format!("{error:#}"));
            }
            return result;
        }
    };
    result.state = match status["BackendState"].as_str() {
        Some("Running") => TailscaleState::Connected,
        Some("Stopped" | "NoState" | "Starting") => TailscaleState::Stopped,
        Some("NeedsLogin" | "NeedsMachineAuth") => TailscaleState::LoggedOut,
        _ => TailscaleState::Unknown,
    };
    result.connected = result.state == TailscaleState::Connected;
    result.hostname = status["Self"]["DNSName"]
        .as_str()
        .map(|name| name.trim_end_matches('.').to_owned())
        .filter(|name| !name.is_empty());
    if !result.connected {
        result.message = match status["BackendState"].as_str() {
            Some("NeedsLogin") => "Sign in to Tailscale to connect",
            Some("NeedsMachineAuth") => "Approve this device in Tailscale to connect",
            Some("Starting") => "Tailscale is starting; wait for it to connect",
            Some("Stopped" | "NoState") => "Start Tailscale to connect",
            _ => "Could not determine Tailscale state; retry",
        }
        .into();
        return result;
    }
    let Some(hostname) = result.hostname.as_deref() else {
        result.state = TailscaleState::Unknown;
        result.message = "Tailscale hostname unavailable; check MagicDNS".into();
        return result;
    };
    let serve = match runner.run(&["serve", "status", "--json"]) {
        Ok(serve) => serve,
        Err(error) => {
            result.state = TailscaleState::Unknown;
            result.message = "Could not check Tailscale Serve; retry".into();
            result.details = Some(format!("{error:#}"));
            return result;
        }
    };
    if !serve.is_object() || !(serve["Web"].is_null() || serve["Web"].is_object()) {
        result.state = TailscaleState::Unknown;
        result.message = "Could not read Tailscale Serve configuration; retry".into();
        return result;
    }
    let site = serve["Web"]
        .as_object()
        .and_then(|web| web.get(&format!("{hostname}:443")));
    let root = site.and_then(|site| site["Handlers"]["/"].as_object());
    let proxy = root
        .and_then(|root| root.get("Proxy"))
        .and_then(Value::as_str);
    result.legacy_serving = legacy_target.is_some_and(|legacy| proxy == Some(legacy));
    result.serving = proxy == Some(target) || result.legacy_serving;
    if result.serving {
        result.serve_url = Some(format!("https://{hostname}"));
    }
    result.conflict = (root.is_some() && !result.serving && !result.legacy_serving)
        || serve["TCP"]
            .as_object()
            .and_then(|tcp| tcp.get("443"))
            .is_some_and(|listener| listener["HTTPS"] != true);
    result.status_known = true;
    if result.serving {
        result.state = TailscaleState::Serving;
    }
    result.message = if result.conflict {
        "A different Tailscale Serve root rule exists"
    } else if result.legacy_serving {
        "Holon uses a legacy LAN Serve target; enable to migrate to loopback"
    } else if result.serving {
        "Holon is served"
    } else if desired_enabled {
        "Desired sharing is enabled, but the Serve root rule is absent"
    } else {
        "Sharing is disabled"
    }
    .into();
    result
}

fn target_for_addr(addr: &str) -> Result<String> {
    if let Ok(socket) = addr.parse::<std::net::SocketAddr>() {
        return Ok(match socket {
            std::net::SocketAddr::V4(_) => format!("http://127.0.0.1:{}", socket.port()),
            std::net::SocketAddr::V6(socket)
                if socket.ip().is_loopback() || socket.ip().is_unspecified() =>
            {
                format!("http://[::1]:{}", socket.port())
            }
            std::net::SocketAddr::V6(_) => format!("http://127.0.0.1:{}", socket.port()),
        });
    }
    let (host, port) = addr
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("HTTP listener address must include a port"))?;
    let port = port.parse::<u16>()?;
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(format!("http://localhost:{port}"));
    }
    Ok(format!("http://127.0.0.1:{port}"))
}

fn target(state: &AppState) -> Result<String> {
    match state.loopback_http_addr {
        Some(address) => Ok(format!("http://{address}")),
        None => target_for_addr(&state.host.config().http_addr),
    }
}

pub(super) fn serve_authentication_available(state: &AppState) -> bool {
    let config = state.host.config();
    authenticated_control_available(
        config.auth.mode,
        config.control_token_required(ControlTransportKind::Tcp),
        config.control_token.as_deref(),
    )
}

fn authenticated_control_available(
    auth_mode: crate::authentication::AuthenticationMode,
    require_control_token: bool,
    control_token: Option<&str>,
) -> bool {
    auth_mode == crate::authentication::AuthenticationMode::Oidc
        || (require_control_token && control_token.is_some_and(|token| !token.trim().is_empty()))
}

fn legacy_target(state: &AppState) -> Option<String> {
    let configured = &state.host.config().http_addr;
    if configured
        .rsplit_once(':')
        .is_some_and(|(host, _)| host.eq_ignore_ascii_case("localhost"))
    {
        return target_for_addr(configured).ok();
    }
    let addr = configured.parse::<std::net::SocketAddr>().ok()?;
    if addr.ip().is_unspecified() || addr.ip().is_loopback() {
        return None;
    }
    Some(format!("http://{addr}"))
}

fn read(state: &AppState, runner: &impl Runner) -> Result<TailscaleServeStatus> {
    let config = state.host.config();
    let stored = load_persisted_config_at(&config.config_file_path)?;
    let target = target(state)?;
    let mut status = inspect(
        runner,
        stored.tailscale_serve_desired_enabled.unwrap_or(false),
        &target,
        legacy_target(state).as_deref(),
    );
    status.control_authentication_available = serve_authentication_available(state);
    Ok(status)
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let status = tokio::task::spawn_blocking(move || read(&state, &Cli))
        .await
        .map_err(|err| error_response(err.into()))?
        .map_err(error_response)?;
    Ok(Json(status))
}

pub(super) fn change(
    state: &AppState,
    runner: &impl Runner,
    enabled: bool,
) -> Result<TailscaleServeStatus> {
    let _guard = state
        .tailscale_serve_change
        .lock()
        .map_err(|_| anyhow!("Tailscale Serve change lock unavailable"))?;
    let config = state.host.config();
    if enabled && state.loopback_http_addr.is_none() {
        return Err(anyhow!(
            "Tailscale Serve requires a bound loopback HTTP listener"
        ));
    }
    let transaction = PersistedConfigTransaction::begin(&config.config_file_path)?;
    let mut stored = transaction.load()?;
    let target = target(state)?;
    let before = inspect(
        runner,
        stored.tailscale_serve_desired_enabled.unwrap_or(false),
        &target,
        legacy_target(state).as_deref(),
    );
    if !before.available || !before.connected || !before.status_known {
        return Err(anyhow!("Tailscale Serve is unavailable"));
    }
    if enabled {
        if !serve_authentication_available(state) {
            return Err(anyhow!(
                "Tailscale Serve requires Holon control authentication (configure a control token or OIDC)"
            ));
        }
        if before.conflict {
            return Err(anyhow!("A different Tailscale Serve root rule exists"));
        }
        if !before.serving || before.legacy_serving {
            runner.command(&["serve", "--bg", "--https=443", "--set-path=/", &target])?;
        }
    } else if before.conflict {
        return Err(anyhow!("Cannot remove a conflicting Serve rule"));
    } else if before.serving || before.legacy_serving {
        runner.command(&["serve", "--https=443", "--set-path=/", "off"])?;
    }
    stored.tailscale_serve_desired_enabled = Some(enabled);
    transaction.save(&stored)?;
    read(state, runner)
}

pub async fn enable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let status = tokio::task::spawn_blocking(move || change(&state, &Cli, true))
        .await
        .map_err(|err| error_response(err.into()))?
        .map_err(error_response)?;
    Ok(Json(status))
}

pub async fn disable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let status = tokio::task::spawn_blocking(move || change(&state, &Cli, false))
        .await
        .map_err(|err| error_response(err.into()))?
        .map_err(error_response)?;
    Ok(Json(status))
}

#[cfg(test)]
mod tests;
