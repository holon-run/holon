use std::{cell::RefCell, io};

use super::*;

impl RuntimeHost {
    pub(crate) async fn start_low_disk_monitor_fixture(
        &self,
    ) -> (
        RuntimeServiceHandle,
        tokio::task::JoinHandle<()>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let mut config = (*self.config()).clone();
        config.daemon_disk_monitor = DaemonDiskMonitorConfig {
            interval_secs: 3600,
            ..DaemonDiskMonitorConfig::default()
        };
        let service = RuntimeServiceHandle::new(&config).unwrap();
        self.inner.registry.replace_config(config);
        let calls = Arc::new(AtomicUsize::new(0));
        let worker = tokio::spawn({
            let host = self.clone();
            let service = service.clone();
            let shutdown = service.shutdown_signal();
            let calls = calls.clone();
            async move {
                host.run_disk_monitor_with_probe(service, shutdown, move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    (
                        Utc::now(),
                        vec![Sample {
                            filesystem: Some(1),
                            roles: vec![Role::RuntimeState, Role::CommandOutput],
                            space: Some((0, 100)),
                        }],
                    )
                })
                .await;
            }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if service.disk_monitor_status().is_some_and(|snapshot| {
                    snapshot
                        .filesystems
                        .first()
                        .is_some_and(|sample| sample.pressure == Pressure::Low)
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("daemon monitor reports low space at startup");
        (service, worker, calls)
    }
}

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
fn daemon_disk_monitor_notice_is_evidence_only_and_never_uses_another_agent() -> Result<()> {
    use crate::runtime_db::{evidence::upsert_agent_identity_tx, RuntimeDb};
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    };

    let root = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        root.path().join("runtime.sqlite"),
        root.path().join("runtime.lock"),
    )?;
    db.initialize_sqlite_storage_domains()?;
    let identity = AgentIdentityRecord::new(
        "default",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.transaction(|tx| {
        upsert_agent_identity_tx(tx, &identity)?;
        Ok(())
    })?;
    let sampled_at = DateTime::from_timestamp(1_000, 0).unwrap();
    let low = Transition {
        kind: TransitionKind::LowSpace,
        sample: DaemonDiskFilesystemStatus {
            roles: vec![Role::CommandOutput],
            sampled_at,
            result: DaemonDiskSampleResult::Ok,
            available_bytes: Some(5),
            total_bytes: Some(100),
            threshold_bytes: Some(10),
            pressure: Pressure::Low,
        },
    };
    assert!(!persist_notice(&db, "", &low)?);
    assert!(!persist_notice(&db, "missing-agent", &low)?);
    assert!(persist_notice(&db, &identity.agent_id, &low)?);

    db.transaction(|tx| {
        let payload: String =
            tx.query_row("SELECT payload_json FROM messages", [], |row| row.get(0))?;
        let msg: MessageEnvelope = serde_json::from_str(&payload)?;
        assert_eq!(msg.agent_id, identity.agent_id);
        assert_eq!(
            msg.origin,
            MessageOrigin::System {
                subsystem: "daemon_disk_monitor".into()
            }
        );
        assert_eq!(msg.metadata.unwrap()["available_bytes"], 5);
        for table in ["queue_entries", "turn_records", "wait_conditions"] {
            let count: u64 = tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })?;
            assert_eq!(count, 0, "unexpected scheduling state in {table}");
        }
        // A temporary test-only fault, not disk exhaustion or a real service.
        tx.execute_batch(
            "CREATE TRIGGER reject_test_notice BEFORE INSERT ON messages
             BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
        )?;
        Ok(())
    })?;
    assert!(persist_notice(&db, &identity.agent_id, &low).is_err());
    Ok(())
}
