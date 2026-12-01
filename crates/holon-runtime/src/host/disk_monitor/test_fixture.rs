use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use super::*;

impl RuntimeHost {
    pub(crate) async fn start_low_disk_monitor_fixture(
        &self,
    ) -> (
        RuntimeServiceHandle,
        tokio::task::JoinHandle<()>,
        Arc<AtomicUsize>,
    ) {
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
