pub use holon_client::wire::DaemonLifecycleOwner;

use std::{
    fs,
    io::{ErrorKind, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use holon_client::wire::RuntimeStartupQueueFailure;
use holon_domain::{RuntimeFailurePhase, RuntimeFailureSummary};
use serde::{Deserialize, Serialize};

use crate::DaemonConfig;

use super::{
    DaemonServeProfile, RuntimeActivitySummary, RuntimeServiceMetadata, RuntimeStartupProgress,
};

pub(crate) const DAEMON_LOG_TAIL_READ_BYTE_LIMIT: usize = 128 * 1024;
pub(crate) const DAEMON_LOG_TAIL_LINE_CHAR_LIMIT: usize = 8 * 1024;
const DAEMON_LOG_TAIL_READ_CHUNK_SIZE: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonLifecycleAction {
    Start,
    Stop,
    Restart,
    PrepareUpdate,
    Status,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonLifecycleState {
    Running,
    Degraded,
    Stopped,
    Stale,
    Unresponsive,
    VersionMismatch,
}

/// Scope of the failure diagnostics attached to `holon daemon status`.
///
/// The default status path reports only failures the daemon persisted locally;
/// it never scans the runtime DB or agent directories.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonFailureDiagnosticsScope {
    PersistedDaemonOnly,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonFailureDiagnosticsStatus {
    Available,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonFailureDiagnosticsUnavailableReason {
    ReadError,
    InvalidData,
    TooLarge,
    NotRegularFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonFailureDiagnostics {
    pub scope: DaemonFailureDiagnosticsScope,
    pub status: DaemonFailureDiagnosticsStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<DaemonFailureDiagnosticsUnavailableReason>,
}

impl DaemonFailureDiagnostics {
    fn persisted_daemon_only(
        status: DaemonFailureDiagnosticsStatus,
        reason: Option<DaemonFailureDiagnosticsUnavailableReason>,
    ) -> Self {
        Self {
            scope: DaemonFailureDiagnosticsScope::PersistedDaemonOnly,
            status,
            reason,
        }
    }
}

/// Result of the bounded read of the daemon-persisted failure summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PersistedDaemonFailure {
    pub failure: Option<RuntimeFailureSummary>,
    pub diagnostics: DaemonFailureDiagnostics,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum DaemonDesiredServe {
    Profile {
        #[serde(flatten)]
        profile: DaemonServeProfile,
    },
    Legacy {
        listen: String,
    },
    Defaults,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum DaemonStatusActivity {
    Summary(RuntimeActivitySummary),
    /// Activity was present, but its quarantine count cannot be verified.
    InvalidQuarantineCount {},
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonStatusView {
    pub ok: bool,
    pub state: DaemonLifecycleState,
    pub healthy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<crate::cloudflare_tunnel::TunnelStatus>,
    pub home_dir: PathBuf,
    pub socket_path: PathBuf,
    pub http_addr: String,
    pub web_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_protocol_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle_owner: Option<DaemonLifecycleOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_path: Option<PathBuf>,
    pub desired_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desired_serve: Option<DaemonDesiredServe>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub control_connectivity: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_config_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_fingerprint_match: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<DaemonStatusActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<RuntimeFailureSummary>,
    /// Whether `last_failure` belongs to an earlier daemon generation than the
    /// one answering this status query. Absent when no failure is reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_from_previous_run: Option<bool>,
    /// Coverage of `last_failure` on the default status path: persisted
    /// daemon-side summaries only. Absent on lifecycle views that do not read
    /// the persisted diagnostics source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_diagnostics: Option<DaemonFailureDiagnostics>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_files: Vec<PathBuf>,
    pub message: String,
    /// Structured startup phase/progress reported by a starting runtime.
    /// Present only while the listen-first startup window is open (#4713).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup: Option<RuntimeStartupProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_queue_failure: Option<RuntimeStartupQueueFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonLifecycleResult {
    pub ok: bool,
    pub action: DaemonLifecycleAction,
    #[serde(default)]
    pub process_created: bool,
    #[serde(flatten)]
    pub status: DaemonStatusView,
}

#[derive(Debug, Clone)]
pub struct DaemonPaths {
    pub run_dir: PathBuf,
    pub socket_path: PathBuf,
    pub pid_path: PathBuf,
    pub metadata_path: PathBuf,
    pub log_path: PathBuf,
    pub last_failure_path: PathBuf,
    pub startup_failure_path: PathBuf,
    pub shutdown_failure_path: PathBuf,
    pub lifecycle_lock_path: PathBuf,
    pub desired_state_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonLogsView {
    pub ok: bool,
    pub log_path: PathBuf,
    pub metadata_path: PathBuf,
    pub last_failure_path: PathBuf,
    pub startup_failure_path: PathBuf,
    pub shutdown_failure_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_metadata: Option<RuntimeServiceMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<RuntimeFailureSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_failure: Option<RuntimeFailureSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shutdown_failure: Option<RuntimeFailureSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_health: Option<super::logging::DaemonLogHealth>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tail: Vec<String>,
    pub message: String,
}

pub fn daemon_paths(config: &dyn DaemonConfig) -> DaemonPaths {
    let run_dir = config.run_dir();
    DaemonPaths {
        run_dir: run_dir.clone(),
        socket_path: config.socket_path().to_owned(),
        pid_path: run_dir.join("holon.pid"),
        metadata_path: run_dir.join("daemon.json"),
        log_path: run_dir.join("daemon.log"),
        last_failure_path: run_dir.join("last_failure.json"),
        startup_failure_path: run_dir.join("startup_failure.json"),
        shutdown_failure_path: run_dir.join("shutdown_failure.json"),
        lifecycle_lock_path: run_dir.join("lifecycle.lock"),
        desired_state_path: run_dir.join("desired_state.json"),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct DaemonDesiredState {
    desired_running: bool,
}

pub(crate) fn load_daemon_desired_running(config: &dyn DaemonConfig) -> Result<Option<bool>> {
    let path = daemon_paths(config).desired_state_path;
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let state: DaemonDesiredState = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to decode {}", path.display()))?;
    Ok(Some(state.desired_running))
}

pub(crate) fn persist_daemon_desired_running(
    config: &dyn DaemonConfig,
    desired_running: bool,
) -> Result<()> {
    let paths = daemon_paths(config);
    fs::create_dir_all(&paths.run_dir)
        .with_context(|| format!("failed to create {}", paths.run_dir.display()))?;
    let temporary_path = paths
        .run_dir
        .join(format!("desired_state.{}.tmp", std::process::id()));
    let encoded = serde_json::to_vec_pretty(&DaemonDesiredState { desired_running })?;
    fs::write(&temporary_path, encoded)
        .with_context(|| format!("failed to write {}", temporary_path.display()))?;
    fs::rename(&temporary_path, &paths.desired_state_path).with_context(|| {
        format!(
            "failed to replace {} with {}",
            paths.desired_state_path.display(),
            temporary_path.display()
        )
    })?;
    Ok(())
}

pub(crate) fn daemon_log_hint() -> String {
    "run `holon daemon logs` for details".into()
}

pub fn merge_latest_failure(
    left: Option<RuntimeFailureSummary>,
    right: Option<RuntimeFailureSummary>,
) -> Option<RuntimeFailureSummary> {
    match (left, right) {
        (Some(left), Some(right)) => {
            if left.occurred_at >= right.occurred_at {
                Some(left)
            } else {
                Some(right)
            }
        }
        (Some(left), None) => Some(left),
        (None, Some(right)) => Some(right),
        (None, None) => None,
    }
}

pub fn load_daemon_metadata(config: &dyn DaemonConfig) -> Result<Option<RuntimeServiceMetadata>> {
    let path = daemon_paths(config).metadata_path;
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let metadata = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to decode {}", path.display()))?;
    Ok(Some(metadata))
}

pub fn load_last_runtime_failure(
    config: &dyn DaemonConfig,
) -> Result<Option<RuntimeFailureSummary>> {
    let path = daemon_paths(config).last_failure_path;
    if !path.exists() {
        return Ok(None);
    }
    load_runtime_failure_file(&path)
}

/// Upper bound for reading the daemon-persisted failure summary. Oversized or
/// unreadable files are reported as unavailable instead of being truncated or
/// silently treated as "no failure".
const PERSISTED_FAILURE_READ_LIMIT: u64 = 64 * 1024;

/// Bounded read of the daemon-persisted failure summary (`last_failure.json`).
///
/// This never opens the runtime DB, so lock contention cannot stall the default
/// `holon daemon status` path. A missing file is an available empty source.
pub(crate) fn read_persisted_daemon_failure(config: &dyn DaemonConfig) -> PersistedDaemonFailure {
    let path = daemon_paths(config).last_failure_path;
    let unavailable = |reason| PersistedDaemonFailure {
        failure: None,
        diagnostics: DaemonFailureDiagnostics::persisted_daemon_only(
            DaemonFailureDiagnosticsStatus::Unavailable,
            Some(reason),
        ),
    };
    if !path.exists() {
        return PersistedDaemonFailure {
            failure: None,
            diagnostics: DaemonFailureDiagnostics::persisted_daemon_only(
                DaemonFailureDiagnosticsStatus::Available,
                None,
            ),
        };
    }
    let Ok(metadata) = fs::metadata(&path) else {
        return unavailable(DaemonFailureDiagnosticsUnavailableReason::ReadError);
    };
    if !metadata.is_file() {
        return unavailable(DaemonFailureDiagnosticsUnavailableReason::NotRegularFile);
    }
    if metadata.len() > PERSISTED_FAILURE_READ_LIMIT {
        return unavailable(DaemonFailureDiagnosticsUnavailableReason::TooLarge);
    }
    let Ok(file) = fs::File::open(&path) else {
        return unavailable(DaemonFailureDiagnosticsUnavailableReason::ReadError);
    };
    // Read one byte past the limit so growth between the metadata check and
    // the read is still classified as too_large instead of being truncated.
    let mut bytes = Vec::new();
    let read = file
        .take(PERSISTED_FAILURE_READ_LIMIT + 1)
        .read_to_end(&mut bytes);
    if read.is_err() {
        return unavailable(DaemonFailureDiagnosticsUnavailableReason::ReadError);
    }
    if bytes.len() as u64 > PERSISTED_FAILURE_READ_LIMIT {
        return unavailable(DaemonFailureDiagnosticsUnavailableReason::TooLarge);
    }
    match serde_json::from_slice(&bytes) {
        Ok(failure) => PersistedDaemonFailure {
            failure: Some(failure),
            diagnostics: DaemonFailureDiagnostics::persisted_daemon_only(
                DaemonFailureDiagnosticsStatus::Available,
                None,
            ),
        },
        Err(_) => unavailable(DaemonFailureDiagnosticsUnavailableReason::InvalidData),
    }
}

pub fn persist_last_runtime_failure(
    config: &dyn DaemonConfig,
    failure: &RuntimeFailureSummary,
) -> Result<()> {
    let path = daemon_paths(config).last_failure_path;
    persist_runtime_failure_file(config, &path, failure)
}

fn load_startup_failure(config: &dyn DaemonConfig) -> Result<Option<RuntimeFailureSummary>> {
    load_runtime_failure_file(&daemon_paths(config).startup_failure_path)
}

fn load_shutdown_failure(config: &dyn DaemonConfig) -> Result<Option<RuntimeFailureSummary>> {
    load_runtime_failure_file(&daemon_paths(config).shutdown_failure_path)
}

fn load_runtime_failure_file(path: &Path) -> Result<Option<RuntimeFailureSummary>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let failure = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to decode {}", path.display()))?;
    Ok(Some(failure))
}

fn persist_runtime_failure_file(
    config: &dyn DaemonConfig,
    path: &Path,
    failure: &RuntimeFailureSummary,
) -> Result<()> {
    fs::create_dir_all(config.run_dir())
        .with_context(|| format!("failed to create {}", config.run_dir().display()))?;
    fs::write(path, serde_json::to_vec_pretty(failure)?)
        .with_context(|| format!("failed to write {}", path.display()))
}

pub(crate) fn persist_daemon_lifecycle_failure(
    config: &dyn DaemonConfig,
    failure: &RuntimeFailureSummary,
) -> Result<()> {
    persist_last_runtime_failure(config, failure)?;
    let phase_path = match failure.phase {
        RuntimeFailurePhase::Startup => daemon_paths(config).startup_failure_path,
        RuntimeFailurePhase::Shutdown => daemon_paths(config).shutdown_failure_path,
        RuntimeFailurePhase::RuntimeTurn => return Ok(()),
    };
    persist_runtime_failure_file(config, &phase_path, failure)
}

pub(crate) fn clear_persisted_daemon_lifecycle_failures(config: &dyn DaemonConfig) -> Result<()> {
    let paths = daemon_paths(config);
    remove_path_if_exists(&paths.last_failure_path)?;
    remove_path_if_exists(&paths.startup_failure_path)?;
    remove_path_if_exists(&paths.shutdown_failure_path)?;
    Ok(())
}

pub fn latest_known_runtime_failure(
    config: &dyn DaemonConfig,
) -> Result<Option<RuntimeFailureSummary>> {
    Ok(merge_latest_failure(
        config.latest_public_runtime_failure()?,
        load_last_runtime_failure(config)?,
    ))
}

pub fn cleanup_daemon_state(config: &dyn DaemonConfig) -> Result<()> {
    let paths = daemon_paths(config);
    remove_path_if_exists(&paths.pid_path)?;
    remove_path_if_exists(&paths.metadata_path)?;
    #[cfg(unix)]
    remove_path_if_exists(&paths.socket_path)?;
    Ok(())
}

fn read_daemon_log_tail(config: &dyn DaemonConfig, tail_lines: usize) -> Result<Vec<String>> {
    let log_path = daemon_paths(config).log_path;
    if tail_lines == 0 {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    #[cfg(unix)]
    let mut seen_files = std::collections::HashSet::new();
    // Open newest first before reading so renames do not invalidate open segments.
    for index in 0..super::logging::SEGMENT_COUNT {
        let path = super::logging::segment_path(&log_path, index);
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("failed to read {}", path.display()))
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("failed to stat {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;

            // A rotation between opens can expose the same file at two paths.
            if !seen_files.insert((metadata.dev(), metadata.ino())) {
                continue;
            }
        }
        files.push((path, file, metadata.len()));
    }
    let mut bytes_scanned = 0usize;
    let mut newline_count = 0usize;
    let mut chunks = Vec::new();
    let mut prefix_omitted = false;
    for (path, mut file, mut start_offset) in files {
        while start_offset > 0
            && bytes_scanned < DAEMON_LOG_TAIL_READ_BYTE_LIMIT
            && newline_count <= tail_lines
        {
            let remaining_budget = DAEMON_LOG_TAIL_READ_BYTE_LIMIT - bytes_scanned;
            let chunk_size = start_offset
                .min(remaining_budget.min(DAEMON_LOG_TAIL_READ_CHUNK_SIZE) as u64)
                as usize;
            start_offset -= chunk_size as u64;
            file.seek(SeekFrom::Start(start_offset))
                .with_context(|| format!("failed to seek {}", path.display()))?;
            let mut chunk = Vec::with_capacity(chunk_size);
            // A concurrent truncation may leave fewer bytes than metadata promised.
            (&mut file)
                .take(chunk_size as u64)
                .read_to_end(&mut chunk)
                .with_context(|| format!("failed to read {}", path.display()))?;
            newline_count += chunk.iter().filter(|&&byte| byte == b'\n').count();
            chunks.push(chunk);
            bytes_scanned += chunk_size;
        }
        prefix_omitted |= start_offset > 0;
    }
    let bytes = chunks.into_iter().rev().flatten().collect::<Vec<_>>();
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text
        .lines()
        .map(|line| line.to_string())
        .collect::<Vec<_>>();
    if prefix_omitted && !text.starts_with('\n') && !lines.is_empty() {
        lines[0] = truncate_tail_line(&format!("...{}", lines[0]));
    }
    for line in &mut lines {
        *line = truncate_tail_line(line);
    }
    if lines.len() > tail_lines {
        return Ok(lines.split_off(lines.len() - tail_lines));
    }
    Ok(lines)
}

fn truncate_tail_line(line: &str) -> String {
    let char_count = line.chars().count();
    if char_count <= DAEMON_LOG_TAIL_LINE_CHAR_LIMIT {
        return line.to_string();
    }
    let keep = DAEMON_LOG_TAIL_LINE_CHAR_LIMIT.saturating_sub(3);
    let start = char_count.saturating_sub(keep);
    let suffix = line
        .char_indices()
        .nth(start)
        .map(|(index, _)| &line[index..])
        .unwrap_or(line);
    format!("...{suffix}")
}

pub fn daemon_logs(config: &dyn DaemonConfig, tail_lines: usize) -> Result<DaemonLogsView> {
    let paths = daemon_paths(config);
    let runtime_metadata = load_daemon_metadata(config).ok().flatten();
    let last_failure = latest_known_runtime_failure(config).ok().flatten();
    let startup_failure = load_startup_failure(config).ok().flatten();
    let shutdown_failure = load_shutdown_failure(config).ok().flatten();
    let (log_health, health_error) = match super::logging::read_log_health(&paths.log_path) {
        Ok(health) => (health, None),
        Err(error) => (None, Some(error)),
    };
    let tail = read_daemon_log_tail(config, tail_lines)?;
    let mut message = if tail_lines == 0 {
        "daemon log tail omitted (--tail 0)".into()
    } else if tail.is_empty() {
        "no daemon log lines are currently available".into()
    } else {
        format!("showing the last {} daemon log lines", tail.len())
    };
    if let Some(health) = log_health.as_ref().filter(|health| health.degraded) {
        message.push_str(&format!(
            "; daemon logging degraded (dropped_bytes={}, buffered_bytes={})",
            health.dropped_bytes, health.buffered_bytes
        ));
    }
    if let Some(error) = health_error {
        message.push_str(&format!("; daemon log health unavailable ({error:#})"));
    }
    Ok(DaemonLogsView {
        ok: true,
        log_path: paths.log_path,
        metadata_path: paths.metadata_path,
        last_failure_path: paths.last_failure_path,
        startup_failure_path: paths.startup_failure_path,
        shutdown_failure_path: paths.shutdown_failure_path,
        runtime_metadata,
        last_failure,
        startup_failure,
        shutdown_failure,
        log_health,
        tail,
        message,
    })
}

fn remove_path_if_exists(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to stat {}", path.display()));
        }
    };
    if metadata.is_dir() {
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("failed to remove {}", path.display()))
        }
    }
    Ok(())
}

pub(crate) fn stale_files(config: &dyn DaemonConfig) -> Vec<PathBuf> {
    let paths = daemon_paths(config);
    let mut stale = Vec::new();
    if paths.pid_path.exists() {
        stale.push(paths.pid_path);
    }
    if paths.metadata_path.exists() {
        stale.push(paths.metadata_path);
    }
    #[cfg(unix)]
    if paths.socket_path.exists() {
        stale.push(paths.socket_path);
    }
    stale
}

pub(crate) fn read_daemon_log_excerpt(config: &dyn DaemonConfig) -> String {
    read_daemon_log_tail(config, 20)
        .ok()
        .and_then(|lines| {
            lines
                .into_iter()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| line.trim().to_string())
        })
        .unwrap_or_else(daemon_log_hint)
}
