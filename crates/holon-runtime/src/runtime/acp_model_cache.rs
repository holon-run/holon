use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        RwLock,
    },
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use holon_domain::{AcpModelChoice, AcpThinkingChoice};
use serde::{Deserialize, Serialize};

use super::acp_model::{AcpModelCacheKey, AcpProbeChoices};

const CACHE_SCHEMA_VERSION: u32 = 1;

/// Advisory TTL for persisted ACP model/thinking discovery entries (7 days).
pub(crate) const DEFAULT_ACP_MODEL_CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Maximum number of `(profile_name, config_fingerprint)` entries retained on disk.
pub(crate) const MAX_ACP_MODEL_CACHE_ENTRIES: usize = 64;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Per-model thinking capabilities observed from an ACP harness.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CachedModelThinkingEntry {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) choices: Vec<AcpThinkingChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) default_level: Option<String>,
}

/// Cached thinking-level choices for one `(profile_name, config_fingerprint)`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CachedAcpThinkingChoices {
    /// Choices observed for the harness default model when no explicit model is known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) default_choices: Vec<AcpThinkingChoice>,
    /// Harness default thinking level observed on `session/new` when no explicit model is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) default_level: Option<String>,
    /// Authoritative per-model thinking capabilities keyed by harness model ID.
    ///
    /// An entry with `choices: []` means the harness explicitly advertised no
    /// `thought_level` option for that model (e.g. Orchestrator).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) by_model: BTreeMap<String, CachedModelThinkingEntry>,
}

impl CachedAcpThinkingChoices {
    /// Strictly returns thinking capabilities recorded for `model`.
    /// Never borrows another model's `default_choices`.
    pub(crate) fn entry_for_model(&self, model: &str) -> Option<&CachedModelThinkingEntry> {
        self.by_model.get(model)
    }

    /// Returns fallback choices only when no target model ID is known yet.
    pub(crate) fn choices_for_unknown_model(&self) -> &[AcpThinkingChoice] {
        &self.default_choices
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.default_choices.is_empty() && self.default_level.is_none() && self.by_model.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CachedAcpProfileChoices {
    pub(crate) models: Vec<AcpModelChoice>,
    pub(crate) thinking: CachedAcpThinkingChoices,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedCacheFile {
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, PersistedCacheEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedCacheEntry {
    profile_name: String,
    config_fingerprint: String,
    #[serde(default)]
    models: Vec<AcpModelChoice>,
    #[serde(default)]
    thinking: CachedAcpThinkingChoices,
    observed_at: DateTime<Utc>,
}

/// File-backed advisory cache for discovered ACP harness models and per-model
/// thinking capabilities (`<home_dir>/acp-model-cache.json`).
///
/// Kept outside `runtime.db` so rebuildable external discovery data never forces
/// SQLite schema migrations or contends with authoritative runtime state.
pub struct AcpModelDiscoveryCache {
    path: PathBuf,
    ttl: Duration,
    max_entries: usize,
    entries: RwLock<BTreeMap<String, PersistedCacheEntry>>,
}

impl AcpModelDiscoveryCache {
    pub fn open(path: PathBuf) -> Self {
        Self::open_with_limits(
            path,
            DEFAULT_ACP_MODEL_CACHE_TTL,
            MAX_ACP_MODEL_CACHE_ENTRIES,
        )
    }

    pub(crate) fn open_with_limits(path: PathBuf, ttl: Duration, max_entries: usize) -> Self {
        let mut entries = load_entries_best_effort(&path);
        prune_entries(&mut entries, Utc::now(), ttl, max_entries);
        Self {
            path,
            ttl,
            max_entries,
            entries: RwLock::new(entries),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn get(&self, key: &AcpModelCacheKey) -> Option<CachedAcpProfileChoices> {
        let map_key = cache_map_key(key);
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        let entry = entries.get(&map_key)?;
        if is_expired(entry.observed_at, Utc::now(), self.ttl) {
            return None;
        }
        Some(CachedAcpProfileChoices {
            models: entry.models.clone(),
            thinking: entry.thinking.clone(),
        })
    }

    pub(crate) fn save_refresh(&self, key: AcpModelCacheKey, probe: AcpProbeChoices) -> Result<()> {
        let map_key = cache_map_key(&key);
        let now = Utc::now();
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        let existing_thinking = entries
            .get(&map_key)
            .filter(|entry| !is_expired(entry.observed_at, now, self.ttl))
            .map(|entry| entry.thinking.clone())
            .unwrap_or_default();

        let mut thinking = if probe.has_thinking_advertisement {
            let mut next = existing_thinking;
            next.default_choices = probe.thinking_choices.clone();
            next.default_level = probe.current_thinking_level.clone();
            if let Some(model_id) = probe.current_model.as_deref() {
                next.by_model.insert(
                    model_id.to_owned(),
                    CachedModelThinkingEntry {
                        choices: probe.thinking_choices.clone(),
                        default_level: probe.current_thinking_level.clone(),
                    },
                );
            }
            for (model_id, entry) in probe.by_model {
                next.by_model.insert(model_id, entry);
            }
            if probe.models.is_empty() {
                next.by_model.clear();
            } else {
                next.by_model
                    .retain(|model_id, _| probe.models.iter().any(|m| m.id == *model_id));
            }
            next
        } else {
            CachedAcpThinkingChoices::default()
        };

        if probe.models.is_empty() && thinking.is_empty() {
            entries.remove(&map_key);
        } else {
            if !probe.has_thinking_advertisement {
                thinking = CachedAcpThinkingChoices::default();
            }
            entries.insert(
                map_key,
                PersistedCacheEntry {
                    profile_name: key.profile_name,
                    config_fingerprint: key.config_fingerprint,
                    models: probe.models,
                    thinking,
                    observed_at: now,
                },
            );
        }

        prune_entries(&mut entries, now, self.ttl, self.max_entries);
        write_entries_atomic(&self.path, &entries)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn save_live(
        &self,
        key: AcpModelCacheKey,
        models: Vec<AcpModelChoice>,
        has_model_advertisement: bool,
        current_model: Option<String>,
        thinking_choices: Vec<AcpThinkingChoice>,
        default_thinking_level: Option<String>,
        has_thinking_advertisement: bool,
    ) -> Result<()> {
        let map_key = cache_map_key(&key);
        let now = Utc::now();
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        let existing = entries
            .get(&map_key)
            .filter(|entry| !is_expired(entry.observed_at, now, self.ttl))
            .cloned();

        let mut next_models = if has_model_advertisement || !models.is_empty() {
            models
        } else {
            existing
                .as_ref()
                .map(|entry| entry.models.clone())
                .unwrap_or_default()
        };
        let mut next_thinking = existing
            .as_ref()
            .map(|entry| entry.thinking.clone())
            .unwrap_or_default();

        if has_thinking_advertisement {
            if let Some(model_id) = current_model.as_deref() {
                let preserved_default = next_thinking
                    .by_model
                    .get(model_id)
                    .and_then(|entry| entry.default_level.clone());
                let resolved_default = if thinking_choices.is_empty() {
                    None
                } else {
                    default_thinking_level.clone().or(preserved_default)
                };
                next_thinking.by_model.insert(
                    model_id.to_owned(),
                    CachedModelThinkingEntry {
                        choices: thinking_choices.clone(),
                        default_level: resolved_default,
                    },
                );
            }
            if next_thinking.default_choices.is_empty() && !thinking_choices.is_empty() {
                next_thinking.default_choices = thinking_choices.clone();
                if next_thinking.default_level.is_none() {
                    next_thinking.default_level = default_thinking_level.clone();
                }
            } else if current_model.is_none() {
                next_thinking.default_choices = thinking_choices.clone();
                next_thinking.default_level = if thinking_choices.is_empty() {
                    None
                } else {
                    default_thinking_level
                };
            }
        }

        if has_model_advertisement && !next_models.is_empty() {
            next_thinking
                .by_model
                .retain(|model_id, _| next_models.iter().any(|m| m.id == *model_id));
        } else if has_model_advertisement && next_models.is_empty() {
            next_models.clear();
            if !has_thinking_advertisement || thinking_choices.is_empty() {
                next_thinking = CachedAcpThinkingChoices::default();
            }
        }

        if next_models.is_empty() && next_thinking.is_empty() {
            entries.remove(&map_key);
        } else {
            entries.insert(
                map_key,
                PersistedCacheEntry {
                    profile_name: key.profile_name,
                    config_fingerprint: key.config_fingerprint,
                    models: next_models,
                    thinking: next_thinking,
                    observed_at: now,
                },
            );
        }

        prune_entries(&mut entries, now, self.ttl, self.max_entries);
        write_entries_atomic(&self.path, &entries)
    }

    pub(crate) fn replace(
        &self,
        key: AcpModelCacheKey,
        models: Vec<AcpModelChoice>,
        thinking: CachedAcpThinkingChoices,
    ) -> Result<()> {
        let map_key = cache_map_key(&key);
        let now = Utc::now();
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        if models.is_empty() && thinking.is_empty() {
            entries.remove(&map_key);
        } else {
            entries.insert(
                map_key,
                PersistedCacheEntry {
                    profile_name: key.profile_name,
                    config_fingerprint: key.config_fingerprint,
                    models,
                    thinking,
                    observed_at: now,
                },
            );
        }
        prune_entries(&mut entries, now, self.ttl, self.max_entries);
        write_entries_atomic(&self.path, &entries)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn seed_model_thinking_choices_for_test(
        &self,
        profile_name: &str,
        config_fingerprint: &str,
        model_id: &str,
        choices: Vec<AcpThinkingChoice>,
        default_level: Option<String>,
    ) -> Result<()> {
        let key = AcpModelCacheKey {
            profile_name: profile_name.to_owned(),
            config_fingerprint: config_fingerprint.to_owned(),
        };
        let map_key = cache_map_key(&key);
        let now = Utc::now();
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .entry(map_key)
            .or_insert_with(|| PersistedCacheEntry {
                profile_name: key.profile_name,
                config_fingerprint: key.config_fingerprint,
                models: Vec::new(),
                thinking: CachedAcpThinkingChoices::default(),
                observed_at: now,
            });
        entry.thinking.by_model.insert(
            model_id.to_owned(),
            CachedModelThinkingEntry {
                choices,
                default_level,
            },
        );
        entry.observed_at = now;
        prune_entries(&mut entries, now, self.ttl, self.max_entries);
        write_entries_atomic(&self.path, &entries)
    }
}

fn cache_map_key(key: &AcpModelCacheKey) -> String {
    format!("{}:{}", key.profile_name, key.config_fingerprint)
}

fn is_expired(observed_at: DateTime<Utc>, now: DateTime<Utc>, ttl: Duration) -> bool {
    let Ok(elapsed) = (now - observed_at).to_std() else {
        // Clock moved backwards slightly; treat future timestamps as fresh.
        return false;
    };
    elapsed > ttl
}

fn prune_entries(
    entries: &mut BTreeMap<String, PersistedCacheEntry>,
    now: DateTime<Utc>,
    ttl: Duration,
    max_entries: usize,
) {
    entries.retain(|_, entry| !is_expired(entry.observed_at, now, ttl));
    if entries.len() <= max_entries {
        return;
    }
    let mut keys_by_age: Vec<(DateTime<Utc>, String)> = entries
        .iter()
        .map(|(k, v)| (v.observed_at, k.clone()))
        .collect();
    keys_by_age.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let overflow = entries.len().saturating_sub(max_entries);
    for (_, key) in keys_by_age.into_iter().take(overflow) {
        entries.remove(&key);
    }
}

fn load_entries_best_effort(path: &Path) -> BTreeMap<String, PersistedCacheEntry> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "failed to read ACP model discovery cache; starting empty"
            );
            return BTreeMap::new();
        }
    };
    match serde_json::from_slice::<PersistedCacheFile>(&bytes) {
        Ok(file) if file.version == CACHE_SCHEMA_VERSION => file.entries,
        Ok(file) => {
            tracing::info!(
                path = %path.display(),
                version = file.version,
                expected = CACHE_SCHEMA_VERSION,
                "ignoring ACP model discovery cache with mismatched schema version"
            );
            BTreeMap::new()
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "ignoring corrupt ACP model discovery cache; starting empty"
            );
            BTreeMap::new()
        }
    }
}

fn write_entries_atomic(
    path: &Path,
    entries: &BTreeMap<String, PersistedCacheEntry>,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("create ACP model cache directory {}", parent.display()))?;
    let payload = PersistedCacheFile {
        version: CACHE_SCHEMA_VERSION,
        entries: entries.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&payload).context("serialize ACP model cache")?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".acp-model-cache.{}.{}.tmp", std::process::id(), seq);
    let tmp_path = parent.join(tmp_name);
    if let Err(error) = std::fs::write(&tmp_path, bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error).with_context(|| {
            format!(
                "write temporary ACP model cache file {}",
                tmp_path.display()
            )
        });
    }
    if let Err(error) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error).with_context(|| {
            format!("atomically replace ACP model cache file {}", path.display())
        });
    }
    Ok(())
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
#[path = "acp_model_cache_tests.rs"]
mod tests;
