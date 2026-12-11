use super::*;

impl RuntimeHost {
    /// Open the independent inbox ledger during daemon startup.
    pub async fn mount_inbox(&self) -> Result<()> {
        self.mount_inbox_with_config(self.configured_inbox_limits())
            .await
    }

    fn configured_inbox_limits(&self) -> holon_inbox::InboxConfig {
        let mut limits = holon_inbox::InboxConfig::default();
        if let Some(bytes) = self.config().stored_config.runtime.inbox_max_payload_bytes {
            limits.max_payload_bytes = bytes as u64;
        }
        limits
    }

    /// Open the independent inbox ledger with explicit limits.
    ///
    /// The daemon uses [`Self::mount_inbox`] with the runtime configuration;
    /// callers that need an isolated policy, such as contract tests, can
    /// provide it before the ledger is mounted.
    pub async fn mount_inbox_with_config(&self, config: holon_inbox::InboxConfig) -> Result<()> {
        self.mount_inbox_with_clock(config, chrono::Utc::now).await
    }

    pub(super) async fn mount_inbox_with_clock(
        &self,
        config: holon_inbox::InboxConfig,
        now: impl Fn() -> chrono::DateTime<chrono::Utc> + Send + 'static,
    ) -> Result<()> {
        let app_config = self.config();
        let retention = crate::config::InboxRetention::resolve(&app_config.stored_config.runtime)?;
        let mut inbox = Arc::clone(&self.inner.inbox).lock_owned().await;
        if inbox.is_none() {
            let path = app_config.runtime_db_path().with_file_name("inbox.db");
            // A cancelled mount must not release the guard while the blocking
            // open is still initializing the ledger.
            inbox = spawn_blocking(move || -> Result<_> {
                *inbox = Some(
                    holon_inbox::InboxStore::open(path, config)
                        .context("failed to open the inbox ledger")?,
                );
                Ok(inbox)
            })
            .await
            .context("inbox ledger worker failed")??;
        }
        let result = self
            .inner
            .inbox_pruner
            .start(&self.inner.inbox, retention, now);
        drop(inbox);
        result
    }

    /// Run one ledger operation off the async executor. The async guard also
    /// bounds the number of blocking jobs queued for this connection.
    /// Mounts the ledger lazily so runtimes built without an explicit
    /// `mount_inbox` still serve inbox operations from the default path.
    pub async fn with_inbox<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut holon_inbox::InboxStore) -> holon_inbox::Result<T> + Send + 'static,
    ) -> Result<T> {
        let mut inbox = Arc::clone(&self.inner.inbox).lock_owned().await;
        if inbox.is_none() {
            let path = self.config().runtime_db_path().with_file_name("inbox.db");
            let limits = self.configured_inbox_limits();
            let store = spawn_blocking(move || {
                holon_inbox::InboxStore::open(path, limits)
                    .context("failed to open the inbox ledger")
            })
            .await
            .context("inbox ledger worker failed")??;
            *inbox = Some(store);
        }
        spawn_blocking(move || {
            let store = inbox.as_mut().context("inbox ledger is not mounted")?;
            Ok(operation(store)?)
        })
        .await
        .context("inbox ledger worker failed")?
    }
}
