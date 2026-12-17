pub use holon_client::wire::{
    RuntimeActivityState, RuntimeActivitySummary, RuntimeConfigSurface, RuntimeControlAuthMode,
    RuntimeDecisionLocalOnnxSurface, RuntimeDecisionSurface, RuntimeDecisionToolsSurface,
    RuntimeProviderDiscoverySummary, RuntimeProviderSummary, RuntimeShutdownResponse,
    RuntimeStartupPhase, RuntimeStartupProgress, RuntimeStartupProgressCounts,
    RuntimeStartupQueueFailure, RuntimeStartupSurface, RuntimeStatusResponse,
    RuntimeWebSearchProviderKindSummary, RuntimeWebSearchProviderSummary, RuntimeWebSearchSummary,
};

use std::{
    env, fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::Instant,
};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use holon_client::wire::DaemonDiskMonitorStatus;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use holon_domain::RuntimeFailureSummary;

use crate::DaemonConfig;

use super::{daemon_paths, DaemonLifecycleOwner};

pub const DAEMON_CONTROL_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonLogTarget {
    ManagedCanonical,
    InheritedStdio,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeServiceMetadata {
    pub pid: u32,
    pub home_dir: PathBuf,
    pub socket_path: PathBuf,
    pub http_addr: String,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_target: Option<DaemonLogTarget>,
    pub config_fingerprint: String,
    #[serde(default)]
    pub product_version: String,
    #[serde(default)]
    pub control_protocol_version: u32,
    #[serde(default)]
    pub lifecycle_owner: DaemonLifecycleOwner,
    #[serde(default)]
    pub executable_path: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub serve_args: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub control_token_env_configured: bool,
}

/// Mutable startup phase/progress state shared by tracker clones.
#[derive(Debug)]
struct RuntimeStartupProgressState {
    phase: RuntimeStartupPhase,
    phase_entered_at: Instant,
    counts: RuntimeStartupProgressCounts,
}

/// Cloneable handle to the daemon startup phase and recovery progress.
///
/// The serve path owns the authoritative tracker through
/// [`RuntimeServiceHandle`]; startup recovery records counters through
/// clones, and the HTTP surfaces read snapshots. Phase transitions are
/// explicit `set_phase` calls, and `Ready` is terminal.
#[derive(Debug, Clone)]
pub struct RuntimeStartupProgressTracker {
    started_at: Instant,
    state: Arc<RwLock<RuntimeStartupProgressState>>,
}

impl RuntimeStartupProgressTracker {
    fn new(phase: RuntimeStartupPhase) -> Self {
        Self {
            started_at: Instant::now(),
            state: Arc::new(RwLock::new(RuntimeStartupProgressState {
                phase,
                phase_entered_at: Instant::now(),
                counts: RuntimeStartupProgressCounts::default(),
            })),
        }
    }

    /// Start a standalone tracker at `phase`. The serve path normally
    /// obtains its tracker through
    /// [`RuntimeServiceHandle::startup_progress_tracker`]; startup recovery
    /// tests use this to observe published counters without a service
    /// handle.
    pub fn starting_at(phase: RuntimeStartupPhase) -> Self {
        Self::new(phase)
    }

    fn state(&self) -> std::sync::RwLockWriteGuard<'_, RuntimeStartupProgressState> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Move to `phase`. `Ready` is terminal: a late recovery counter must not
    /// flip an already healthy daemon back to a starting phase.
    pub fn set_phase(&self, phase: RuntimeStartupPhase) {
        let mut state = self.state();
        if state.phase == RuntimeStartupPhase::Ready || state.phase == phase {
            return;
        }
        state.phase = phase;
        state.phase_entered_at = Instant::now();
    }

    /// Publish the obligated-agent recovery candidate count.
    pub fn note_recovery_candidates(&self, candidates: u64) {
        self.state().counts.candidates = candidates;
    }

    fn bump_recovery_count(&self, bump: impl FnOnce(&mut RuntimeStartupProgressCounts)) {
        let mut state = self.state();
        bump(&mut state.counts);
    }

    /// One obligated agent completed recovery.
    pub fn note_recovery_completed(&self) {
        self.bump_recovery_count(|counts| counts.completed = counts.completed.saturating_add(1));
    }

    /// One obligated agent was skipped without activation.
    pub fn note_recovery_skipped(&self) {
        self.bump_recovery_count(|counts| counts.skipped = counts.skipped.saturating_add(1));
    }

    /// One obligated agent was locally quarantined during recovery.
    pub fn note_recovery_quarantined(&self) {
        self.bump_recovery_count(|counts| {
            counts.quarantined = counts.quarantined.saturating_add(1)
        });
    }

    /// One obligated agent hit a hard recovery failure.
    pub fn note_recovery_failed(&self) {
        self.bump_recovery_count(|counts| counts.failed = counts.failed.saturating_add(1));
    }

    /// Point-in-time phase, elapsed, and progress snapshot.
    pub fn snapshot(&self) -> RuntimeStartupProgress {
        let state = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut counts = state.counts;
        counts.pending = counts.candidates.saturating_sub(
            counts
                .completed
                .saturating_add(counts.skipped)
                .saturating_add(counts.quarantined)
                .saturating_add(counts.failed),
        );
        RuntimeStartupProgress {
            phase: state.phase,
            phase_elapsed_ms: state.phase_entered_at.elapsed().as_millis() as u64,
            elapsed_ms: self.started_at.elapsed().as_millis() as u64,
            progress: counts,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeServiceHandle {
    inner: Arc<RuntimeServiceInner>,
}

#[derive(Debug)]
struct RuntimeServiceInner {
    metadata: RuntimeServiceMetadata,
    shutdown_tx: watch::Sender<bool>,
    healthy: AtomicBool,
    startup: RuntimeStartupProgressTracker,
    tunnel: RwLock<Option<crate::cloudflare_tunnel::TunnelStatusHandle>>,
    disk_monitor: RwLock<Option<DaemonDiskMonitorStatus>>,
    startup_queue_failure: std::sync::OnceLock<RuntimeStartupQueueFailure>,
}

impl RuntimeServiceHandle {
    pub fn new(config: &dyn DaemonConfig) -> Result<Self> {
        Self::new_with_health(config, true, Utc::now(), None)
    }

    pub fn new_starting(config: &dyn DaemonConfig) -> Result<Self> {
        Self::new_with_health(config, false, Utc::now(), None)
    }

    pub fn new_starting_with_logging(
        config: &dyn DaemonConfig,
        logs: Option<&super::logging::ManagedDaemonLog>,
    ) -> Result<Self> {
        let (started_at, log_target) = match logs {
            None => (Utc::now(), Some(DaemonLogTarget::InheritedStdio)),
            Some(logs) => match logs.canonical_started_at(&daemon_paths(config).log_path) {
                Some(started_at) => (started_at, Some(DaemonLogTarget::ManagedCanonical)),
                None => (Utc::now(), None),
            },
        };
        Self::new_with_health(config, false, started_at, log_target)
    }

    fn new_with_health(
        config: &dyn DaemonConfig,
        healthy: bool,
        started_at: DateTime<Utc>,
        log_target: Option<DaemonLogTarget>,
    ) -> Result<Self> {
        let (shutdown_tx, _) = watch::channel(false);
        Ok(Self {
            inner: Arc::new(RuntimeServiceInner {
                metadata: RuntimeServiceMetadata {
                    pid: std::process::id(),
                    home_dir: config.home_dir().to_owned(),
                    socket_path: config.socket_path().to_owned(),
                    http_addr: config.http_addr().to_owned(),
                    started_at,
                    log_target,
                    config_fingerprint: config.config_fingerprint()?,
                    product_version: config.product_version().into(),
                    control_protocol_version: DAEMON_CONTROL_PROTOCOL_VERSION,
                    lifecycle_owner: DaemonLifecycleOwner::Standalone,
                    executable_path: env::current_exe()
                        .map_err(|err| anyhow!("failed to resolve current executable: {err}"))?,
                    serve_args: env::var(super::DAEMON_SERVE_ARGS_ENV)
                        .ok()
                        .and_then(|value| serde_json::from_str(&value).ok())
                        .unwrap_or_default(),
                    control_token_env_configured: env::var_os("HOLON_CONTROL_TOKEN").is_some(),
                },
                shutdown_tx,
                healthy: AtomicBool::new(healthy),
                startup: RuntimeStartupProgressTracker::new(if healthy {
                    RuntimeStartupPhase::Ready
                } else {
                    RuntimeStartupPhase::Starting
                }),
                tunnel: RwLock::new(None),
                disk_monitor: RwLock::new(None),
                startup_queue_failure: std::sync::OnceLock::new(),
            }),
        })
    }

    pub fn mark_healthy(&self) {
        self.inner.healthy.store(true, Ordering::Release);
        self.inner.startup.set_phase(RuntimeStartupPhase::Ready);
    }

    pub fn finish_startup_with_queue_failure(&self, failure: RuntimeStartupQueueFailure) {
        let _ = self.inner.startup_queue_failure.set(failure);
        self.inner.startup.set_phase(RuntimeStartupPhase::Ready);
    }

    pub fn startup_queue_failure(&self) -> Option<RuntimeStartupQueueFailure> {
        self.inner.startup_queue_failure.get().copied()
    }

    /// Current health flag value.
    pub fn healthy(&self) -> bool {
        self.inner.healthy.load(Ordering::Acquire)
    }

    /// Point-in-time startup phase, elapsed, and progress snapshot.
    pub fn startup_progress(&self) -> RuntimeStartupProgress {
        self.inner.startup.snapshot()
    }

    /// Clone of the shared startup progress tracker. Install it on recovery
    /// surfaces so counters publish while startup is in flight.
    pub fn startup_progress_tracker(&self) -> RuntimeStartupProgressTracker {
        self.inner.startup.clone()
    }

    /// Explicit startup phase transition on the handle-owned tracker.
    pub fn set_startup_phase(&self, phase: RuntimeStartupPhase) {
        self.inner.startup.set_phase(phase);
    }

    pub fn set_tunnel_status(&self, status: crate::cloudflare_tunnel::TunnelStatusHandle) {
        *self
            .inner
            .tunnel
            .write()
            .expect("tunnel status lock poisoned") = Some(status);
    }

    pub fn set_tunnel_failed(&self, public_url: &str) {
        self.set_tunnel_status(crate::cloudflare_tunnel::TunnelStatusHandle::failed(
            public_url,
        ));
    }

    fn tunnel_status(&self) -> Option<crate::cloudflare_tunnel::TunnelStatus> {
        self.inner
            .tunnel
            .read()
            .expect("tunnel status lock poisoned")
            .as_ref()
            .map(|status| status.snapshot())
    }

    pub fn disk_monitor_status(&self) -> Option<DaemonDiskMonitorStatus> {
        self.inner.disk_monitor.read().unwrap().clone()
    }

    pub fn set_disk_monitor_status(&self, status: DaemonDiskMonitorStatus) {
        *self.inner.disk_monitor.write().unwrap() = Some(status);
    }

    pub fn status_response(
        &self,
        activity: RuntimeActivitySummary,
        last_failure: Option<RuntimeFailureSummary>,
        startup_surface: RuntimeStartupSurface,
        runtime_surface: RuntimeConfigSurface,
    ) -> RuntimeStatusResponse {
        let last_failure_from_previous_run =
            self.last_failure_from_previous_run(last_failure.as_ref());
        RuntimeStatusResponse {
            ok: true,
            healthy: self.inner.healthy.load(Ordering::Acquire),
            tunnel: self.tunnel_status(),
            pid: self.inner.metadata.pid,
            home_dir: self.inner.metadata.home_dir.clone(),
            socket_path: self.inner.metadata.socket_path.clone(),
            http_addr: self.inner.metadata.http_addr.clone(),
            started_at: self.inner.metadata.started_at,
            config_fingerprint: self.inner.metadata.config_fingerprint.clone(),
            product_version: self.inner.metadata.product_version.clone(),
            control_protocol_version: self.inner.metadata.control_protocol_version,
            lifecycle_owner: self.inner.metadata.lifecycle_owner,
            executable_path: self.inner.metadata.executable_path.clone(),
            startup_surface: Some(startup_surface),
            runtime_surface: Some(runtime_surface),
            activity: Some(activity),
            last_failure_from_previous_run,
            last_failure,
            runtime_db_protection: None,
            startup_queue_failure: self.startup_queue_failure(),
            startup: Some(self.inner.startup.snapshot()),
            disk_monitor: self.disk_monitor_status(),
            exclusive_event_sources: None,
        }
    }

    /// Whether `failure` was produced by this daemon generation. Agent state
    /// persists across restarts, so a live status query can surface a summary
    /// reloaded from an earlier generation; the recorded pid decides.
    pub(crate) fn last_failure_from_previous_run(
        &self,
        failure: Option<&RuntimeFailureSummary>,
    ) -> Option<bool> {
        failure.map(|failure| {
            failure.is_from_previous_daemon_run(
                Some(self.inner.metadata.pid),
                Some(self.inner.metadata.started_at),
            )
        })
    }

    pub fn readiness_response(
        &self,
        startup_surface: RuntimeStartupSurface,
        runtime_surface: RuntimeConfigSurface,
    ) -> RuntimeStatusResponse {
        RuntimeStatusResponse {
            ok: true,
            healthy: self.inner.healthy.load(Ordering::Acquire),
            tunnel: self.tunnel_status(),
            pid: self.inner.metadata.pid,
            home_dir: self.inner.metadata.home_dir.clone(),
            socket_path: self.inner.metadata.socket_path.clone(),
            http_addr: self.inner.metadata.http_addr.clone(),
            started_at: self.inner.metadata.started_at,
            config_fingerprint: self.inner.metadata.config_fingerprint.clone(),
            product_version: self.inner.metadata.product_version.clone(),
            control_protocol_version: self.inner.metadata.control_protocol_version,
            lifecycle_owner: self.inner.metadata.lifecycle_owner,
            executable_path: self.inner.metadata.executable_path.clone(),
            startup_surface: Some(startup_surface),
            runtime_surface: Some(runtime_surface),
            activity: None,
            last_failure_from_previous_run: None,
            last_failure: None,
            runtime_db_protection: None,
            startup_queue_failure: self.startup_queue_failure(),
            startup: Some(self.inner.startup.snapshot()),
            disk_monitor: self.disk_monitor_status(),
            exclusive_event_sources: None,
        }
    }

    pub fn shutdown_response(&self) -> RuntimeShutdownResponse {
        RuntimeShutdownResponse {
            ok: true,
            pid: self.inner.metadata.pid,
            home_dir: self.inner.metadata.home_dir.clone(),
            shutdown_requested: true,
        }
    }

    pub fn request_shutdown(&self) -> Result<()> {
        self.inner
            .shutdown_tx
            .send(true)
            .map_err(|_| anyhow!("failed to signal runtime shutdown"))?;
        Ok(())
    }

    pub fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.inner.shutdown_tx.subscribe()
    }

    pub fn write_state_files(&self, config: &dyn DaemonConfig) -> Result<()> {
        let paths = daemon_paths(config);
        fs::create_dir_all(&paths.run_dir)?;
        fs::write(&paths.pid_path, format!("{}\n", self.inner.metadata.pid))?;
        fs::write(
            &paths.metadata_path,
            serde_json::to_vec_pretty(&self.inner.metadata)?,
        )?;
        Ok(())
    }

    pub fn cleanup_state_files(&self, config: &dyn DaemonConfig) -> Result<()> {
        super::cleanup_daemon_state(config)
    }
}

pub(crate) fn runtime_activity_message(summary: &RuntimeActivitySummary) -> &'static str {
    match summary.state {
        RuntimeActivityState::Idle => "runtime is healthy and idle",
        RuntimeActivityState::Waiting => "runtime is healthy and waiting",
        RuntimeActivityState::Processing => "runtime is healthy and processing work",
    }
}

#[cfg(test)]
mod startup_progress_tests {
    use super::*;

    fn tracker() -> RuntimeStartupProgressTracker {
        RuntimeStartupProgressTracker::new(RuntimeStartupPhase::Starting)
    }

    #[test]
    fn tracker_reports_phase_transitions_and_elapsed_time() {
        let tracker = tracker();
        let started = tracker.snapshot();
        assert_eq!(started.phase, RuntimeStartupPhase::Starting);
        assert_eq!(started.progress, RuntimeStartupProgressCounts::default());

        tracker.set_phase(RuntimeStartupPhase::Reconciling);
        let reconciling = tracker.snapshot();
        assert_eq!(reconciling.phase, RuntimeStartupPhase::Reconciling);
        // `elapsed_ms` is tracked from tracker creation across phases.
        assert!(reconciling.elapsed_ms >= started.elapsed_ms);

        tracker.set_phase(RuntimeStartupPhase::PreparingDefaultAgent);
        assert_eq!(
            tracker.snapshot().phase,
            RuntimeStartupPhase::PreparingDefaultAgent
        );
    }

    #[test]
    fn tracker_ready_is_terminal() {
        let tracker = tracker();
        tracker.set_phase(RuntimeStartupPhase::Ready);
        // A late recovery counter or phase update must not reopen startup.
        tracker.set_phase(RuntimeStartupPhase::Reconciling);
        assert_eq!(tracker.snapshot().phase, RuntimeStartupPhase::Ready);
    }

    #[test]
    fn tracker_derives_pending_from_candidate_and_terminal_counts() {
        let tracker = tracker();
        tracker.note_recovery_candidates(6);
        assert_eq!(tracker.snapshot().progress.pending, 6);

        tracker.note_recovery_completed();
        tracker.note_recovery_completed();
        tracker.note_recovery_skipped();
        let snapshot = tracker.snapshot();
        assert_eq!(snapshot.progress.candidates, 6);
        assert_eq!(snapshot.progress.completed, 2);
        assert_eq!(snapshot.progress.skipped, 1);
        assert_eq!(snapshot.progress.pending, 3);

        tracker.note_recovery_quarantined();
        tracker.note_recovery_failed();
        assert_eq!(tracker.snapshot().progress.pending, 1);

        // Never underflow when more terminal counters than candidates arrive.
        tracker.note_recovery_completed();
        tracker.note_recovery_completed();
        assert_eq!(tracker.snapshot().progress.pending, 0);
    }
}
