use super::*;

pub fn persisted_config_path(home_dir: &Path) -> PathBuf {
    home_dir.join("config.json")
}

pub const LEGACY_ACP_CONFIG_WARNING: &str =
    "top-level `acp` in config.json is ignored; move its settings to `runtime.acp` manually";

pub fn has_legacy_acp_config_at(path: &Path) -> bool {
    legacy_acp_config_at(path).is_ok_and(|value| value.is_some())
}

fn legacy_acp_config_at(path: &Path) -> Result<Option<Value>> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(serde_json::from_str::<Value>(&content)
            .ok()
            .and_then(|mut document| document.as_object_mut()?.remove("acp"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

pub fn load_persisted_config_at(path: &Path) -> Result<HolonConfigFile> {
    match fs::read_to_string(path) {
        Ok(content) => {
            let mut config: HolonConfigFile = serde_json::from_str(&content)
                .with_context(|| format!("failed to parse {}", path.display()))?;
            normalize_loaded_config(&mut config);
            Ok(config)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(HolonConfigFile::default())
        }
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Load-time normalization for tolerating historical leftovers.
///
/// An endpoint entry whose fields are all unset carries no configuration; drop
/// it instead of surfacing a phantom endpoint or blocking startup.
pub(crate) fn normalize_loaded_config(config: &mut HolonConfigFile) {
    for provider in config.providers.values_mut() {
        provider
            .endpoints
            .retain(|_, endpoint| !endpoint.is_empty());
    }
}

/// Unconditionally replace the config. Read/modify/write callers must instead
/// hold one PersistedConfigTransaction from load through save.
pub fn save_persisted_config_at(path: &Path, config: &HolonConfigFile) -> Result<()> {
    PersistedConfigTransaction::begin(path)?.save(config)
}

pub struct PersistedConfigTransaction {
    path: PathBuf,
    _lock: fs::File,
}

impl PersistedConfigTransaction {
    pub fn begin(path: &Path) -> Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            _lock: lock_persisted_config(path, true)?,
        })
    }

    pub fn load(&self) -> Result<HolonConfigFile> {
        load_persisted_config_at(&self.path)
    }
}

/// Hold a read lock across an action whose authorization depends on config.
/// Run on a blocking thread; operators serialize writes with the same lock.
pub fn with_persisted_config_read_lock<T>(path: &Path, action: impl FnOnce() -> T) -> Result<T> {
    let _lock = lock_persisted_config(path, false)?;
    Ok(action())
}

fn lock_persisted_config(path: &Path, exclusive: bool) -> Result<fs::File> {
    let parent = config_parent(path);
    fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;
    // Never unlink this sidecar: saving replaces config.json's inode.
    let lock_path = path.with_extension("json.lock");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options
        .open(&lock_path)
        .with_context(|| format!("failed to open {}", lock_path.display()))?;
    if exclusive {
        fs2::FileExt::lock_exclusive(&lock)
    } else {
        fs2::FileExt::lock_shared(&lock)
    }
    .with_context(|| format!("failed to lock {}", lock_path.display()))?;
    Ok(lock)
}

/// The configuration is visible after the atomic replacement, even if the
/// subsequent directory sync cannot confirm crash durability.
pub enum PersistedConfigSaveOutcome {
    Durable,
    ReplacedWithoutDirectorySync(anyhow::Error),
}

impl PersistedConfigTransaction {
    pub fn save(&self, config: &HolonConfigFile) -> Result<()> {
        match self.save_with_outcome(config)? {
            PersistedConfigSaveOutcome::Durable => Ok(()),
            PersistedConfigSaveOutcome::ReplacedWithoutDirectorySync(error) => Err(error),
        }
    }

    /// Returns an error only if the new configuration was not installed.
    pub fn save_with_outcome(
        &self,
        config: &HolonConfigFile,
    ) -> Result<PersistedConfigSaveOutcome> {
        // Preserve the ignored legacy section on disk only. Do not put it in
        // the typed configuration, runtime snapshot, or operator surfaces.
        #[derive(Serialize)]
        struct ConfigWithIgnoredAcp<'a> {
            #[serde(flatten)]
            config: &'a HolonConfigFile,
            acp: Value,
        }
        let content = match legacy_acp_config_at(&self.path)? {
            Some(acp) => serde_json::to_vec_pretty(&ConfigWithIgnoredAcp { config, acp }),
            None => serde_json::to_vec_pretty(config),
        }
        .context("failed to serialize config")?;
        let parent = config_parent(&self.path);
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(&content)?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.path).map_err(|error| {
            anyhow!("failed to replace {}: {}", self.path.display(), error.error)
        })?;
        Ok(
            match fs::File::open(parent).and_then(|directory| directory.sync_all()) {
                Ok(()) => PersistedConfigSaveOutcome::Durable,
                Err(error) => {
                    PersistedConfigSaveOutcome::ReplacedWithoutDirectorySync(error.into())
                }
            },
        )
    }
}

fn config_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(test)]
mod tests;
