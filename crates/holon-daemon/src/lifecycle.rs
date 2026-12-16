use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    future::Future,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use chrono::Utc;

#[cfg(unix)]
use std::{io::ErrorKind, os::unix::fs::FileTypeExt};

use holon_client::{ConnectionConfig, LocalClient};
use holon_domain::{RuntimeFailurePhase, RuntimeFailureSummary};
use holon_storage::connection::RuntimeDbLock;

use crate::DaemonConfig;

use super::state::{merge_latest_failure, read_persisted_daemon_failure};
use super::{
    cleanup_daemon_state, clear_persisted_daemon_lifecycle_failures, daemon_log_hint, daemon_paths,
    load_daemon_desired_running, load_daemon_metadata, persist_daemon_desired_running,
    persist_daemon_lifecycle_failure, read_daemon_log_excerpt, runtime_activity_message,
    stale_files, DaemonLifecycleAction, DaemonLifecycleOwner, DaemonLifecycleResult,
    DaemonLifecycleState, DaemonStatusActivity, DaemonStatusView, RuntimeServiceMetadata,
    RuntimeStartupPhase, RuntimeStatusResponse, DAEMON_CONTROL_PROTOCOL_VERSION,
};
use super::{
    load_serve_profile, persist_serve_profile, DaemonDesiredServe, DaemonServeProfile,
    ResolvedDaemonServePlan,
};

const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_START_TIMEOUT_SECS: u64 = 24 * 60 * 60;
const START_STABILITY_WINDOW: Duration = Duration::from_secs(2);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
pub const PRE_SERVER_PREPARED_ENV: &str = "HOLON_PRE_SERVER_RUNTIME_PREPARED";
pub const DAEMON_SERVE_ARGS_ENV: &str = "HOLON_DAEMON_SERVE_ARGS";
pub const DAEMON_SERVE_RESOLUTION_ENV: &str = "HOLON_DAEMON_SERVE_RESOLUTION";
pub const DAEMON_START_TIMEOUT_ENV: &str = "HOLON_DAEMON_START_TIMEOUT_SECS";
const UNIX_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn web_url(http_addr: &str) -> String {
    if http_addr.starts_with("http://") || http_addr.starts_with("https://") {
        return http_addr.into();
    }
    if let Some(port) = http_addr.strip_prefix("0.0.0.0:") {
        return format!("http://127.0.0.1:{port}");
    }
    if let Some(port) = http_addr.strip_prefix("[::]:") {
        return format!("http://[::1]:{port}");
    } else {
        format!("http://{http_addr}")
    }
}

fn optional_nonempty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn optional_nonzero(value: u32) -> Option<u32> {
    (value != 0).then_some(value)
}

fn optional_path(value: std::path::PathBuf) -> Option<std::path::PathBuf> {
    (!value.as_os_str().is_empty()).then_some(value)
}

pub(crate) async fn lifecycle_lock(config: &dyn DaemonConfig) -> Result<RuntimeDbLock> {
    let path = daemon_paths(config).lifecycle_lock_path;
    tokio::task::spawn_blocking(move || RuntimeDbLock::lock(path))
        .await
        .context("daemon lifecycle lock task failed")?
        .context("failed to acquire daemon lifecycle lock")
}

pub async fn daemon_status(config: &dyn DaemonConfig) -> Result<DaemonStatusView> {
    daemon_status_with_probe_timeout(config, UNIX_PROBE_TIMEOUT).await
}

pub(crate) async fn daemon_status_with_probe_timeout(
    config: &dyn DaemonConfig,
    probe_timeout: Duration,
) -> Result<DaemonStatusView> {
    let desired_serve = desired_serve_status(config)?;
    let mut invalid_count = false;
    let probe =
        probe_runtime_with_detail(config, probe_timeout, Some(&mut invalid_count), false).await;
    let mut view = daemon_status_from_probe(config, &probe, desired_serve)?;
    if invalid_count {
        view.activity = Some(DaemonStatusActivity::InvalidQuarantineCount {});
    }
    Ok(view)
}

fn daemon_status_from_probe(
    config: &dyn DaemonConfig,
    probe: &ProbeRuntime,
    desired_serve: Option<DaemonDesiredServe>,
) -> Result<DaemonStatusView> {
    let fingerprint = config.config_fingerprint()?;
    let metadata = load_daemon_metadata(config).ok().flatten();
    // Default status never opens the runtime DB; it reports only the
    // daemon-persisted failure summary with bounded diagnostics.
    let persisted = read_persisted_daemon_failure(config);
    match probe {
        ProbeRuntime::Running(status) => {
            let last_failure = merge_latest_failure(status.last_failure.clone(), persisted.failure);
            let last_failure_from_previous_run = last_failure.as_ref().map(|failure| {
                failure.is_from_previous_daemon_run(Some(status.pid), Some(status.started_at))
            });
            Ok(DaemonStatusView {
                ok: true,
                state: if status.healthy {
                    DaemonLifecycleState::Running
                } else {
                    DaemonLifecycleState::Degraded
                },
                healthy: status.healthy,
                home_dir: status.home_dir.clone(),
                socket_path: status.socket_path.clone(),
                http_addr: status.http_addr.clone(),
                web_url: web_url(&status.http_addr),
                product_version: optional_nonempty(status.product_version.clone()),
                control_protocol_version: optional_nonzero(status.control_protocol_version),
                lifecycle_owner: Some(status.lifecycle_owner),
                executable_path: optional_path(status.executable_path.clone()),
                desired_running: load_daemon_desired_running(config)?.unwrap_or(true),
                desired_serve: desired_serve.clone(),
                pid: Some(status.pid),
                control_connectivity: true,
                runtime_config_fingerprint: Some(status.config_fingerprint.clone()),
                config_fingerprint_match: Some(status.config_fingerprint == fingerprint),
                activity: status.activity.clone().map(DaemonStatusActivity::Summary),
                tunnel: status.tunnel.clone(),
                last_failure,
                last_failure_from_previous_run,
                failure_diagnostics: Some(persisted.diagnostics),
                stale_files: Vec::new(),
                message: if status.healthy {
                    status
                        .activity
                        .as_ref()
                        .map(runtime_activity_message)
                        .unwrap_or("runtime is healthy")
                        .into()
                } else if status.startup_queue_failure.is_some() {
                    "runtime management is available; execution is unavailable due to a startup queue failure".into()
                } else if status
                    .startup
                    .as_ref()
                    .is_some_and(|startup| startup.phase != RuntimeStartupPhase::Ready)
                {
                    "runtime is starting; startup recovery is still in progress".into()
                } else {
                    "runtime process is alive, but the control surface is unavailable".into()
                },
                startup: status.startup.clone(),
                startup_queue_failure: status.startup_queue_failure,
                exclusive_event_sources: status.exclusive_event_sources.clone(),
            })
        }
        ProbeRuntime::Stopped { occupied_socket } => {
            let stale_files = stale_files(config);
            let pid = metadata.as_ref().map(|record| record.pid);
            let state = if stale_files.is_empty() && !*occupied_socket {
                DaemonLifecycleState::Stopped
            } else {
                DaemonLifecycleState::Stale
            };
            let message = if *occupied_socket {
                "control socket is occupied by a non-Holon process".into()
            } else if stale_files.is_empty() {
                "runtime is not running".into()
            } else {
                "stale daemon state detected".into()
            };
            // A retained failure while no daemon is running always belongs to
            // an earlier generation.
            let last_failure_from_previous_run = persisted.failure.as_ref().map(|_| true);
            Ok(DaemonStatusView {
                ok: true,
                state,
                healthy: false,
                home_dir: config.home_dir().to_owned(),
                socket_path: config.socket_path().to_owned(),
                http_addr: config.http_addr().to_owned(),
                web_url: web_url(config.http_addr()),
                product_version: metadata
                    .as_ref()
                    .and_then(|record| optional_nonempty(record.product_version.clone())),
                control_protocol_version: metadata
                    .as_ref()
                    .and_then(|record| optional_nonzero(record.control_protocol_version)),
                lifecycle_owner: metadata.as_ref().map(|record| record.lifecycle_owner),
                executable_path: metadata
                    .as_ref()
                    .and_then(|record| optional_path(record.executable_path.clone())),
                desired_running: load_daemon_desired_running(config)?.unwrap_or(false),
                desired_serve: desired_serve.clone(),
                pid,
                control_connectivity: false,
                runtime_config_fingerprint: metadata.map(|record| record.config_fingerprint),
                config_fingerprint_match: None,
                activity: None,
                tunnel: None,
                last_failure: persisted.failure,
                last_failure_from_previous_run,
                failure_diagnostics: Some(persisted.diagnostics),
                stale_files,
                message,
                startup: None,
                startup_queue_failure: None,
                exclusive_event_sources: None,
            })
        }
        ProbeRuntime::Unresponsive { details } => {
            let last_failure_from_previous_run = persisted.failure.as_ref().map(|failure| {
                failure.is_from_previous_daemon_run(
                    metadata.as_ref().map(|record| record.pid),
                    metadata.as_ref().map(|record| record.started_at),
                )
            });
            Ok(DaemonStatusView {
                ok: true,
                state: DaemonLifecycleState::Unresponsive,
                healthy: false,
                home_dir: config.home_dir().to_owned(),
                socket_path: config.socket_path().to_owned(),
                http_addr: config.http_addr().to_owned(),
                web_url: web_url(config.http_addr()),
                product_version: metadata
                    .as_ref()
                    .and_then(|record| optional_nonempty(record.product_version.clone())),
                control_protocol_version: metadata
                    .as_ref()
                    .and_then(|record| optional_nonzero(record.control_protocol_version)),
                lifecycle_owner: metadata.as_ref().map(|record| record.lifecycle_owner),
                executable_path: metadata
                    .as_ref()
                    .and_then(|record| optional_path(record.executable_path.clone())),
                desired_running: load_daemon_desired_running(config)?.unwrap_or(false),
                desired_serve: desired_serve.clone(),
                pid: metadata.as_ref().map(|record| record.pid),
                control_connectivity: false,
                runtime_config_fingerprint: metadata.map(|record| record.config_fingerprint),
                config_fingerprint_match: None,
                activity: None,
                tunnel: None,
                last_failure: persisted.failure,
                last_failure_from_previous_run,
                failure_diagnostics: Some(persisted.diagnostics),
                stale_files: stale_files(config),
                message: details.clone(),
                startup: None,
                startup_queue_failure: None,
                exclusive_event_sources: None,
            })
        }
        ProbeRuntime::Incompatible { details } => {
            let last_failure_from_previous_run = persisted.failure.as_ref().map(|failure| {
                failure.is_from_previous_daemon_run(
                    metadata.as_ref().map(|record| record.pid),
                    metadata.as_ref().map(|record| record.started_at),
                )
            });
            Ok(DaemonStatusView {
                ok: true,
                state: DaemonLifecycleState::VersionMismatch,
                healthy: false,
                home_dir: config.home_dir().to_owned(),
                socket_path: config.socket_path().to_owned(),
                http_addr: config.http_addr().to_owned(),
                web_url: web_url(config.http_addr()),
                product_version: metadata
                    .as_ref()
                    .and_then(|record| optional_nonempty(record.product_version.clone())),
                control_protocol_version: metadata
                    .as_ref()
                    .and_then(|record| optional_nonzero(record.control_protocol_version)),
                lifecycle_owner: metadata.as_ref().map(|record| record.lifecycle_owner),
                executable_path: metadata
                    .as_ref()
                    .and_then(|record| optional_path(record.executable_path.clone())),
                desired_running: load_daemon_desired_running(config)?.unwrap_or(false),
                desired_serve: desired_serve.clone(),
                pid: metadata.as_ref().map(|record| record.pid),
                control_connectivity: false,
                runtime_config_fingerprint: metadata.map(|record| record.config_fingerprint),
                config_fingerprint_match: None,
                activity: None,
                tunnel: None,
                last_failure: persisted.failure,
                last_failure_from_previous_run,
                failure_diagnostics: Some(persisted.diagnostics),
                stale_files: stale_files(config),
                message: format!(
                "runtime is running but incompatible with the daemon lifecycle contract: {details}"
            ),
                startup: None,
                startup_queue_failure: None,
                exclusive_event_sources: None,
            })
        }
    }
}

fn validated_legacy_metadata(config: &dyn DaemonConfig) -> Result<Option<RuntimeServiceMetadata>> {
    let Some(metadata) = load_daemon_metadata(config)? else {
        return Ok(None);
    };
    if metadata.home_dir != config.home_dir()
        || metadata.socket_path != config.socket_path()
        || !paths_refer_to_same_file(&metadata.executable_path, &std::env::current_exe()?)
    {
        return Err(anyhow!(
            "refusing serve options from daemon metadata with a different identity"
        ));
    }
    Ok(Some(metadata))
}

fn desired_serve_status(config: &dyn DaemonConfig) -> Result<Option<DaemonDesiredServe>> {
    if let Some(profile) = load_serve_profile(config)? {
        return Ok(Some(DaemonDesiredServe::Profile { profile }));
    }
    Ok(match validated_legacy_metadata(config) {
        Ok(Some(metadata)) => {
            metadata
                .http_addr
                .parse::<std::net::SocketAddr>()
                .ok()
                .map(|listen| DaemonDesiredServe::Legacy {
                    listen: listen.to_string(),
                })
        }
        Ok(None) => Some(DaemonDesiredServe::Defaults),
        Err(_) => None,
    })
}

/// Resolve and validate before committing intent or touching the current process.
pub async fn daemon_launch_with_profile<C, F, N>(
    config: &C,
    restart: bool,
    reset: bool,
    start_timeout_secs: Option<u64>,
    resolve: F,
    resolve_recorded: N,
) -> Result<DaemonLifecycleResult>
where
    C: DaemonConfig,
    F: FnOnce(
        Option<&DaemonServeProfile>,
        Option<&RuntimeServiceMetadata>,
    ) -> Result<ResolvedDaemonServePlan<C>>,
    N: FnOnce(&C, &RuntimeServiceMetadata) -> Result<ResolvedDaemonServePlan<C>>,
{
    let _lock = lifecycle_lock(config).await?;
    let timeout = resolve_start_timeout(start_timeout_secs)?;
    let profile = if reset {
        None
    } else {
        load_serve_profile(config)?
    };
    let metadata = if profile.is_none() && !reset {
        validated_legacy_metadata(config)?
    } else {
        None
    };
    let plan = resolve(profile.as_ref(), metadata.as_ref())?;
    let probe = probe_runtime(&plan.config).await;
    match &probe {
        ProbeRuntime::Running(status) => {
            if status.home_dir != config.home_dir() || status.socket_path != config.socket_path() {
                return Err(anyhow!("runtime belongs to a different home or control socket"));
            }
            if restart {
                let metadata = load_daemon_metadata(config)?
                    .ok_or_else(|| anyhow!("cannot replace runtime without identity metadata"))?;
                if !runtime_status_matches_metadata(status, &metadata) {
                    return Err(anyhow!("runtime identity does not match daemon metadata"));
                }
                validate_incompatible_runtime_identity(config, &metadata)?;
            }
            if !restart {
                let saved = load_daemon_metadata(config)?;
                let serve_options_match = if let Some(metadata) = &saved {
                    let recorded = resolve_recorded(&plan.config, metadata)?;
                    plan.matches_effective_serve_options(&recorded)
                } else {
                    profile.as_ref().is_none_or(|profile| *profile == plan.profile)
                };
                if status.config_fingerprint != plan.config.config_fingerprint()?
                    || !serve_options_match
                {
                    return Err(anyhow!("runtime is already running with different serve options; use 'holon daemon restart'"));
                }
                if let Some(token) = plan.config.required_tcp_control_token() {
                    let client = LocalClient::remote(
                        plan.config.connection_config(), web_url(&status.http_addr), token,
                    )?;
                    let authenticated = tokio::time::timeout(UNIX_PROBE_TIMEOUT, client.runtime_readiness()).await;
                    if !matches!(authenticated, Ok(Ok(ref observed))
                        if observed.pid == status.pid
                            && observed.home_dir == status.home_dir
                            && observed.socket_path == status.socket_path
                            && observed.config_fingerprint == status.config_fingerprint)
                    {
                        return Err(anyhow!("runtime authentication does not match the requested serve options; use 'holon daemon restart'"));
                    }
                }
            }
        }
        ProbeRuntime::Stopped { occupied_socket: false } => {}
        ProbeRuntime::Incompatible { .. } if restart => {
            let metadata = load_daemon_metadata(config)?
                .ok_or_else(|| anyhow!("cannot replace incompatible runtime without identity metadata"))?;
            validate_incompatible_runtime_identity(config, &metadata)?;
        }
        _ => return Err(anyhow!("cannot accept serve intent for an occupied, foreign, incompatible or unresponsive control surface")),
    }
    preflight_serve_dependencies(&plan.profile).await?;
    persist_serve_profile(config, &plan.profile)?;
    persist_daemon_desired_running(config, true)?;
    if restart {
        match probe {
            ProbeRuntime::Incompatible { details } => {
                replace_incompatible_runtime_unlocked(&plan.config, &details).await?;
            }
            _ => {
                daemon_stop_unlocked(&plan.config).await?;
            }
        }
    }
    let mut started = daemon_start_unlocked(
        &plan.config,
        &plan.serve_args,
        plan.control_token_env.as_deref(),
        timeout,
        Some(&plan.startup_summary),
    )
    .await?;
    if restart {
        started.action = DaemonLifecycleAction::Restart;
    }
    started.status.desired_running = true;
    Ok(started)
}

async fn preflight_serve_dependencies(profile: &DaemonServeProfile) -> Result<()> {
    if let Some(path) = profile.cloudflare_token_file.clone() {
        // Reject missing credentials/dependencies before accepting durable intent
        // or stopping a healthy runtime. The serve child rechecks before launch.
        tokio::task::spawn_blocking(move || {
            crate::cloudflare_tunnel::CloudflareTunnel::preflight(&path)
        })
        .await
        .context("Cloudflare Named Tunnel preflight task failed")??;
    }
    Ok(())
}

pub async fn prepare_serve_with_profile<C, F>(
    config: &C,
    reset: bool,
    resolve: F,
) -> Result<(ResolvedDaemonServePlan<C>, RuntimeDbLock)>
where
    C: DaemonConfig,
    F: FnOnce(
        Option<&DaemonServeProfile>,
        Option<&RuntimeServiceMetadata>,
    ) -> Result<ResolvedDaemonServePlan<C>>,
{
    let lock = lifecycle_lock(config).await?;
    let profile = if reset {
        None
    } else {
        load_serve_profile(config)?
    };
    let metadata = if profile.is_none() && !reset {
        validated_legacy_metadata(config)?
    } else {
        None
    };
    let plan = resolve(profile.as_ref(), metadata.as_ref())?;
    preflight_serve_dependencies(&plan.profile).await?;
    ensure_serve_preflight(&plan.config).await?;
    persist_serve_profile(config, &plan.profile)?;
    persist_daemon_desired_running(config, true)?;
    // The foreground caller releases this only after binding control and publishing metadata.
    Ok((plan, lock))
}

pub async fn daemon_start(
    config: &dyn DaemonConfig,
    serve_args: &[OsString],
    control_token_env: Option<&str>,
) -> Result<DaemonLifecycleResult> {
    daemon_start_with_timeout(config, serve_args, control_token_env, None).await
}

pub async fn daemon_start_with_timeout(
    config: &dyn DaemonConfig,
    serve_args: &[OsString],
    control_token_env: Option<&str>,
    start_timeout_secs: Option<u64>,
) -> Result<DaemonLifecycleResult> {
    let _lock = lifecycle_lock(config).await?;
    persist_daemon_desired_running(config, true)?;
    let start_timeout = resolve_start_timeout(start_timeout_secs)?;
    let mut result =
        daemon_start_unlocked(config, serve_args, control_token_env, start_timeout, None).await?;
    result.status.desired_running = true;
    Ok(result)
}

/// Single-turn runtime variables stripped from a freshly launched `holon serve`.
///
/// `holon daemon start/restart` may run inside an agent command environment;
/// those one-turn keys must not be baked into the long-lived serve process.
/// Variables the serve process legitimately reads from the environment
/// (`HOLON_CONTROL_TOKEN`, `HOLON_CONTROL_AUTH_MODE`, an explicitly
/// configured default `HOLON_AGENT_ID`) are deliberately not listed.
///
/// Windows environment names are case-insensitive, so case-variant
/// spellings of these keys count there; Unix keeps exact-case matching.
fn daemon_single_turn_env_key(key: &str) -> bool {
    if cfg!(windows) {
        return daemon_single_turn_env_key_exact(&key.to_ascii_uppercase());
    }
    daemon_single_turn_env_key_exact(key)
}

fn daemon_single_turn_env_key_exact(key: &str) -> bool {
    key == "HOLON_AGENT_HOME"
        || key == "HOLON_RUNTIME"
        || key.starts_with("HOLON_CALLER_")
        || key.starts_with("HOLON_EXTERNAL_TRIGGER_")
}

/// Test seam: run the shared predicate over an explicit variable list.
#[cfg(test)]
fn daemon_single_turn_env_keys_from<I>(vars: I) -> Vec<String>
where
    I: IntoIterator<Item = (String, String)>,
{
    vars.into_iter()
        .filter(|(key, _)| daemon_single_turn_env_key(key))
        .map(|(key, _)| key)
        .collect()
}

/// Scans `vars_os()` so a non-UTF-8 environment value cannot panic daemon
/// start/restart; non-UTF-8 keys are skipped (the runtime only sets UTF-8
/// key names).
fn daemon_single_turn_env_keys() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(key, _)| key.into_string().ok())
        .filter(|key| daemon_single_turn_env_key(key))
        .collect()
}

async fn daemon_start_unlocked(
    config: &dyn DaemonConfig,
    serve_args: &[OsString],
    control_token_env: Option<&str>,
    start_timeout: Duration,
    startup_summary: Option<&str>,
) -> Result<DaemonLifecycleResult> {
    let current_fingerprint = config.config_fingerprint()?;
    match probe_runtime(config).await {
        ProbeRuntime::Running(status) => {
            if status.home_dir != config.home_dir() {
                return Err(anyhow!(
                    "runtime is already running on the configured control surface for a different home: {}",
                    status.home_dir.display()
                ));
            }
            if status.config_fingerprint != current_fingerprint {
                let details = config.effective_config_mismatch_summary(&status);
                return Err(anyhow!(
                    "runtime is already running with a different effective config; use 'holon daemon restart' to replace it; differing config: {details}"
                ));
            }
            let observed_queue_degradation = status.startup_queue_failure.is_some();
            let mut status = daemon_status(config).await?;
            let queue_degraded = status.startup_queue_failure.is_some();
            if observed_queue_degradation && !queue_degraded {
                return Err(anyhow!(
                    "the queue-degraded runtime could not be confirmed; {}",
                    daemon_log_hint()
                ));
            }
            if !queue_degraded {
                status.message = "runtime is already running".into();
            }
            return Ok(DaemonLifecycleResult {
                ok: !queue_degraded,
                action: DaemonLifecycleAction::Start,
                process_created: false,
                status,
            });
        }
        ProbeRuntime::Stopped {
            occupied_socket: true,
        } => {
            return Err(anyhow!(
                "control socket {} is occupied by a non-Holon process",
                config.socket_path().display()
            ));
        }
        ProbeRuntime::Stopped {
            occupied_socket: false,
        } => {}
        ProbeRuntime::Unresponsive { details } => {
            return Err(anyhow!(
                "runtime is unresponsive during readiness probe: {details}; use explicit stop after confirming the runtime identity"
            ));
        }
        ProbeRuntime::Incompatible { details } => {
            return Err(anyhow!(
                "runtime is already running but incompatible with the daemon lifecycle contract: {details}; use explicit restart after stopping it"
            ));
        }
    }

    cleanup_daemon_state(config)?;
    fs::create_dir_all(config.run_dir())
        .with_context(|| format!("failed to create {}", config.run_dir().display()))?;
    let startup = crate::startup::StartupObservation::new();
    config.prepare_runtime_before_server(&startup)?;

    let log_path = daemon_paths(config).log_path;
    let log = holon_domain::private_fs::open_private_file(
        &log_path,
        holon_domain::private_fs::PrivateOpenMode::Append,
    )
    .with_context(|| format!("failed to open {}", log_path.display()))?;
    let log_err = log
        .try_clone()
        .with_context(|| format!("failed to clone {}", log_path.display()))?;
    let exe = std::env::current_exe().context("failed to resolve current holon executable")?;
    let mut command = Command::new(exe);
    command
        .arg("serve")
        .args(serve_args)
        .env(super::logging::DAEMON_LOG_PATH_ENV, &log_path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    let safe_serve_args = serve_args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    command.env(
        DAEMON_SERVE_ARGS_ENV,
        serde_json::to_string(&safe_serve_args)?,
    );
    if let Some(token) = control_token_env {
        command.env("HOLON_CONTROL_TOKEN", token);
    }
    command.env("HOLON_CONTROL_AUTH_MODE", config.control_auth_mode_env());
    command.env(PRE_SERVER_PREPARED_ENV, &startup.startup_id);
    for key in daemon_single_turn_env_keys() {
        command.env_remove(key);
    }
    if let Some(summary) = startup_summary {
        command.env(DAEMON_SERVE_RESOLUTION_ENV, summary);
    } else {
        command.env_remove(DAEMON_SERVE_RESOLUTION_ENV);
    }
    let mut child = command.spawn().context("failed to spawn 'holon serve'")?;

    let deadline = tokio::time::Instant::now() + start_timeout;
    loop {
        match probe_runtime(config).await {
            ProbeRuntime::Running(status)
                if status.healthy || status.startup_queue_failure.is_some() =>
            {
                let observed_queue_degradation = status.startup_queue_failure.is_some();
                if status.config_fingerprint != current_fingerprint {
                    let details = config.effective_config_mismatch_summary(&status);
                    best_effort_cleanup_spawned_start(config, &mut child).await;
                    let _ = persist_daemon_lifecycle_failure(
                        config,
                        &RuntimeFailureSummary {
                            occurred_at: Utc::now(),
                            summary: format!(
                                "daemon start failed because runtime reported a different effective config fingerprint: {details}"
                            ),
                            phase: RuntimeFailurePhase::Startup,
                            detail_hint: Some(daemon_log_hint()),
                            failure_artifact: None,
                            daemon_pid: None,
                        },
                    );
                    return Err(anyhow!(
                        "runtime started but reported a different effective config fingerprint; differing config: {details}; {}",
                        daemon_log_hint()
                    ));
                }
                if let Err(err) =
                    wait_for_startup_stability(config, &mut child, status.pid, &current_fingerprint)
                        .await
                {
                    best_effort_cleanup_spawned_start(config, &mut child).await;
                    let _ = persist_daemon_lifecycle_failure(
                        config,
                        &RuntimeFailureSummary {
                            occurred_at: Utc::now(),
                            summary: format!(
                                "daemon start failed during startup stabilization: {err}"
                            ),
                            phase: RuntimeFailurePhase::Startup,
                            detail_hint: Some(daemon_log_hint()),
                            failure_artifact: None,
                            daemon_pid: None,
                        },
                    );
                    return Err(anyhow!(
                        "daemon start failed during startup stabilization: {err}; {}",
                        daemon_log_hint()
                    ));
                }
                clear_persisted_daemon_lifecycle_failures(config)?;
                let status = daemon_status(config).await?;
                if observed_queue_degradation && status.startup_queue_failure.is_none() {
                    return Err(anyhow!(
                        "the queue-degraded runtime could not be confirmed after startup stabilization; {}",
                        daemon_log_hint()
                    ));
                }
                // Queue-degraded startup has finished. Keep control available
                // without claiming that the daemon can execute work.
                return Ok(DaemonLifecycleResult {
                    ok: status.startup_queue_failure.is_none(),
                    action: DaemonLifecycleAction::Start,
                    process_created: true,
                    status,
                });
            }
            ProbeRuntime::Running(_) => {}
            ProbeRuntime::Stopped { .. } => {}
            ProbeRuntime::Unresponsive { details } => {
                best_effort_cleanup_spawned_start(config, &mut child).await;
                let _ = persist_daemon_lifecycle_failure(
                    config,
                    &RuntimeFailureSummary {
                        occurred_at: Utc::now(),
                        summary: format!(
                            "daemon start failed because runtime became unresponsive during startup stabilization: {details}"
                        ),
                        phase: RuntimeFailurePhase::Startup,
                        detail_hint: Some(daemon_log_hint()),
                        failure_artifact: None,
                        daemon_pid: None,
                    },
                );
                return Err(anyhow!(
                    "runtime became unresponsive during startup stabilization: {details}"
                ));
            }
            ProbeRuntime::Incompatible { details } => {
                best_effort_cleanup_spawned_start(config, &mut child).await;
                let _ = persist_daemon_lifecycle_failure(
                    config,
                    &RuntimeFailureSummary {
                        occurred_at: Utc::now(),
                        summary: format!(
                            "daemon start failed because runtime reported an incompatible daemon lifecycle contract: {details}"
                        ),
                        phase: RuntimeFailurePhase::Startup,
                        detail_hint: Some(daemon_log_hint()),
                        failure_artifact: None,
                        daemon_pid: None,
                    },
                );
                return Err(anyhow!(
                    "runtime started but reported an incompatible daemon lifecycle contract: {details}; {}",
                    daemon_log_hint()
                ));
            }
        }

        if let Some(exit) = child.try_wait().context("failed to inspect child status")? {
            let details = read_daemon_log_excerpt(config);
            let _ = persist_daemon_lifecycle_failure(
                config,
                &RuntimeFailureSummary {
                    occurred_at: Utc::now(),
                    summary: format!("daemon failed to start; serve exited with status {exit}"),
                    phase: RuntimeFailurePhase::Startup,
                    detail_hint: Some(daemon_log_hint()),
                    failure_artifact: None,
                    daemon_pid: None,
                },
            );
            let _ = cleanup_daemon_state(config);
            return Err(anyhow!(
                "daemon failed to start; serve exited with status {exit}: {details}; {}",
                daemon_log_hint()
            ));
        }
        if tokio::time::Instant::now() >= deadline {
            best_effort_cleanup_spawned_start(config, &mut child).await;
            let _ = persist_daemon_lifecycle_failure(
                config,
                &RuntimeFailureSummary {
                    occurred_at: Utc::now(),
                    summary: format!(
                        "timed out waiting for healthy runtime on {} after {}s",
                        config.socket_path().display(),
                        start_timeout.as_secs()
                    ),
                    phase: RuntimeFailurePhase::Startup,
                    detail_hint: Some(daemon_log_hint()),
                    failure_artifact: None,
                    daemon_pid: None,
                },
            );
            return Err(anyhow!(
                "timed out waiting for healthy runtime on {} after {}s; {}",
                config.socket_path().display(),
                start_timeout.as_secs(),
                daemon_log_hint()
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn resolve_start_timeout(explicit_secs: Option<u64>) -> Result<Duration> {
    let secs = explicit_secs
        .or_else(|| {
            env::var(DAEMON_START_TIMEOUT_ENV)
                .ok()
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(DEFAULT_START_TIMEOUT.as_secs());
    if secs == 0 || secs > MAX_START_TIMEOUT_SECS {
        return Err(anyhow!(
            "daemon start timeout must be between 1 and {MAX_START_TIMEOUT_SECS} seconds"
        ));
    }
    Ok(Duration::from_secs(secs))
}

pub async fn daemon_stop(config: &dyn DaemonConfig) -> Result<DaemonLifecycleResult> {
    let _lock = lifecycle_lock(config).await?;
    persist_daemon_desired_running(config, false)?;
    let mut result = daemon_stop_unlocked(config).await?;
    result.status.desired_running = false;
    Ok(result)
}

pub async fn daemon_prepare_update(config: &dyn DaemonConfig) -> Result<DaemonLifecycleResult> {
    let _lock = lifecycle_lock(config).await?;
    let desired_running = load_daemon_desired_running(config)?.unwrap_or(false);
    let mut result = daemon_stop_unlocked(config).await?;
    result.action = DaemonLifecycleAction::PrepareUpdate;
    result.status.desired_running = desired_running;
    Ok(result)
}

async fn daemon_stop_unlocked(config: &dyn DaemonConfig) -> Result<DaemonLifecycleResult> {
    let stop_probe = probe_runtime(config).await;
    let before = daemon_status_from_probe(
        config,
        &stop_probe,
        desired_serve_status(config).ok().flatten(),
    )?;
    match &stop_probe {
        ProbeRuntime::Running(status)
            if status.home_dir != config.home_dir()
                || status.socket_path != config.socket_path() =>
        {
            return Err(anyhow!(
                "runtime belongs to a different home or control socket; refusing to stop it"
            ));
        }
        ProbeRuntime::Stopped {
            occupied_socket: true,
        } => {
            return Err(anyhow!(
                "control socket {} is occupied by a non-Holon process; refusing to clean it up",
                config.socket_path().display()
            ));
        }
        ProbeRuntime::Unresponsive { details } => {
            let _ = persist_daemon_lifecycle_failure(
                config,
                &RuntimeFailureSummary {
                    occurred_at: Utc::now(),
                    summary: format!(
                        "daemon stop refused because runtime was unresponsive during readiness probe: {details}"
                    ),
                    phase: RuntimeFailurePhase::Shutdown,
                    detail_hint: Some(daemon_log_hint()),
                    failure_artifact: None,
                    daemon_pid: None,
                },
            );
            return Err(anyhow!(
                "cannot stop runtime safely: readiness probe timed out or became unresponsive: {details}; refusing to clean it up"
            ));
        }
        ProbeRuntime::Incompatible { details } => {
            let _ = persist_daemon_lifecycle_failure(
                config,
                &RuntimeFailureSummary {
                    occurred_at: Utc::now(),
                    summary: format!(
                        "daemon stop failed because runtime was incompatible with the daemon lifecycle contract: {details}"
                    ),
                    phase: RuntimeFailurePhase::Shutdown,
                    detail_hint: Some(daemon_log_hint()),
                    failure_artifact: None,
                    daemon_pid: None,
                },
            );
            return Err(anyhow!(
                "cannot stop runtime: the control socket exists, but the status probe failed.\n\
\n\
This means the runtime cannot be safely controlled by the current `holon daemon` commands. \
The socket may belong to an incompatible or unresponsive runtime, or it may be a stale socket \
with no runtime currently serving it. Blindly stopping based on this state could leave the \
runtime in an inconsistent state.\n\
\n\
What you can do:\n\
  1. Run `holon daemon logs` to see recent runtime activity.\n\
  2. Run `holon daemon status` to see what is known about the runtime.\n\
  3. If the socket appears stale or the runtime is unresponsive, find its PID (from status or \
system tools) and terminate it directly if needed.\n\
  4. Then run `holon daemon start` to launch a compatible runtime.\n\
\n\
Probe error: {details}",
            ));
        }
        _ => {}
    }
    if before.state == DaemonLifecycleState::Stopped && before.stale_files.is_empty() {
        return Ok(DaemonLifecycleResult {
            ok: true,
            action: DaemonLifecycleAction::Stop,
            process_created: false,
            status: before,
        });
    }

    let shutdown_config = match &stop_probe {
        ProbeRuntime::Running(status) => config_for_runtime_status(config, status),
        _ => config.connection_config(),
    };
    let client = LocalClient::new(shutdown_config)?;
    let graceful = client.runtime_shutdown().await;
    if graceful.is_ok() && wait_for_shutdown(config, STOP_TIMEOUT).await.is_ok() {
        clear_persisted_daemon_lifecycle_failures(config)?;
        cleanup_daemon_state(config)?;
        return Ok(DaemonLifecycleResult {
            ok: true,
            action: DaemonLifecycleAction::Stop,
            process_created: false,
            status: stopped_status(config)?,
        });
    }

    #[cfg(unix)]
    {
        if let Some(pid) = before.pid {
            match send_signal(pid, 15, "-TERM")? {
                SignalOutcome::Delivered => {}
                SignalOutcome::PermissionDenied => {}
                SignalOutcome::MissingProcess => {
                    clear_persisted_daemon_lifecycle_failures(config)?;
                    cleanup_daemon_state(config)?;
                    return Ok(DaemonLifecycleResult {
                        ok: true,
                        action: DaemonLifecycleAction::Stop,
                        process_created: false,
                        status: stopped_status(config)?,
                    });
                }
            }
            if wait_for_shutdown(config, STOP_TIMEOUT).await.is_ok() {
                clear_persisted_daemon_lifecycle_failures(config)?;
                cleanup_daemon_state(config)?;
                return Ok(DaemonLifecycleResult {
                    ok: true,
                    action: DaemonLifecycleAction::Stop,
                    process_created: false,
                    status: stopped_status(config)?,
                });
            }
            match send_signal(pid, 9, "-KILL")? {
                SignalOutcome::Delivered | SignalOutcome::MissingProcess => {}
                SignalOutcome::PermissionDenied => {
                    // Neither TERM nor KILL could be delivered — the process
                    // may still be running, so don't delete state files.
                    return Err(anyhow!(
                        "cannot stop daemon PID {pid}: permission denied (TERM and KILL both failed); run as root or the process owner to stop this daemon"
                    ));
                }
            }
            if wait_for_shutdown(config, STOP_TIMEOUT).await.is_err() && pid_is_alive(pid) {
                // A KILL'd exit can race the final liveness probe on loaded
                // runners; zombies are already excluded by `pid_is_alive`.
                // Re-check once before declaring failure (#3844).
                tokio::time::sleep(Duration::from_millis(250)).await;
                if pid_is_alive(pid) {
                    return Err(anyhow!(
                        "cannot stop daemon PID {pid}: process is still running after TERM and KILL; state files were left intact"
                    ));
                }
            }
        }
    }

    clear_persisted_daemon_lifecycle_failures(config)?;
    cleanup_daemon_state(config)?;
    Ok(DaemonLifecycleResult {
        ok: true,
        action: DaemonLifecycleAction::Stop,
        process_created: false,
        status: stopped_status(config)?,
    })
}

fn config_for_runtime_status(
    config: &dyn DaemonConfig,
    status: &RuntimeStatusResponse,
) -> ConnectionConfig {
    let mut runtime_config = config.connection_config();
    runtime_config.home_dir = status.home_dir.clone();
    runtime_config.socket_path = status.socket_path.clone();
    runtime_config.http_addr = status.http_addr.clone();
    runtime_config
}

fn stopped_status(config: &dyn DaemonConfig) -> Result<DaemonStatusView> {
    // Invalid desired configuration must not prevent safe shutdown or update preparation.
    let desired_serve = desired_serve_status(config).ok().flatten();
    // Lifecycle status describes daemon lifecycle state only, so it reads the
    // bounded daemon-persisted failure file instead of the runtime DB. This
    // mirrors the stopped branch of `daemon_status_from_probe`; opening the DB
    // here raced the exiting runtime and surfaced raw `database is locked`
    // after a successful stop (#4497).
    let persisted = read_persisted_daemon_failure(config);
    Ok(DaemonStatusView {
        ok: true,
        state: DaemonLifecycleState::Stopped,
        healthy: false,
        home_dir: config.home_dir().to_owned(),
        socket_path: config.socket_path().to_owned(),
        http_addr: config.http_addr().to_owned(),
        web_url: web_url(config.http_addr()),
        product_version: None,
        control_protocol_version: None,
        lifecycle_owner: Some(DaemonLifecycleOwner::Standalone),
        executable_path: None,
        desired_running: load_daemon_desired_running(config)?.unwrap_or(false),
        desired_serve: desired_serve.clone(),
        pid: None,
        control_connectivity: false,
        runtime_config_fingerprint: None,
        config_fingerprint_match: None,
        activity: None,
        tunnel: None,
        last_failure_from_previous_run: persisted.failure.as_ref().map(|_| true),
        last_failure: persisted.failure,
        failure_diagnostics: Some(persisted.diagnostics),
        stale_files: stale_files(config),
        message: "runtime is not running".into(),
        startup: None,
        startup_queue_failure: None,
        exclusive_event_sources: None,
    })
}

pub async fn daemon_restart(
    config: &dyn DaemonConfig,
    serve_args: &[OsString],
    control_token_env: Option<&str>,
) -> Result<DaemonLifecycleResult> {
    daemon_restart_with_timeout(config, serve_args, control_token_env, None).await
}

pub async fn daemon_restart_with_timeout(
    config: &dyn DaemonConfig,
    serve_args: &[OsString],
    control_token_env: Option<&str>,
    start_timeout_secs: Option<u64>,
) -> Result<DaemonLifecycleResult> {
    let _lock = lifecycle_lock(config).await?;
    persist_daemon_desired_running(config, true)?;
    match probe_runtime(config).await {
        ProbeRuntime::Incompatible { details } => {
            replace_incompatible_runtime_unlocked(config, &details).await?;
        }
        _ => {
            let _ = daemon_stop_unlocked(config).await?;
        }
    }
    let start_timeout = resolve_start_timeout(start_timeout_secs)?;
    let mut started =
        daemon_start_unlocked(config, serve_args, control_token_env, start_timeout, None).await?;
    started.status.desired_running = true;
    Ok(DaemonLifecycleResult {
        ok: started.ok,
        action: DaemonLifecycleAction::Restart,
        process_created: started.process_created,
        status: started.status,
    })
}

async fn replace_incompatible_runtime_unlocked(
    config: &dyn DaemonConfig,
    details: &str,
) -> Result<()> {
    let metadata = load_daemon_metadata(config)?.ok_or_else(|| {
        anyhow!("cannot replace incompatible runtime because daemon metadata is missing: {details}")
    })?;
    validate_incompatible_runtime_identity(config, &metadata)?;

    match send_signal(metadata.pid, 15, "-TERM")? {
        SignalOutcome::Delivered => {}
        SignalOutcome::MissingProcess => {
            cleanup_daemon_state(config)?;
            return Ok(());
        }
        SignalOutcome::PermissionDenied => {
            return Err(anyhow!(
                "cannot replace incompatible Holon runtime PID {}: permission denied",
                metadata.pid
            ));
        }
    }

    if wait_for_pid_exit(metadata.pid, STOP_TIMEOUT).await.is_err() {
        match send_signal(metadata.pid, 9, "-KILL")? {
            SignalOutcome::Delivered | SignalOutcome::MissingProcess => {}
            SignalOutcome::PermissionDenied => {
                return Err(anyhow!(
                    "cannot replace incompatible Holon runtime PID {}: permission denied",
                    metadata.pid
                ));
            }
        }
        wait_for_pid_exit(metadata.pid, STOP_TIMEOUT).await?;
    }

    clear_persisted_daemon_lifecycle_failures(config)?;
    cleanup_daemon_state(config)
}

fn validate_incompatible_runtime_identity(
    config: &dyn DaemonConfig,
    metadata: &RuntimeServiceMetadata,
) -> Result<()> {
    let actual_executable = process_executable_path(metadata.pid).with_context(|| {
        format!(
            "failed to identify incompatible runtime PID {}",
            metadata.pid
        )
    })?;
    validate_incompatible_runtime_identity_with_executable(config, metadata, &actual_executable)
}

pub(crate) fn validate_incompatible_runtime_identity_with_executable(
    config: &dyn DaemonConfig,
    metadata: &RuntimeServiceMetadata,
    actual_executable: &Path,
) -> Result<()> {
    if metadata.home_dir != config.home_dir() || metadata.socket_path != config.socket_path() {
        return Err(anyhow!(
            "refusing to replace incompatible runtime PID {} because its recorded home or control socket does not match the current configuration",
            metadata.pid
        ));
    }

    let pid_path = daemon_paths(config).pid_path;
    let recorded_pid = fs::read_to_string(&pid_path)
        .with_context(|| format!("failed to read {}", pid_path.display()))?
        .trim()
        .parse::<u32>()
        .with_context(|| format!("failed to decode {}", pid_path.display()))?;
    if recorded_pid != metadata.pid {
        return Err(anyhow!(
            "refusing to replace incompatible runtime because {} records PID {}, but daemon metadata records PID {}",
            pid_path.display(),
            recorded_pid,
            metadata.pid
        ));
    }

    if actual_executable.file_name() != Some(OsStr::new("holon")) {
        return Err(anyhow!(
            "refusing to replace incompatible runtime PID {} because its executable is {}",
            metadata.pid,
            actual_executable.display()
        ));
    }
    if !metadata.executable_path.as_os_str().is_empty()
        && !paths_refer_to_same_file(actual_executable, &metadata.executable_path)
    {
        return Err(anyhow!(
            "refusing to replace incompatible runtime PID {} because its executable {} does not match recorded executable {}",
            metadata.pid,
            actual_executable.display(),
            metadata.executable_path.display()
        ));
    }
    Ok(())
}

fn paths_refer_to_same_file(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

async fn wait_for_pid_exit(pid: u32, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    while pid_is_alive(pid) {
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!(
                "timed out waiting for Holon runtime PID {pid} to exit"
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn process_executable_path(pid: u32) -> Result<PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe"))
        .with_context(|| format!("failed to read /proc/{pid}/exe"))
}

#[cfg(target_os = "macos")]
fn process_executable_path(pid: u32) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    #[link(name = "proc")]
    unsafe extern "C" {
        fn proc_pidpath(pid: i32, buffer: *mut libc::c_void, buffersize: u32) -> i32;
    }

    let mut buffer = vec![0_u8; PROC_PIDPATHINFO_MAXSIZE];
    let length =
        unsafe { proc_pidpath(pid as i32, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        return Err(std::io::Error::last_os_error()).context("proc_pidpath failed");
    }
    buffer.truncate(length as usize);
    Ok(PathBuf::from(OsString::from_vec(buffer)))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn process_executable_path(_pid: u32) -> Result<PathBuf> {
    Err(anyhow!(
        "safe incompatible-runtime replacement is not supported on this platform"
    ))
}

#[cfg(not(unix))]
fn process_executable_path(_pid: u32) -> Result<PathBuf> {
    Err(anyhow!(
        "safe incompatible-runtime replacement is not supported on this platform"
    ))
}

pub async fn ensure_serve_preflight(config: &dyn DaemonConfig) -> Result<()> {
    let fingerprint = config.config_fingerprint()?;
    match probe_runtime(config).await {
        ProbeRuntime::Running(status) => {
            if status.home_dir != config.home_dir() {
                return Err(anyhow!(
                    "runtime is already running on the configured control surface for a different home: {}",
                    status.home_dir.display()
                ));
            }
            if status.config_fingerprint == fingerprint {
                return Err(anyhow!(
                    "runtime is already running for {}; use 'holon daemon status' to inspect it",
                    config.home_dir().display()
                ));
            }
            let details = config.effective_config_mismatch_summary(&status);
            return Err(anyhow!(
                "runtime is already running with a different effective config; stop or restart it explicitly; differing config: {details}"
            ));
        }
        ProbeRuntime::Stopped {
            occupied_socket: true,
        } if recorded_daemon_process_is_missing(config)? => {
            cleanup_daemon_state(config)?;
            Ok(())
        }
        ProbeRuntime::Stopped {
            occupied_socket: true,
        } => Err(anyhow!(
            "control socket {} is occupied by a non-Holon process",
            config.socket_path().display()
        )),
        ProbeRuntime::Stopped {
            occupied_socket: false,
        } => {
            cleanup_daemon_state(config)?;
            Ok(())
        }
        ProbeRuntime::Unresponsive { details } => Err(anyhow!(
            "runtime is unresponsive during daemon serve preflight: {details}; refusing to clean up the control socket"
        )),
        ProbeRuntime::Incompatible { details } => Err(anyhow!(
            "runtime is already running but incompatible with the daemon lifecycle contract: {details}; stop or restart it explicitly"
        )),
    }
}

#[cfg(unix)]
fn recorded_daemon_process_is_missing(config: &dyn DaemonConfig) -> Result<bool> {
    let Some(metadata) = load_daemon_metadata(config)? else {
        return Ok(false);
    };
    Ok(matches!(
        send_signal(metadata.pid, 0, "0")?,
        SignalOutcome::MissingProcess
    ))
}

#[cfg(not(unix))]
fn recorded_daemon_process_is_missing(_config: &dyn DaemonConfig) -> Result<bool> {
    Ok(false)
}

async fn best_effort_cleanup_spawned_start(config: &dyn DaemonConfig, child: &mut Child) {
    let child_pid = child.id();
    match probe_runtime(config).await {
        ProbeRuntime::Running(status) => {
            if status.pid == child_pid {
                if let Ok(client) = LocalClient::new(config.connection_config()) {
                    let _ = client.runtime_shutdown().await;
                    let _ = wait_for_shutdown(config, Duration::from_secs(2)).await;
                }
                if let Ok(None) = child.try_wait() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = cleanup_daemon_state(config);
                return;
            }

            if let Ok(None) = child.try_wait() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return;
        }
        ProbeRuntime::Incompatible { .. } => {
            if let Ok(client) = LocalClient::new(config.connection_config()) {
                let _ = client.runtime_shutdown().await;
                let _ = wait_for_shutdown(config, Duration::from_secs(2)).await;
            }
            if let Ok(None) = child.try_wait() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = cleanup_daemon_state(config);
            return;
        }
        ProbeRuntime::Stopped { occupied_socket } => {
            if occupied_socket {
                if let Ok(None) = child.try_wait() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return;
            }
        }
        ProbeRuntime::Unresponsive { .. } => {
            if let Ok(None) = child.try_wait() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return;
        }
    }

    if let Ok(None) = child.try_wait() {
        let _ = child.kill();
        let _ = child.wait();
    }

    let _ = cleanup_daemon_state(config);
}

async fn wait_for_startup_stability(
    config: &dyn DaemonConfig,
    child: &mut Child,
    expected_pid: u32,
    expected_fingerprint: &str,
) -> Result<()> {
    wait_for_startup_stability_with_probe(config, child, expected_pid, expected_fingerprint, || {
        probe_runtime(config)
    })
    .await
}

pub(crate) async fn wait_for_startup_stability_with_probe<F, Fut>(
    config: &dyn DaemonConfig,
    child: &mut Child,
    expected_pid: u32,
    expected_fingerprint: &str,
    mut probe: F,
) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ProbeRuntime>,
{
    let deadline = tokio::time::Instant::now() + START_STABILITY_WINDOW;
    loop {
        if let Some(exit) = child.try_wait().context("failed to inspect child status")? {
            return Err(anyhow!(
                "serve exited with status {exit} before the startup stability window completed"
            ));
        }

        match probe().await {
            ProbeRuntime::Running(status) => {
                if status.pid != expected_pid {
                    return Err(anyhow!(
                        "runtime pid changed during startup stabilization: expected {expected_pid}, got {}",
                        status.pid
                    ));
                }
                if status.config_fingerprint != expected_fingerprint {
                    let details = config.effective_config_mismatch_summary(&status);
                    return Err(anyhow!(
                        "runtime config fingerprint changed during startup stabilization; differing config: {details}"
                    ));
                }
            }
            ProbeRuntime::Stopped { occupied_socket } => {
                if occupied_socket && tokio::time::Instant::now() >= deadline {
                    return Ok(());
                }
                if should_retry_startup_stability_probe(occupied_socket, deadline) {
                    tokio::time::sleep(POLL_INTERVAL).await;
                    continue;
                }
                return Err(anyhow!(
                    "runtime became unreachable during startup stabilization{}",
                    if occupied_socket {
                        "; control socket remained occupied"
                    } else {
                        ""
                    }
                ));
            }
            ProbeRuntime::Unresponsive { details } => {
                return Err(anyhow!(
                    "runtime became unresponsive during startup stabilization: {details}"
                ));
            }
            ProbeRuntime::Incompatible { details } => {
                return Err(anyhow!(
                    "runtime became incompatible during startup stabilization: {details}"
                ));
            }
        }

        if tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

pub(crate) fn should_retry_startup_stability_probe(
    occupied_socket: bool,
    deadline: tokio::time::Instant,
) -> bool {
    occupied_socket && tokio::time::Instant::now() < deadline
}

async fn wait_for_shutdown(config: &dyn DaemonConfig, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match probe_runtime(config).await {
            ProbeRuntime::Running(_) => {}
            ProbeRuntime::Stopped { .. } => return Ok(()),
            ProbeRuntime::Unresponsive { details } => {
                return Err(anyhow!(
                    "runtime remained reachable but unresponsive during shutdown: {details}"
                ));
            }
            ProbeRuntime::Incompatible { details } => {
                return Err(anyhow!(
                    "runtime remained reachable but incompatible during shutdown: {details}"
                ));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!("timed out waiting for runtime shutdown"));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignalOutcome {
    Delivered,
    MissingProcess,
    PermissionDenied,
}

#[cfg(unix)]
fn send_signal(pid: u32, signal: i32, signal_name: &str) -> Result<SignalOutcome> {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }

    const ESRCH: i32 = 3;
    const EPERM: i32 = 1;
    let result = unsafe { kill(pid as i32, signal) };
    if result == 0 {
        return Ok(SignalOutcome::Delivered);
    }

    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(ESRCH) {
        return Ok(SignalOutcome::MissingProcess);
    }
    if err.raw_os_error() == Some(EPERM) {
        return Ok(SignalOutcome::PermissionDenied);
    }
    Err(anyhow!("kill {signal_name} {pid} failed: {err}"))
}

#[derive(Debug)]
pub(crate) enum ProbeRuntime {
    Running(Box<RuntimeStatusResponse>),
    Stopped { occupied_socket: bool },
    Unresponsive { details: String },
    Incompatible { details: String },
}

pub(crate) async fn probe_runtime(config: &dyn DaemonConfig) -> ProbeRuntime {
    probe_runtime_with_timeout(config, UNIX_PROBE_TIMEOUT).await
}

pub(crate) async fn probe_runtime_with_timeout(
    config: &dyn DaemonConfig,
    probe_timeout: Duration,
) -> ProbeRuntime {
    probe_runtime_with_detail(config, probe_timeout, None, false).await
}

pub(crate) async fn probe_runtime_for_logs(config: &dyn DaemonConfig) -> ProbeRuntime {
    probe_runtime_with_detail(config, UNIX_PROBE_TIMEOUT, None, true).await
}

async fn probe_runtime_with_detail(
    config: &dyn DaemonConfig,
    probe_timeout: Duration,
    invalid_count: Option<&mut bool>,
    require_live_identity: bool,
) -> ProbeRuntime {
    // One absolute deadline shared by every probe step, including optional
    // unix activity enrichment, the metadata identity check and TCP fallback.
    // Only the unix readiness probe reports Unresponsive on budget
    // exhaustion: a socket file is positive evidence of a control surface.
    // The TCP fallback has no such evidence, so it stays bounded but reports
    // Stopped; the eventual bind attempt arbitrates the address.
    let deadline = tokio::time::Instant::now() + probe_timeout;
    let remaining = || deadline.saturating_duration_since(tokio::time::Instant::now());
    #[cfg(not(unix))]
    let _ = invalid_count;
    #[cfg(unix)]
    if config.socket_path().exists() {
        if let Ok(metadata) = fs::symlink_metadata(config.socket_path()) {
            if !metadata.file_type().is_socket() {
                return ProbeRuntime::Stopped {
                    occupied_socket: false,
                };
            }
        }
        let client = match LocalClient::new(config.connection_config()) {
            Ok(client) => client,
            Err(_) => {
                return ProbeRuntime::Stopped {
                    occupied_socket: false,
                }
            }
        };
        match tokio::time::timeout(remaining(), client.runtime_readiness_unix_only()).await {
            Ok(Ok(status)) => {
                let mut probe = compatible_runtime(status);
                if let Some(invalid_count) = invalid_count {
                    if let ProbeRuntime::Running(status) = &mut probe {
                        status.activity = None;
                        if status.healthy {
                            match read_unix_status_activity(&client, status, deadline).await {
                                Some(DaemonStatusActivity::Summary(activity)) => {
                                    status.activity = Some(activity);
                                }
                                Some(DaemonStatusActivity::InvalidQuarantineCount {}) => {
                                    *invalid_count = true;
                                }
                                None => {}
                            }
                        }
                    }
                }
                return probe;
            }
            Ok(Err(err)) => {
                return match unix_probe_stopped_socket_occupancy(err.root_cause()) {
                    Some(occupied_socket) => {
                        if !occupied_socket {
                            if let Some(probe) =
                                probe_if_metadata_pid_alive(config, deadline, require_live_identity)
                                    .await
                            {
                                return probe;
                            }
                        }
                        ProbeRuntime::Stopped { occupied_socket }
                    }
                    None => ProbeRuntime::Incompatible {
                        details: err.to_string(),
                    },
                };
            }
            Err(_) => {
                return ProbeRuntime::Unresponsive {
                    details: format!(
                        "unix readiness probe timed out after shared probe budget of {probe_timeout:?}"
                    ),
                };
            }
        }
    }

    // Fallback: when the unix socket is missing but the PID file records a
    // live process, the daemon is still running (the socket may have been
    // removed externally — see https://github.com/holon-run/holon/issues/1448).
    if let Some(probe) = probe_if_metadata_pid_alive(config, deadline, require_live_identity).await
    {
        return probe;
    }

    let client = match LocalClient::new(config.connection_config()) {
        Ok(client) => client,
        Err(_) => {
            return ProbeRuntime::Stopped {
                occupied_socket: false,
            }
        }
    };
    let remaining_budget = remaining();
    match tokio::time::timeout(remaining_budget, client.runtime_readiness()).await {
        Ok(Ok(status)) => compatible_runtime(status),
        // A TCP endpoint that errors or stays silent within the shared budget
        // gives no evidence of this runtime; the bind attempt stays the
        // authoritative arbiter for the address.
        _ => ProbeRuntime::Stopped {
            occupied_socket: false,
        },
    }
}

#[cfg(unix)]
async fn read_unix_status_activity(
    client: &LocalClient,
    readiness: &RuntimeStatusResponse,
    deadline: tokio::time::Instant,
) -> Option<DaemonStatusActivity> {
    let (detail, activity) = tokio::time::timeout_at(deadline, client.runtime_status_unix_only())
        .await
        .ok()?
        .ok()?;
    // Keep readiness authoritative; a restart may race the two requests.
    if !detail.healthy || detail.pid != readiness.pid || detail.started_at != readiness.started_at {
        return None;
    }
    let activity = activity?;
    if activity["quarantined_agent_count"]
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())
        .is_none()
    {
        return Some(DaemonStatusActivity::InvalidQuarantineCount {});
    }
    serde_json::from_value(activity)
        .ok()
        .map(DaemonStatusActivity::Summary)
}

async fn probe_if_metadata_pid_alive(
    config: &dyn DaemonConfig,
    deadline: tokio::time::Instant,
    require_live_identity: bool,
) -> Option<ProbeRuntime> {
    let Ok(Some(metadata)) = load_daemon_metadata(config) else {
        return None;
    };
    // A recorded pid that equals this process cannot name another running
    // daemon; the run files must be residue from an earlier incarnation.
    // Inside a container the daemon is PID 1 and records pid 1, so after a
    // container restart the new PID 1 is this very process: `pid_is_alive`
    // would otherwise keep reporting the stale run files as a live runtime and
    // block self-healing (#4468).
    if metadata.pid == std::process::id() {
        return None;
    }
    if !pid_is_alive(metadata.pid) {
        return None;
    }
    // Try TCP as a secondary probe, but only trust a response that identifies
    // the daemon recorded in metadata.
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if let Ok(client) = LocalClient::new(config.connection_config()) {
        if !remaining.is_zero() {
            if let Ok(Ok(status)) =
                tokio::time::timeout(remaining, client.runtime_readiness()).await
            {
                if runtime_status_matches_metadata(&status, &metadata) {
                    return Some(compatible_runtime(status));
                }
            }
        }
    }
    if require_live_identity {
        return Some(ProbeRuntime::Unresponsive {
            details: "live PID has no independently verified daemon identity".into(),
        });
    }
    // TCP readiness failed or reached a different runtime; report Running with
    // metadata so callers keep the recorded daemon process as the lifecycle
    // anchor.
    Some(compatible_runtime(status_from_metadata(metadata)))
}

fn compatible_runtime(status: RuntimeStatusResponse) -> ProbeRuntime {
    if status.control_protocol_version != DAEMON_CONTROL_PROTOCOL_VERSION {
        return ProbeRuntime::Incompatible {
            details: format!(
                "control protocol version {} is incompatible with client version {}",
                status.control_protocol_version, DAEMON_CONTROL_PROTOCOL_VERSION
            ),
        };
    }
    ProbeRuntime::Running(Box::new(status))
}

pub(crate) fn runtime_status_matches_metadata(
    status: &RuntimeStatusResponse,
    metadata: &RuntimeServiceMetadata,
) -> bool {
    status.pid == metadata.pid
        && status.home_dir == metadata.home_dir
        && status.socket_path == metadata.socket_path
        && status.config_fingerprint == metadata.config_fingerprint
}

fn status_from_metadata(metadata: RuntimeServiceMetadata) -> RuntimeStatusResponse {
    RuntimeStatusResponse {
        ok: true,
        healthy: false,
        home_dir: metadata.home_dir,
        socket_path: metadata.socket_path,
        http_addr: metadata.http_addr,
        pid: metadata.pid,
        started_at: metadata.started_at,
        config_fingerprint: metadata.config_fingerprint,
        product_version: metadata.product_version,
        control_protocol_version: metadata.control_protocol_version,
        lifecycle_owner: metadata.lifecycle_owner,
        executable_path: metadata.executable_path,
        activity: None,
        tunnel: None,
        startup_surface: None,
        runtime_surface: None,
        last_failure_from_previous_run: None,
        last_failure: None,
        runtime_db_protection: None,
        startup_queue_failure: None,
        startup: None,
        disk_monitor: None,
        exclusive_event_sources: None,
    }
}

#[cfg(unix)]
fn unix_probe_stopped_socket_occupancy(root: &(dyn std::error::Error + 'static)) -> Option<bool> {
    if let Some(io_error) = root.downcast_ref::<std::io::Error>() {
        return Some(!matches!(
            io_error.kind(),
            ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionAborted
                | ErrorKind::ConnectionReset
                | ErrorKind::NotFound
        ));
    }
    None
}

/// Check whether a process with the given PID is still alive.
///
/// A process that already exited but was not reaped yet (a zombie) counts as
/// not alive: `kill(pid, 0)` still succeeds for zombies, which made the stop
/// path report the daemon as still running on loaded runners where reaping
/// lags behind process exit (#3844).
pub(crate) fn pid_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        match send_signal(pid, 0, "0") {
            Ok(SignalOutcome::Delivered) | Ok(SignalOutcome::PermissionDenied) => {
                !process_has_exited(pid)
            }
            Ok(SignalOutcome::MissingProcess) => false,
            // Conservative: on unknown error assume the process may still exist.
            Err(_) => true,
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Report whether `/proc/<pid>/stat` shows the process already exited (state
/// `Z` zombie or `X` dead). Returns false when the state cannot be read, so
/// the signal-based verdict from `pid_is_alive` is preserved.
#[cfg(target_os = "linux")]
fn process_has_exited(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => matches!(proc_stat_state(&stat), Some("Z") | Some("X")),
        Err(_) => false,
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_has_exited(_pid: u32) -> bool {
    // No /proc on this platform; keep the signal-based liveness verdict.
    false
}

/// Extract the process state field from a `/proc/<pid>/stat` line. `comm` is
/// parenthesized and may itself contain spaces and parentheses, so parsing
/// starts after the last `)`.
#[cfg(target_os = "linux")]
pub(crate) fn proc_stat_state(stat: &str) -> Option<&str> {
    let after_comm = stat.rfind(')')?;
    stat[after_comm + 1..].split_whitespace().next()
}

#[cfg(test)]
mod env_isolation_tests {
    use super::*;

    /// `holon daemon start/restart` must not bake single-turn variables into
    /// the long-lived `holon serve` child (#4937 AC4).
    #[test]
    fn daemon_launch_strips_single_turn_env_keys_only() {
        let vars = vec![
            ("HOLON_AGENT_HOME".to_string(), "/agent/home".to_string()),
            ("HOLON_RUNTIME".to_string(), "1".to_string()),
            (
                "HOLON_CALLER_AGENT_ID".to_string(),
                "other-agent".to_string(),
            ),
            (
                "HOLON_CALLER_SOURCE_WORK_ITEM_ID".to_string(),
                "work_123".to_string(),
            ),
            (
                "HOLON_EXTERNAL_TRIGGER_URL".to_string(),
                "http://127.0.0.1/trigger".to_string(),
            ),
            // Legitimate serve-environment links stay inherited.
            (
                "HOLON_CONTROL_TOKEN".to_string(),
                "control-token".to_string(),
            ),
            ("HOLON_CONTROL_AUTH_MODE".to_string(), "token".to_string()),
            ("HOLON_AGENT_ID".to_string(), "default-agent".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ];

        let mut stripped = daemon_single_turn_env_keys_from(vars);
        stripped.sort();
        assert_eq!(
            stripped,
            vec![
                "HOLON_AGENT_HOME".to_string(),
                "HOLON_CALLER_AGENT_ID".to_string(),
                "HOLON_CALLER_SOURCE_WORK_ITEM_ID".to_string(),
                "HOLON_EXTERNAL_TRIGGER_URL".to_string(),
                "HOLON_RUNTIME".to_string(),
            ],
            "single-turn keys must be stripped, keep control-plane and explicit-agent keys"
        );
    }
}
