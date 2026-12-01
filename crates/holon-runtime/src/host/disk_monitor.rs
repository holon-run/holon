use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use holon_client::wire::{
    DaemonDiskFilesystemStatus, DaemonDiskMonitorStatus, DaemonDiskPressure,
    DaemonDiskSampleResult, DaemonDiskStorageRole,
};
use tokio::time::Instant;

use super::RuntimeHost;
use crate::{
    config::DaemonDiskMonitorConfig,
    daemon::RuntimeServiceHandle,
    types::{AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority},
};

type Role = DaemonDiskStorageRole;
type Pressure = DaemonDiskPressure;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransitionKind {
    LowSpace,
    Recovered,
}

impl TransitionKind {
    fn event(self) -> &'static str {
        match self {
            Self::LowSpace => "daemon_disk_low_space",
            Self::Recovered => "daemon_disk_recovered",
        }
    }
}

struct Transition {
    kind: TransitionKind,
    sample: DaemonDiskFilesystemStatus,
}

#[derive(Default)]
struct Monitor {
    previous: BTreeMap<u64, DaemonDiskFilesystemStatus>,
    status: Vec<DaemonDiskFilesystemStatus>,
    sampling: Schedule,
}

#[derive(Default)]
struct Schedule {
    next: Option<Instant>,
}

impl Schedule {
    fn deadline(&self, config: DaemonDiskMonitorConfig, now: Instant) -> Option<Instant> {
        config.enabled.then(|| self.next.unwrap_or(now))
    }

    fn completed(&mut self, config: DaemonDiskMonitorConfig, now: Instant) {
        self.next = now.checked_add(Duration::from_secs(config.interval_secs));
        // The configured interval is a u64. For an interval not representable
        // on this platform, defer rather than retrying in a busy loop.
        if self.next.is_none() {
            self.next = Some(now + Duration::from_secs(365 * 24 * 60 * 60));
        }
    }
}

struct Sample {
    filesystem: Option<u64>,
    roles: Vec<Role>,
    space: Option<(u64, u64)>,
}

impl Monitor {
    fn snapshot(&self, config: DaemonDiskMonitorConfig) -> DaemonDiskMonitorStatus {
        DaemonDiskMonitorStatus {
            enabled: config.enabled,
            interval_secs: config.interval_secs,
            warn_free_bytes: config.warn_free_bytes,
            warn_free_bytes_source: config.warn_free_bytes_source,
            warn_free_percent: config.warn_free_percent,
            warn_free_percent_source: config.warn_free_percent_source,
            filesystems: self.status.clone(),
        }
    }

    fn observe(
        &mut self,
        config: DaemonDiskMonitorConfig,
        sampled_at: DateTime<Utc>,
        samples: Vec<Sample>,
    ) -> Vec<Transition> {
        let mut transitions = Vec::new();
        self.status.clear();
        for sample in samples {
            let previous = sample.filesystem.and_then(|id| self.previous.get(&id));
            let mut status = DaemonDiskFilesystemStatus {
                roles: sample.roles,
                sampled_at,
                result: DaemonDiskSampleResult::Failed,
                available_bytes: previous.and_then(|s| s.available_bytes),
                total_bytes: previous.and_then(|s| s.total_bytes),
                threshold_bytes: previous.and_then(|s| s.threshold_bytes),
                pressure: previous.map_or(Pressure::Unknown, |s| s.pressure),
            };
            if let Some((available, total)) = sample.space {
                let percent =
                    (u128::from(total) * u128::from(config.warn_free_percent)).div_ceil(100) as u64;
                let threshold = config.warn_free_bytes.max(percent);
                let low = available < threshold;
                let was_low = status.pressure == Pressure::Low;
                status.result = DaemonDiskSampleResult::Ok;
                status.available_bytes = Some(available);
                status.total_bytes = Some(total);
                status.threshold_bytes = Some(threshold);
                status.pressure = if low {
                    Pressure::Low
                } else {
                    Pressure::Healthy
                };
                if low != was_low {
                    transitions.push(Transition {
                        kind: if low {
                            TransitionKind::LowSpace
                        } else {
                            TransitionKind::Recovered
                        },
                        sample: status.clone(),
                    });
                }
                if let Some(filesystem) = sample.filesystem {
                    self.previous.insert(filesystem, status.clone());
                }
            }
            self.status.push(status);
        }
        transitions
    }
}

trait FilesystemSampler {
    fn resolve(&self, path: &Path) -> Result<(u64, PathBuf)>;
    fn space(&self, path: &Path) -> Result<(u64, u64)>;
}

struct LocalSampler;

impl FilesystemSampler for LocalSampler {
    fn resolve(&self, path: &Path) -> Result<(u64, PathBuf)> {
        for candidate in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            match filesystem_id(candidate) {
                Ok(id) => return Ok((id, candidate.to_owned())),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(std::io::Error::from(ErrorKind::NotFound).into())
    }

    fn space(&self, path: &Path) -> Result<(u64, u64)> {
        let stats = fs2::statvfs(path)?;
        Ok((stats.available_space(), stats.total_space()))
    }
}

#[cfg(unix)]
fn filesystem_id(path: &Path) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(path)?.dev())
}

#[cfg(windows)]
fn filesystem_id(path: &Path) -> std::io::Result<u64> {
    use std::{hash::Hasher, os::windows::ffi::OsStrExt};
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };

    let path: Vec<u16> = std::fs::canonicalize(path)?
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut mount_point = vec![0u16; 32_768];
    let mut volume = [0u16; 64];
    // Both output buffers are writable for the supplied character count.
    unsafe {
        if GetVolumePathNameW(
            path.as_ptr(),
            mount_point.as_mut_ptr(),
            mount_point.len() as u32,
        ) == 0
            || GetVolumeNameForVolumeMountPointW(
                mount_point.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for code_unit in volume.into_iter().take_while(|c| *c != 0) {
        hasher.write_u16(code_unit);
    }
    Ok(hasher.finish())
}

fn sample_filesystems(
    sampler: &impl FilesystemSampler,
    paths: impl IntoIterator<Item = (Role, PathBuf)>,
) -> Vec<Sample> {
    let mut groups = BTreeMap::<u64, (PathBuf, BTreeSet<Role>)>::new();
    let mut unresolved = BTreeSet::new();
    for (role, path) in paths {
        match sampler.resolve(&path) {
            Ok((id, representative)) => {
                groups
                    .entry(id)
                    .or_insert_with(|| (representative, BTreeSet::new()))
                    .1
                    .insert(role);
            }
            Err(error) => {
                tracing::debug!(?role, %error, "daemon disk monitor could not resolve storage filesystem");
                unresolved.insert(role);
            }
        }
    }
    let mut samples = groups
        .into_iter()
        .map(|(id, (path, roles))| {
            let space = sampler
                .space(&path)
                .with_context(|| "daemon disk monitor filesystem probe failed")
                .inspect_err(|error| tracing::debug!(filesystem = id, %error))
                .ok();
            Sample {
                filesystem: Some(id),
                roles: roles.into_iter().collect(),
                space,
            }
        })
        .collect::<Vec<_>>();
    if !unresolved.is_empty() {
        samples.push(Sample {
            filesystem: None,
            roles: unresolved.into_iter().collect(),
            space: None,
        });
    }
    samples
}

impl RuntimeHost {
    /// Runs one daemon-owned monitor, independently of command capture.
    pub async fn run_daemon_disk_monitor(
        &self,
        service: RuntimeServiceHandle,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) {
        let host = self.clone();
        self.run_disk_monitor_with_probe(service, shutdown, move || host.sample_daemon_storage())
            .await;
    }

    async fn run_disk_monitor_with_probe(
        &self,
        service: RuntimeServiceHandle,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
        probe: impl Fn() -> (DateTime<Utc>, Vec<Sample>) + Send + Sync + 'static,
    ) {
        let probe = std::sync::Arc::new(probe);
        let mut settings = self.inner.registry.subscribe_disk_monitor_config();
        let mut monitor = Monitor::default();
        let mut config = *settings.borrow_and_update();
        service.set_disk_monitor_status(monitor.snapshot(config));

        loop {
            let deadline = monitor.sampling.deadline(config, Instant::now());
            tokio::select! {
                biased;
                _ = async { let _ = shutdown.wait_for(|requested| *requested).await; } => return,
                result = settings.changed() => {
                    if result.is_err() { return; }
                    config = *settings.borrow_and_update();
                    monitor.sampling = Schedule::default();
                    service.set_disk_monitor_status(monitor.snapshot(config));
                }
                _ = async {
                    match deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let probe = probe.clone();
                    let sample = tokio::task::spawn_blocking(move || probe()).await;
                    if *shutdown.borrow() {
                        return;
                    }
                    // Finish any ongoing probe, but don't publish it using a
                    // configuration that changed while the probe was running.
                    if settings.has_changed().unwrap_or(true) {
                        continue;
                    }
                    match sample {
                        Ok((sampled_at, samples)) => {
                            let transitions = monitor.observe(config, sampled_at, samples);
                            service.set_disk_monitor_status(monitor.snapshot(config));
                            for transition in transitions {
                                self.report_disk_transition(transition).await;
                            }
                        }
                        Err(error) => tracing::warn!(%error, "daemon disk monitor worker failed"),
                    }
                    monitor.sampling.completed(config, Instant::now());
                }
            }
        }
    }

    fn sample_daemon_storage(&self) -> (DateTime<Utc>, Vec<Sample>) {
        let config = self.config();
        let sampled_at = Utc::now();
        let mut paths = vec![(Role::RuntimeState, config.runtime_db_path())];
        // A dedicated mount may back an individual agent or its task-output
        // directory underneath the configured shared agent root.
        match self.agent_identity_records() {
            Ok(identities) => {
                paths.extend(identities.iter().map(|identity| {
                    (
                        Role::CommandOutput,
                        config
                            .agent_root_dir()
                            .join(&identity.agent_id)
                            .join("task-output"),
                    )
                }));
            }
            Err(error) => {
                tracing::debug!(%error, "daemon disk monitor could not enumerate agent storage")
            }
        }
        if paths.len() == 1 {
            paths.push((Role::CommandOutput, config.agent_root_dir()));
        }
        (sampled_at, sample_filesystems(&LocalSampler, paths))
    }

    async fn report_disk_transition(&self, transition: Transition) {
        let sample = &transition.sample;
        let event = transition.kind.event();
        if transition.kind == TransitionKind::LowSpace {
            tracing::warn!(
                event,
                roles = ?sample.roles,
                sampled_at = %sample.sampled_at,
                available_bytes = sample.available_bytes,
                total_bytes = sample.total_bytes,
                threshold_bytes = sample.threshold_bytes,
                "daemon filesystem is low on available disk space"
            );
        } else {
            tracing::info!(
                event,
                roles = ?sample.roles,
                sampled_at = %sample.sampled_at,
                available_bytes = sample.available_bytes,
                total_bytes = sample.total_bytes,
                threshold_bytes = sample.threshold_bytes,
                "daemon filesystem recovered from low disk space"
            );
        }

        let host = self.clone();
        let delivery =
            tokio::task::spawn_blocking(move || host.deliver_disk_notice(&transition)).await;
        match delivery {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                tracing::debug!(event, "daemon disk notice has no active default agent")
            }
            Ok(Err(error)) => tracing::warn!(event, %error, "daemon disk notice delivery failed"),
            Err(error) => {
                tracing::warn!(event, %error, "daemon disk notice delivery worker failed")
            }
        }
    }

    fn deliver_disk_notice(&self, transition: &Transition) -> Result<bool> {
        let config = self.config();
        persist_notice(self.runtime_db(), &config.default_agent_id, transition)
    }
}

fn persist_notice(
    db: &crate::runtime_db::RuntimeDb,
    agent_id: &str,
    transition: &Transition,
) -> Result<bool> {
    if agent_id.is_empty() {
        return Ok(false);
    }
    let sample = &transition.sample;
    let event = transition.kind.event();
    let summary = match transition.kind {
        TransitionKind::LowSpace => "Daemon filesystem is low on available disk space",
        TransitionKind::Recovered => "Daemon filesystem recovered from low disk space",
    };
    let roles = sample
        .roles
        .iter()
        .map(|role| match role {
            Role::RuntimeState => "runtime state",
            Role::CommandOutput => "command output",
        })
        .collect::<Vec<_>>()
        .join(", ");
    let available = sample
        .available_bytes
        .context("transition has no available bytes")?;
    let threshold = sample
        .threshold_bytes
        .context("transition has no threshold")?;
    let mut message = MessageEnvelope::new(
            agent_id,
            MessageKind::SystemTick,
            MessageOrigin::System { subsystem: "daemon_disk_monitor".into() },
            AuthorityClass::RuntimeInstruction,
            Priority::Background,
            MessageBody::Text { text: format!(
                "{summary} ({roles}): {available} bytes available, {threshold} bytes threshold, sampled at {}.",
                sample.sampled_at.to_rfc3339(),
            ) },
        );
    message.metadata = Some(serde_json::json!({
        "event": event,
        "roles": sample.roles,
        "sampled_at": sample.sampled_at,
        "available_bytes": available,
        "threshold_bytes": threshold,
    }));
    // This is conversation evidence, not ingress. Do not load an agent,
    // enqueue anything, or publish a scheduler/event wake.
    db.transaction_once(|tx| {
            let active: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id = ?1 AND status = 'active')",
                [agent_id],
                |row| row.get(0),
            )?;
            if active {
                crate::runtime_db::evidence::append_message_tx(tx, &message)?;
            }
            Ok(active)
        })
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod test_fixture;
