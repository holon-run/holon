pub use holon_client::wire::{
    ModelConfigMigrationField, ModelConfigMigrationReport, ModelConfigMigrationStatus,
    ModelConfigMigrationStoreReport,
};

use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

use anyhow::{anyhow, Context, Result};
use rusqlite::params;
use serde_json::Value;

use crate::{
    config::{
        load_persisted_config_at, HolonConfigFile, ModelRouteRef, PersistedConfigTransaction,
    },
    runtime_db::{RuntimeDb, RuntimeStateTransitionConflict},
    types::AgentState,
};

const AGENT_MODEL_ROUTE_FIELDS: [&str; 4] = [
    "model_override",
    "pending_fallback_model",
    "last_requested_model",
    "last_active_model",
];

#[derive(Debug)]
struct ConfigInspection {
    original: Value,
    config: HolonConfigFile,
    report: ModelConfigMigrationStoreReport,
}

#[derive(Debug)]
struct AgentStateMutation {
    agent_id: String,
    expected_payload_json: String,
    payload_json: String,
}

#[derive(Debug)]
struct AgentStateInspection {
    mutations: Vec<AgentStateMutation>,
    report: ModelConfigMigrationStoreReport,
}

/// A fresh plan is prepared after the Host has reserved every affected owner.
/// The configuration file and SQLite remain separate stores, as before.
pub(crate) struct PreparedModelConfigMigration {
    config_file_path: PathBuf,
    runtime_db_path: PathBuf,
    config: ConfigInspection,
    agent_state: AgentStateInspection,
}

impl PreparedModelConfigMigration {
    pub(crate) fn affected_agent_ids(&self) -> Vec<String> {
        self.agent_state
            .mutations
            .iter()
            .map(|mutation| mutation.agent_id.clone())
            .collect()
    }

    pub(crate) fn ok(&self) -> bool {
        all_fields_valid(&self.config.report) && all_fields_valid(&self.agent_state.report)
    }

    pub(crate) fn candidate_states(&self) -> Result<Vec<AgentState>> {
        self.agent_state
            .mutations
            .iter()
            .map(|mutation| {
                serde_json::from_str(&mutation.payload_json)
                    .with_context(|| format!("decoding migrated state for {}", mutation.agent_id))
            })
            .collect()
    }

    pub(crate) fn write_config(&mut self) -> Result<()> {
        if self.ok() && self.config.report.changed {
            let transaction = PersistedConfigTransaction::begin(&self.config_file_path)?;
            anyhow::ensure!(
                serde_json::to_value(transaction.load()?)? == self.config.original,
                "config changed while preparing model migration; inspect and retry"
            );
            let backup_path = backup_config_once(&self.config_file_path)?;
            transaction.save(&self.config.config)?;
            self.config.report.backup_path = backup_path;
        }
        Ok(())
    }

    pub(crate) fn commit_agent_states(&self, runtime_db: &RuntimeDb) -> Result<()> {
        if self.ok() && self.agent_state.report.changed {
            write_agent_state_mutations(runtime_db, &self.agent_state.mutations)?;
        }
        Ok(())
    }

    pub(crate) fn into_report(self, write: bool) -> ModelConfigMigrationReport {
        ModelConfigMigrationReport {
            ok: self.ok(),
            write,
            changed: self.config.report.changed || self.agent_state.report.changed,
            config_file_path: self.config_file_path,
            runtime_db_path: self.runtime_db_path,
            config: self.config.report,
            agent_state: self.agent_state.report,
        }
    }
}

pub(crate) fn prepare_model_config_migration(
    config_file_path: &Path,
    runtime_db: &RuntimeDb,
) -> Result<PreparedModelConfigMigration> {
    Ok(PreparedModelConfigMigration {
        config_file_path: config_file_path.to_path_buf(),
        runtime_db_path: runtime_db.path().to_path_buf(),
        config: inspect_config(config_file_path)?,
        agent_state: inspect_agent_state(runtime_db)?,
    })
}

/// Offline callers hold the daemon maintenance lock before applying this plan.
/// Online callers use RuntimeHost::migrate_model_config_routes instead.
pub fn migrate_model_config_routes(
    config_file_path: &Path,
    runtime_db: &RuntimeDb,
    write: bool,
) -> Result<ModelConfigMigrationReport> {
    let mut prepared = prepare_model_config_migration(config_file_path, runtime_db)?;
    if write && prepared.ok() {
        prepared.write_config()?;
        prepared.commit_agent_states(runtime_db)?;
    }
    Ok(prepared.into_report(write))
}

fn inspect_config(path: &Path) -> Result<ConfigInspection> {
    let mut config = load_persisted_config_at(path)?;
    let original = serde_json::to_value(&config)?;
    let mut report = ModelConfigMigrationStoreReport::default();

    inspect_optional_route(
        "model.default",
        &mut config.model.default,
        false,
        &mut report,
    );
    for (index, value) in config.model.fallbacks.iter_mut().enumerate() {
        inspect_route_value(
            format!("model.fallbacks[{index}]"),
            value,
            false,
            &mut report,
        );
    }
    inspect_optional_route(
        "vision.default",
        &mut config.vision.default,
        false,
        &mut report,
    );
    inspect_optional_route(
        "image_generation.default",
        &mut config.image_generation.default,
        true,
        &mut report,
    );

    Ok(ConfigInspection {
        original,
        config,
        report,
    })
}

fn inspect_optional_route(
    location: &str,
    value: &mut Option<String>,
    allow_auto: bool,
    report: &mut ModelConfigMigrationStoreReport,
) {
    if allow_auto
        && value
            .as_deref()
            .is_some_and(|current| current.trim().eq_ignore_ascii_case("auto"))
    {
        let current = value.take().unwrap_or_default();
        report.changed = true;
        report.fields.push(ModelConfigMigrationField {
            location: location.to_string(),
            status: ModelConfigMigrationStatus::Legacy,
            current,
            proposed: Some("<unset>".into()),
            error: None,
        });
        return;
    }

    if let Some(value) = value {
        inspect_route_value(location.to_string(), value, allow_auto, report);
    }
}

fn inspect_route_value(
    location: String,
    value: &mut String,
    allow_auto: bool,
    report: &mut ModelConfigMigrationStoreReport,
) {
    let current = value.clone();
    if allow_auto && current.trim().eq_ignore_ascii_case("auto") {
        report.fields.push(ModelConfigMigrationField {
            location,
            status: ModelConfigMigrationStatus::Canonical,
            current,
            proposed: None,
            error: None,
        });
        return;
    }

    match ModelRouteRef::parse_compatible(&current) {
        Ok(route_ref) => {
            let canonical = route_ref.as_string();
            let is_canonical = current == canonical;
            if !is_canonical {
                *value = canonical.clone();
                report.changed = true;
            }
            report.fields.push(ModelConfigMigrationField {
                location,
                status: if is_canonical {
                    ModelConfigMigrationStatus::Canonical
                } else {
                    ModelConfigMigrationStatus::Legacy
                },
                current,
                proposed: (!is_canonical).then_some(canonical),
                error: None,
            });
        }
        Err(error) => report.fields.push(ModelConfigMigrationField {
            location,
            status: ModelConfigMigrationStatus::Invalid,
            current,
            proposed: None,
            error: Some(error.to_string()),
        }),
    }
}

fn inspect_agent_state(runtime_db: &RuntimeDb) -> Result<AgentStateInspection> {
    let rows = runtime_db.with_read(|connection| {
        let mut statement = connection
            .prepare("SELECT agent_id, payload_json FROM agent_states ORDER BY agent_id")?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let mut mutations = Vec::new();
    let mut report = ModelConfigMigrationStoreReport::default();

    for (agent_id, payload_json) in rows {
        let mut payload: Value = serde_json::from_str(&payload_json)
            .with_context(|| format!("failed to parse agent state payload for {agent_id}"))?;
        let object = payload
            .as_object_mut()
            .ok_or_else(|| anyhow!("agent state payload for {agent_id} must be a JSON object"))?;
        let mut row_changed = false;

        for field in AGENT_MODEL_ROUTE_FIELDS {
            let Some(value) = object.get_mut(field) else {
                continue;
            };
            if value.is_null() {
                continue;
            }
            let Some(raw) = value.as_str() else {
                report.fields.push(ModelConfigMigrationField {
                    location: format!("agent_states[{agent_id}].{field}"),
                    status: ModelConfigMigrationStatus::Invalid,
                    current: value.to_string(),
                    proposed: None,
                    error: Some("model route value must be a string or null".into()),
                });
                continue;
            };
            let current = raw.to_string();
            match ModelRouteRef::parse_compatible(&current) {
                Ok(route_ref) => {
                    let canonical = route_ref.as_string();
                    let is_canonical = current == canonical;
                    if !is_canonical {
                        *value = Value::String(canonical.clone());
                        row_changed = true;
                        report.changed = true;
                    }
                    report.fields.push(ModelConfigMigrationField {
                        location: format!("agent_states[{agent_id}].{field}"),
                        status: if is_canonical {
                            ModelConfigMigrationStatus::Canonical
                        } else {
                            ModelConfigMigrationStatus::Legacy
                        },
                        current,
                        proposed: (!is_canonical).then_some(canonical),
                        error: None,
                    });
                }
                Err(error) => report.fields.push(ModelConfigMigrationField {
                    location: format!("agent_states[{agent_id}].{field}"),
                    status: ModelConfigMigrationStatus::Invalid,
                    current,
                    proposed: None,
                    error: Some(error.to_string()),
                }),
            }
        }

        if row_changed {
            mutations.push(AgentStateMutation {
                agent_id,
                expected_payload_json: payload_json,
                payload_json: serde_json::to_string(&payload)?,
            });
        }
    }

    Ok(AgentStateInspection { mutations, report })
}

fn all_fields_valid(report: &ModelConfigMigrationStoreReport) -> bool {
    report.fields.iter().all(|field| {
        matches!(
            field.status,
            ModelConfigMigrationStatus::Canonical | ModelConfigMigrationStatus::Legacy
        )
    })
}

fn backup_config_once(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let backup_path = path.with_extension("json.model-route-migration.bak");
    if !backup_path.exists() {
        fs::copy(path, &backup_path).with_context(|| {
            format!(
                "failed to back up {} to {}",
                path.display(),
                backup_path.display()
            )
        })?;
        OpenOptions::new()
            .read(true)
            .open(&backup_path)?
            .sync_all()
            .with_context(|| format!("failed to sync {}", backup_path.display()))?;
    }
    Ok(Some(backup_path))
}

fn write_agent_state_mutations(
    runtime_db: &RuntimeDb,
    mutations: &[AgentStateMutation],
) -> Result<()> {
    runtime_db.transaction(|transaction| {
        for mutation in mutations {
            let changed = transaction.execute(
                "UPDATE agent_states SET payload_json = ?1 WHERE agent_id = ?2 AND payload_json = ?3",
                params![mutation.payload_json, mutation.agent_id, mutation.expected_payload_json],
            )?;
            if changed != 1 {
                return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                    "agent_state", &mutation.agent_id,
                ).into());
            }
        }
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
