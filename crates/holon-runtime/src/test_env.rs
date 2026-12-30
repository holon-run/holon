use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::Result;

use crate::config::{AppConfig, DEFAULT_LOCAL_AGENT_ID};

static ENV_LOCK: Mutex<()> = Mutex::new(());

pub fn lock_env() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Loads a fixture config from an isolated `home` and keeps the default agent
/// identity that an unset `HOLON_AGENT_ID` would produce.
///
/// A temporary home isolates files only. When the host runner exports
/// `HOLON_AGENT_ID`, every fixture would otherwise inherit an explicitly
/// configured default identity: `default_runtime()` refuses to start it and
/// `ensure_default_agent_identity()` materializes the host identity instead
/// of the local default. Both fields are restored as a pair; clearing only the
/// flag would create the host identity, and replacing only the id would still
/// refuse to start.
///
/// Callers that need a synthetic identity set `default_agent_id` after this
/// call. The environment lock is left to callers that mutate the environment
/// and already hold it across the load.
pub fn load_fixture_config(home: &Path) -> Result<AppConfig> {
    let mut config = AppConfig::load_with_home(Some(home.to_path_buf()))?;
    config.default_agent_id = DEFAULT_LOCAL_AGENT_ID.into();
    config.default_agent_explicitly_configured = false;
    Ok(config)
}
