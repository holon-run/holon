use super::*;
use crate::{config::save_persisted_config_at, types::AgentState};
use serde_json::json;
use tempfile::TempDir;

struct Fixture {
    _temp_dir: TempDir,
    config_path: PathBuf,
    runtime_db: RuntimeDb,
}

impl Fixture {
    fn new(config: &HolonConfigFile) -> Result<Self> {
        let temp_dir = tempfile::tempdir()?;
        let config_path = temp_dir.path().join("config.json");
        save_persisted_config_at(&config_path, config)?;
        let runtime_db = RuntimeDb::open_and_migrate(
            temp_dir.path().join("runtime.sqlite"),
            temp_dir.path().join("runtime.lock"),
        )?;
        Ok(Self {
            _temp_dir: temp_dir,
            config_path,
            runtime_db,
        })
    }

    fn insert_agent_payload(&self, agent_id: &str, model: &str) -> Result<String> {
        self.runtime_db
            .agent_states()
            .upsert_for_fixture(&AgentState::new(agent_id))?;
        let mut payload = serde_json::to_value(AgentState::new(agent_id))?;
        payload["model_override"] = json!(model);
        payload["pending_fallback_model"] = json!(model);
        payload["last_requested_model"] = json!(model);
        payload["last_active_model"] = json!(model);
        let payload_json = serde_json::to_string(&payload)?;
        self.runtime_db.connection()?.execute(
            "UPDATE agent_states SET payload_json = ?1 WHERE agent_id = ?2",
            params![payload_json, agent_id],
        )?;
        Ok(payload_json)
    }

    fn agent_payload(&self, agent_id: &str) -> Result<String> {
        Ok(self.runtime_db.connection()?.query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )?)
    }
}

fn legacy_config() -> HolonConfigFile {
    let mut config = HolonConfigFile::default();
    config.model.default = Some("openai/gpt-5.4".into());
    config.model.fallbacks = vec![
        "openrouter/anthropic/claude-3.5-sonnet".into(),
        "volcengine/doubao-seedream-5.0-lite".into(),
    ];
    config.vision.default = Some("openai/gpt-5.4".into());
    config.image_generation.default = Some("auto".into());
    config
}

fn canonical(value: &str) -> String {
    ModelRouteRef::parse_compatible(value).unwrap().as_string()
}

#[test]
fn dry_run_reports_changes_without_writing_either_store() -> Result<()> {
    let fixture = Fixture::new(&legacy_config())?;
    let original_config = fs::read(&fixture.config_path)?;
    let original_agent = fixture.insert_agent_payload("agent-a", "openai/gpt-5.4")?;

    let report = migrate_model_config_routes(&fixture.config_path, &fixture.runtime_db, false)?;

    assert!(report.ok);
    assert!(!report.write);
    assert!(report.changed);
    assert!(report.config.changed);
    assert!(report.agent_state.changed);
    assert_eq!(fs::read(&fixture.config_path)?, original_config);
    assert_eq!(fixture.agent_payload("agent-a")?, original_agent);
    assert!(!fixture
        .config_path
        .with_extension("json.model-route-migration.bak")
        .exists());
    Ok(())
}

#[test]
fn write_creates_one_backup_and_is_idempotent() -> Result<()> {
    let fixture = Fixture::new(&legacy_config())?;
    let original_config = fs::read(&fixture.config_path)?;
    fixture.insert_agent_payload("agent-a", "volcengine/doubao-seedream-5.0-lite")?;

    let first = migrate_model_config_routes(&fixture.config_path, &fixture.runtime_db, true)?;
    assert!(first.ok);
    assert!(first.changed);
    let backup_path = first.config.backup_path.expect("config backup");
    assert_eq!(fs::read(&backup_path)?, original_config);

    let migrated = load_persisted_config_at(&fixture.config_path)?;
    assert_eq!(
        migrated.model.default.as_deref(),
        Some(canonical("openai/gpt-5.4").as_str())
    );
    assert_eq!(
        migrated.model.fallbacks,
        vec![
            canonical("openrouter/anthropic/claude-3.5-sonnet"),
            canonical("volcengine/doubao-seedream-5.0-lite"),
        ]
    );
    assert!(migrated.image_generation.default.is_none());
    let agent: Value = serde_json::from_str(&fixture.agent_payload("agent-a")?)?;
    let expected_agent = canonical("volcengine/doubao-seedream-5.0-lite");
    for field in AGENT_MODEL_ROUTE_FIELDS {
        assert_eq!(agent[field].as_str(), Some(expected_agent.as_str()));
    }

    let config_after_first = fs::read(&fixture.config_path)?;
    let agent_after_first = fixture.agent_payload("agent-a")?;
    let second = migrate_model_config_routes(&fixture.config_path, &fixture.runtime_db, true)?;
    assert!(second.ok);
    assert!(!second.changed);
    assert!(!second.config.changed);
    assert!(!second.agent_state.changed);
    assert!(second.config.backup_path.is_none());
    assert_eq!(fs::read(&fixture.config_path)?, config_after_first);
    assert_eq!(fixture.agent_payload("agent-a")?, agent_after_first);
    assert_eq!(fs::read(&backup_path)?, original_config);
    Ok(())
}

#[test]
fn invalid_preflight_prevents_partial_writes() -> Result<()> {
    let fixture = Fixture::new(&legacy_config())?;
    let original_config = fs::read(&fixture.config_path)?;
    let original_agent = fixture.insert_agent_payload("agent-a", "not-a-model-ref")?;

    let report = migrate_model_config_routes(&fixture.config_path, &fixture.runtime_db, true)?;

    assert!(!report.ok);
    assert!(report.changed);
    assert!(report.config.changed);
    assert!(!report.agent_state.changed);
    assert!(report
        .agent_state
        .fields
        .iter()
        .all(|field| field.status == ModelConfigMigrationStatus::Invalid));
    assert_eq!(fs::read(&fixture.config_path)?, original_config);
    assert_eq!(fixture.agent_payload("agent-a")?, original_agent);
    assert!(!fixture
        .config_path
        .with_extension("json.model-route-migration.bak")
        .exists());
    Ok(())
}

#[test]
fn agent_state_batch_rolls_back_when_any_update_fails() -> Result<()> {
    let mut config = HolonConfigFile::default();
    config.model.default = Some(canonical("openai/gpt-5.4"));
    let fixture = Fixture::new(&config)?;
    let original_a = fixture.insert_agent_payload("agent-a", "openai/gpt-5.4")?;
    let original_b = fixture.insert_agent_payload("agent-b", "openai/gpt-5.4")?;
    fixture.runtime_db.connection()?.execute_batch(
        "CREATE TRIGGER reject_agent_b_model_route_migration
             BEFORE UPDATE OF payload_json ON agent_states
             WHEN OLD.agent_id = 'agent-b'
             BEGIN
               SELECT RAISE(ABORT, 'reject agent-b migration');
             END;",
    )?;

    let error = migrate_model_config_routes(&fixture.config_path, &fixture.runtime_db, true)
        .expect_err("second update should abort the transaction");

    assert!(error.to_string().contains("reject agent-b migration"));
    assert_eq!(fixture.agent_payload("agent-a")?, original_a);
    assert_eq!(fixture.agent_payload("agent-b")?, original_b);
    Ok(())
}
#[test]
fn prepared_config_rejects_a_concurrent_header_update() -> Result<()> {
    let fixture = Fixture::new(&legacy_config())?;
    let mut prepared = prepare_model_config_migration(&fixture.config_path, &fixture.runtime_db)?;
    let transaction = PersistedConfigTransaction::begin(&fixture.config_path)?;
    let mut newer = transaction.load()?;
    crate::config::set_provider_headers(
        &mut newer,
        &crate::config::ProviderId::parse("openai")?,
        None,
        &["x-concurrent=preserve".into()],
    )?;
    transaction.save(&newer)?;
    drop(transaction);
    let saved = fs::read(&fixture.config_path)?;

    let error = prepared.write_config().expect_err("stale config must fail");
    assert!(error.to_string().contains("config changed"));
    assert_eq!(fs::read(&fixture.config_path)?, saved);
    assert!(prepared.config.report.backup_path.is_none());
    Ok(())
}

#[test]
fn prepared_agent_batch_rejects_a_concurrently_changed_payload() -> Result<()> {
    let fixture = Fixture::new(&HolonConfigFile::default())?;
    fixture.insert_agent_payload("agent-a", "openai/gpt-5.4")?;
    fixture.insert_agent_payload("agent-b", "openai/gpt-5.4")?;
    let prepared = prepare_model_config_migration(&fixture.config_path, &fixture.runtime_db)?;
    let original_a = fixture.agent_payload("agent-a")?;
    let mut newer: Value = serde_json::from_str(&fixture.agent_payload("agent-b")?)?;
    newer["turn_index"] = json!(29);
    let newer = serde_json::to_string(&newer)?;
    fixture.runtime_db.connection()?.execute(
        "UPDATE agent_states SET payload_json = ?1 WHERE agent_id = ?2",
        params![newer, "agent-b"],
    )?;
    let error = prepared
        .commit_agent_states(&fixture.runtime_db)
        .expect_err("stale batch must fail");
    assert!(error
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .is_some());
    assert_eq!(fixture.agent_payload("agent-a")?, original_a);
    assert_eq!(fixture.agent_payload("agent-b")?, newer);
    Ok(())
}
