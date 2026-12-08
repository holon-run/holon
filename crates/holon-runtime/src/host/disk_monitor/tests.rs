use std::{cell::RefCell, io};

use super::*;

#[test]
fn daemon_disk_monitor_startup_interval_and_config_change() {
    let defaults = DaemonDiskMonitorConfig::default();
    assert!(defaults.enabled);
    assert_eq!(defaults.interval_secs, 60);
    assert_eq!(defaults.warn_free_bytes, 5 * 1024 * 1024 * 1024);
    assert_eq!(defaults.warn_free_percent, 0);

    let start = Instant::now();
    let mut scheduler = Schedule::default();
    assert_eq!(scheduler.deadline(defaults, start), Some(start));
    scheduler.completed(defaults, start);
    let later = start + Duration::from_secs(5);
    assert_eq!(
        scheduler.deadline(defaults, later),
        Some(start + Duration::from_secs(60))
    );
    let disabled = DaemonDiskMonitorConfig {
        enabled: false,
        ..defaults
    };
    assert_eq!(scheduler.deadline(disabled, later), None);
    let reloaded = DaemonDiskMonitorConfig {
        interval_secs: 15,
        ..defaults
    };
    scheduler = Schedule::default();
    assert_eq!(scheduler.deadline(reloaded, later), Some(later));
    scheduler.completed(reloaded, later);
    assert_eq!(
        scheduler.deadline(reloaded, later),
        Some(later + Duration::from_secs(15))
    );
}

#[test]
fn daemon_disk_monitor_deduplicates_distinct_filesystems_each_cycle() {
    #[derive(Default)]
    struct Sampler {
        calls: RefCell<Vec<PathBuf>>,
    }

    impl FilesystemSampler for Sampler {
        fn resolve(&self, path: &Path) -> Result<(u64, PathBuf)> {
            if path == Path::new("unresolved") {
                return Err(io::Error::from(ErrorKind::PermissionDenied).into());
            }
            let id = u64::from(path == Path::new("other")) + 1;
            Ok((id, path.to_owned()))
        }

        fn space(&self, path: &Path) -> Result<(u64, u64)> {
            self.calls.borrow_mut().push(path.to_owned());
            Ok((90, 100))
        }
    }

    let sampler = Sampler::default();
    let paths = [
        (Role::RuntimeState, "state".into()),
        (Role::CommandOutput, "agent-one".into()),
        (Role::CommandOutput, "other".into()),
        (Role::CommandOutput, "unresolved".into()),
    ];
    let samples = sample_filesystems(&sampler, paths.clone());
    assert_eq!(
        *sampler.calls.borrow(),
        [PathBuf::from("state"), PathBuf::from("other")]
    );
    assert_eq!(samples[0].roles, [Role::RuntimeState, Role::CommandOutput]);
    assert_eq!(samples[1].roles, [Role::CommandOutput]);
    assert!(samples[2].space.is_none());
    sample_filesystems(&sampler, paths);
    assert_eq!(sampler.calls.borrow().len(), 4);
}

#[test]
fn daemon_disk_monitor_reports_transitions_only_after_success() {
    let config = DaemonDiskMonitorConfig {
        warn_free_bytes: 10,
        warn_free_percent: 20,
        warn_free_bytes_source: DaemonDiskThresholdSource::NewKey,
        warn_free_percent_source: DaemonDiskThresholdSource::LegacyKey,
        ..DaemonDiskMonitorConfig::default()
    };
    let mut monitor = Monitor::default();
    let start = DateTime::from_timestamp(1_000, 0).unwrap();
    let sequence = [
        (Some((21, 101)), Pressure::Healthy, None),
        (
            Some((20, 101)),
            Pressure::Low,
            Some(TransitionKind::LowSpace),
        ),
        (Some((19, 101)), Pressure::Low, None),
        (None, Pressure::Low, None),
        (
            Some((21, 101)),
            Pressure::Healthy,
            Some(TransitionKind::Recovered),
        ),
        (Some((22, 101)), Pressure::Healthy, None),
    ];
    for (i, (space, pressure, event)) in sequence.into_iter().enumerate() {
        let now = start + chrono::TimeDelta::seconds(i as i64);
        let transitions = monitor.observe(
            config,
            now,
            vec![Sample {
                filesystem: Some(1),
                roles: vec![Role::RuntimeState],
                space,
            }],
        );
        assert_eq!(transitions.len(), usize::from(event.is_some()));
        assert_eq!(transitions.first().map(|t| t.kind), event);
        assert_eq!(monitor.status[0].pressure, pressure);
        assert_eq!(monitor.status[0].sampled_at, now);
        assert_eq!(monitor.status[0].threshold_bytes, Some(21));
        if space.is_none() {
            assert_eq!(monitor.status[0].result, DaemonDiskSampleResult::Failed);
            assert_eq!(monitor.status[0].available_bytes, Some(19));
        }
    }
    let low_sample = || {
        vec![Sample {
            filesystem: Some(1),
            roles: vec![Role::CommandOutput],
            space: Some((0, 100)),
        }]
    };
    let mut fresh = Monitor::default();
    assert_eq!(
        fresh.observe(config, start, low_sample())[0].kind,
        TransitionKind::LowSpace
    );
    let warnings_off = DaemonDiskMonitorConfig {
        warn_free_bytes: 0,
        warn_free_percent: 0,
        ..config
    };
    let mut fresh = Monitor::default();
    assert!(fresh.observe(warnings_off, start, low_sample()).is_empty());
    assert_eq!(fresh.status[0].pressure, Pressure::Healthy);
}

#[test]
fn daemon_disk_monitor_uses_nearest_existing_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("agent/task-output");
    let (_, representative) = LocalSampler.resolve(&path)?;
    assert_eq!(representative, root.path());
    std::fs::create_dir_all(&path)?;
    let (_, representative) = LocalSampler.resolve(&path)?;
    assert_eq!(representative, path);
    Ok(())
}

#[test]
fn daemon_disk_monitor_scales_only_unconfigured_thresholds() {
    const GIB: u64 = 1024 * 1024 * 1024;
    let defaults = DaemonDiskMonitorConfig::default();
    assert_eq!(effective_threshold(defaults, 4 * GIB), 429_496_730);
    assert_eq!(effective_threshold(defaults, 20 * GIB), 2 * GIB);
    assert_eq!(effective_threshold(defaults, 50 * GIB), 5 * GIB);
    assert_eq!(effective_threshold(defaults, 100 * GIB), 5 * GIB);
    assert_eq!(effective_threshold(defaults, u64::MAX), 5 * GIB);
    let mut monitor = Monitor::default();
    assert!(monitor
        .observe(
            defaults,
            DateTime::from_timestamp(1_000, 0).unwrap(),
            vec![Sample {
                filesystem: Some(1),
                roles: vec![Role::RuntimeState],
                space: Some((3 * GIB, 4 * GIB)),
            }],
        )
        .is_empty());
    assert_eq!(monitor.status[0].pressure, Pressure::Healthy);
    assert_eq!(monitor.status[0].threshold_bytes, Some(429_496_730));

    let explicit_default_bytes = DaemonDiskMonitorConfig {
        warn_free_bytes_source: DaemonDiskThresholdSource::NewKey,
        ..defaults
    };
    assert_eq!(
        effective_threshold(explicit_default_bytes, 4 * GIB),
        5 * GIB
    );
    let percent_only = DaemonDiskMonitorConfig {
        warn_free_percent: 25,
        warn_free_percent_source: DaemonDiskThresholdSource::LegacyKey,
        ..defaults
    };
    assert_eq!(effective_threshold(percent_only, 100 * GIB), 25 * GIB);
    assert_eq!(effective_threshold(percent_only, 4 * GIB), 5 * GIB);
}

#[tokio::test]
async fn daemon_disk_monitor_queues_each_alert_behind_busy_default_agent() -> Result<()> {
    use std::sync::Arc;

    use tokio::sync::{mpsc, Notify};

    use crate::provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse, StubProvider};
    use crate::runtime::http_test_support::test_host_with_provider;

    struct GateProvider {
        inputs: mpsc::UnboundedSender<ProviderTurnRequest>,
        release: Notify,
    }

    #[async_trait::async_trait]
    impl AgentProvider for GateProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            self.inputs.send(request.clone())?;
            self.release.notified().await;
            StubProvider::new("done").complete_turn(request).await
        }
    }

    let (inputs, mut observed) = mpsc::unbounded_channel();
    let provider = Arc::new(GateProvider {
        inputs,
        release: Notify::new(),
    });
    let (_home, host) = test_host_with_provider(provider.clone());
    let runtime = host.default_runtime().await?;
    let agent_id = host.config().default_agent_id.clone();
    let prompt = runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "busy".into(),
            },
        ))
        .await?;
    let timeout = Duration::from_secs(10);
    tokio::time::timeout(timeout, observed.recv())
        .await?
        .unwrap();

    let mut monitor = Monitor::default();
    let config = DaemonDiskMonitorConfig::default();
    let sampled_at = DateTime::from_timestamp(1_000, 0).unwrap();
    let samples = |available| {
        vec![Sample {
            filesystem: Some(1),
            roles: vec![Role::RuntimeState, Role::CommandOutput],
            space: Some((available, 100)),
        }]
    };
    let low = monitor
        .observe(config, sampled_at, samples(5))
        .pop()
        .unwrap();
    assert!(monitor.observe(config, sampled_at, samples(6)).is_empty());
    let recovered = monitor
        .observe(config, sampled_at, samples(11))
        .pop()
        .unwrap();
    assert!(monitor.observe(config, sampled_at, samples(12)).is_empty());
    let (alerts, pending) = mpsc::channel(ALERT_BUFFER_ROUNDS);
    assert!(alerts.try_send(vec![low]).is_ok());
    assert!(alerts.try_send(vec![recovered]).is_ok());
    drop(alerts);
    tokio::time::timeout(timeout, host.run_disk_alert_delivery(pending)).await?;

    let state = runtime.agent_state().await?;
    assert_eq!(state.current_turn_id, prompt.turn_id);
    assert_eq!(state.pending, 2);
    assert!(observed.try_recv().is_err(), "busy turn was interrupted");
    let alerts = runtime
        .storage()
        .read_recent_messages(10)?
        .into_iter()
        .filter(|message| matches!(&message.origin, MessageOrigin::System { subsystem } if subsystem == "daemon_disk_monitor"))
        .collect::<Vec<_>>();
    assert_eq!(alerts.len(), 2);
    assert_ne!(alerts[0].turn_id, alerts[1].turn_id);
    for (event, available) in [("daemon_disk_low_space", 5), ("daemon_disk_recovered", 11)] {
        let alert = alerts
            .iter()
            .find(|msg| msg.metadata.as_ref().unwrap()["event"] == event)
            .unwrap();
        assert_eq!(alert.agent_id, agent_id);
        assert_eq!(alert.kind, MessageKind::SystemTick);
        assert_eq!(alert.authority_class, AuthorityClass::RuntimeInstruction);
        let metadata = alert.metadata.as_ref().unwrap();
        assert_eq!(metadata["available_bytes"], available);
        assert_eq!(metadata["threshold_bytes"], 10);
        assert_eq!(metadata["sampled_at"], serde_json::json!(sampled_at));
        assert_eq!(
            metadata["roles"],
            serde_json::json!(["runtime_state", "command_output"])
        );
        let MessageBody::Text { text } = &alert.body else {
            panic!("alert is not text");
        };
        assert!(text.contains(&format!("(runtime state, command output): {available} bytes available, 10 bytes threshold, sampled at {}.", sampled_at.to_rfc3339())));

        provider.release.notify_one();
        let request = tokio::time::timeout(timeout, observed.recv())
            .await?
            .unwrap();
        assert!(
            format!("{request:?}").contains(text),
            "alert missing from model input"
        );
        let turn = runtime
            .storage()
            .read_turn_by_id(alert.turn_id.as_deref().unwrap())?
            .unwrap();
        assert_eq!(turn.input_message_ids, [alert.id.clone()]);
    }
    provider.release.notify_one();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_disk_monitor_missing_default_never_uses_another_agent() -> Result<()> {
    let (_home, host) = crate::runtime::http_test_support::test_host();
    let other = host.default_runtime().await?;
    let mut config = (*host.config()).clone();
    config.default_agent_id = "missing-agent".into();
    host.inner.registry.replace_config(config);

    assert!(!host.deliver_disk_alert(&low_disk_transition()).await?);
    assert!(other.storage().read_recent_messages(10)?.is_empty());
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_disk_monitor_stopped_default_does_not_persist_alert() -> Result<()> {
    use crate::types::{AgentStatus, ControlAction};

    let (_home, host) = crate::runtime::http_test_support::test_host();
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host
        .control_public_agent(&agent_id, ControlAction::Stop)
        .await?;
    let before = runtime.agent_state().await?;
    assert_eq!(before.status, AgentStatus::Stopped);

    assert!(!host.deliver_disk_alert(&low_disk_transition()).await?);
    assert!(runtime.storage().read_recent_messages(10)?.is_empty());
    let after = runtime.agent_state().await?;
    assert_eq!(after.status, AgentStatus::Stopped);
    assert_eq!(after.last_wake_reason, before.last_wake_reason);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_disk_monitor_samples_and_shuts_down_while_target_bootstraps() -> Result<()> {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };

    let (_home, host) = crate::runtime::http_test_support::test_host();
    host.inner
        .bootstrap_provider_active
        .store(true, Ordering::Release);
    let mut config = (*host.config()).clone();
    config.daemon_disk_monitor.interval_secs = 3600;
    let service = RuntimeServiceHandle::new(&config)?;
    host.inner.registry.replace_config(config.clone());
    let available = Arc::new(AtomicU64::new(5));
    let worker = tokio::spawn({
        let host = host.clone();
        let service = service.clone();
        let available = available.clone();
        async move {
            let shutdown = service.shutdown_signal();
            host.run_disk_monitor_with_probe(service, shutdown, move || {
                (
                    Utc::now(),
                    vec![disk_sample(available.load(Ordering::Acquire))],
                )
            })
            .await;
        }
    });

    let wait_for_sample = |pressure| {
        let service = &service;
        async move {
            while !service.disk_monitor_status().is_some_and(|status| {
                status
                    .filesystems
                    .first()
                    .is_some_and(|sample| sample.pressure == pressure)
            }) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };
    let timeout = Duration::from_secs(2);
    tokio::time::timeout(timeout, wait_for_sample(Pressure::Low)).await?;
    available.store(15, Ordering::Release);
    config.daemon_disk_monitor.interval_secs = 3599;
    host.inner.registry.replace_config(config);
    tokio::time::timeout(timeout, wait_for_sample(Pressure::Healthy)).await?;
    service.request_shutdown()?;
    tokio::time::timeout(timeout, worker).await??;
    host.shutdown().await?;
    Ok(())
}

fn disk_sample(available: u64) -> Sample {
    Sample {
        filesystem: Some(1),
        roles: vec![Role::CommandOutput],
        space: Some((available, 100)),
    }
}

fn low_disk_transition() -> Transition {
    Monitor::default()
        .observe(
            DaemonDiskMonitorConfig::default(),
            Utc::now(),
            vec![disk_sample(0)],
        )
        .pop()
        .unwrap()
}
