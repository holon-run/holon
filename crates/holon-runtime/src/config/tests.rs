#[test]
fn runtime_db_readers_load_validation_and_restart_boundary() {
    let home = tempdir().unwrap();
    let path = persisted_config_path(home.path());
    let mut stored = HolonConfigFile::default();
    set_config_key(&mut stored, "model.default", "openai/gpt-5.4").unwrap();
    save_persisted_config_at(&path, &stored).unwrap();
    let initial = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    set_config_key(
        &mut stored,
        "runtime.db_readers.ordinary_max_connections",
        "8",
    )
    .unwrap();
    set_config_key(
        &mut stored,
        "runtime.db_readers.preparation_max_connections",
        "2",
    )
    .unwrap();
    save_persisted_config_at(&path, &stored).unwrap();
    let reloaded = initial.reload_runtime_config().unwrap();
    assert_eq!(
        reloaded.stored_config.runtime.db_readers,
        initial.stored_config.runtime.db_readers
    );
    let restarted = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    assert_eq!(
        restarted
            .stored_config
            .runtime
            .db_readers
            .resolve()
            .unwrap(),
        crate::runtime_db::RuntimeDbReaderConfig::new(8, 2).unwrap()
    );
    stored.runtime.db_readers.ordinary_max_connections = Some(60);
    stored.runtime.db_readers.preparation_max_connections = None;
    save_persisted_config_at(&path, &stored).unwrap();
    let legacy_ordinary_60 = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    assert_eq!(
        legacy_ordinary_60
            .stored_config
            .runtime
            .db_readers
            .resolve()
            .unwrap(),
        crate::runtime_db::RuntimeDbReaderConfig::new(60, 4).unwrap()
    );
    for (ordinary, preparation) in [(0, 1), (1, 0), (60, 8), (63, 2), (u32::MAX, u32::MAX)] {
        stored.runtime.db_readers.ordinary_max_connections = Some(ordinary);
        stored.runtime.db_readers.preparation_max_connections = Some(preparation);
        save_persisted_config_at(&path, &stored).unwrap();
        let error = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap_err();
        assert!(
            error.to_string().contains("runtime.db_readers"),
            "{error:#}"
        );
    }
}

#[test]
fn invalid_persisted_auth_degrades_for_inspection_and_fails_closed_for_runtime() {
    let home = tempdir().unwrap();
    let path = persisted_config_path(home.path());
    // The locked state from issue #4725: local mode with an oidc section.
    std::fs::write(
        &path,
        r#"{"model":{"default":"openai/gpt-5.4","fallbacks":[]},"auth":{"mode":"local","oidc":{"issuer_url":"https://sso.example.com","client_id":"holon"}}}"#,
    )
    .unwrap();

    // Runtime loads stay fail-closed and point at the atomic migration.
    let error = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("persisted auth config is invalid"),
        "{message}"
    );
    assert!(
        message.contains("OIDC configuration is not allowed when auth mode is local"),
        "{message}"
    );
    assert!(
        message.contains("holon config set auth --file"),
        "{message}"
    );

    // Config-inspection loads degrade to local auth so config
    // get/set/unset stay usable for repairs.
    let config =
        AppConfig::load_with_home_for_config_inspection(Some(home.path().to_path_buf())).unwrap();
    assert_eq!(
        config.auth.mode,
        holon_config::authentication::AuthenticationMode::Local
    );
    assert!(config.auth.oidc.is_none());

    // The atomic whole-section write repairs the section and runtime loads
    // succeed again.
    let mut stored = HolonConfigFile::default();
    set_config_key(&mut stored, "model.default", "openai/gpt-5.4").unwrap();
    set_config_key(
        &mut stored,
        "auth",
        r#"{"mode":"oidc","oidc":{"issuer_url":"https://auth.example.com/realms/holon","client_id":"holon"}}"#,
    )
    .unwrap();
    save_persisted_config_at(&path, &stored).unwrap();
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    assert_eq!(
        config.auth.mode,
        holon_config::authentication::AuthenticationMode::Oidc
    );
    assert_eq!(config.auth.oidc.as_ref().unwrap().client_id, "holon");
}

#[test]
fn app_config_budget_defaults_match_context_and_catalog_defaults() {
    let mut env = EnvVarGuard::unset_many(&[
        "HOLON_PROMPT_BUDGET_ESTIMATED_TOKENS",
        "HOLON_COMPACTION_TRIGGER_ESTIMATED_TOKENS",
        "HOLON_COMPACTION_KEEP_RECENT_ESTIMATED_TOKENS",
    ]);
    env.set_var("HOLON_MODEL", "openai@default/gpt-5.4");
    let home = tempdir().unwrap();
    let config = AppConfig::load_with_home(Some(home.path().into())).unwrap();
    let base = ContextConfig::default();
    assert_eq!(
        config.prompt_budget_estimated_tokens,
        base.prompt_budget_estimated_tokens
    );
    assert_eq!(
        config.compaction_trigger_estimated_tokens,
        base.compaction_trigger_estimated_tokens,
    );
    assert_eq!(
        config.compaction_keep_recent_estimated_tokens,
        base.compaction_keep_recent_estimated_tokens,
    );
    let policy = RuntimeModelCatalog::from_config(&config).resolved_model_policy(
        &base,
        Some(&route_ref("openai@default/budget-test-unknown")),
    );
    assert_eq!(policy.context_window_tokens, None);
    assert_eq!(policy.prompt_budget_estimated_tokens, 128_000);
    assert_eq!(policy.compaction_trigger_estimated_tokens, 108_800);
    assert_eq!(policy.compaction_keep_recent_estimated_tokens, 41_344);
}

#[test]
fn app_config_budget_environment_is_explicit_snapshotted_and_not_persisted() {
    use crate::model_catalog::{ModelMetadataField, ModelMetadataOrigin};

    let mut env = EnvVarGuard::unset_many(&[
        "HOLON_COMPACTION_TRIGGER_ESTIMATED_TOKENS",
        "HOLON_COMPACTION_KEEP_RECENT_ESTIMATED_TOKENS",
    ]);
    env.set_var("HOLON_MODEL", "openai@default/gpt-5.4");
    env.set_var("HOLON_PROMPT_BUDGET_ESTIMATED_TOKENS", "128000");
    let home = tempdir().unwrap();
    let config = AppConfig::load_with_home(Some(home.path().into())).unwrap();
    assert_eq!(config.prompt_budget_estimated_tokens, 128_000);
    assert_eq!(config.compaction_trigger_estimated_tokens, 108_800);
    assert_eq!(config.compaction_keep_recent_estimated_tokens, 41_344);
    env.set_var("HOLON_PROMPT_BUDGET_ESTIMATED_TOKENS", "512");

    for config in [config.clone(), config.reload_runtime_config().unwrap()] {
        let catalog = RuntimeModelCatalog::from_config(&config);
        let policy = catalog.resolved_model_policy(&ContextConfig::default(), None);
        assert_eq!(policy.prompt_budget_estimated_tokens, 128_000);
        assert_eq!(policy.compaction_trigger_estimated_tokens, 108_800);
        assert_eq!(policy.compaction_keep_recent_estimated_tokens, 41_344);
        assert_eq!(
            policy
                .evidence
                .source_for(ModelMetadataField::PromptBudgetEstimatedTokens),
            Some(ModelMetadataOrigin::EnvironmentOverride),
        );
        assert_eq!(
            policy
                .evidence
                .source_for(ModelMetadataField::CompactionTriggerEstimatedTokens),
            Some(ModelMetadataOrigin::Derived),
        );
        let persisted = serde_json::to_value(&config.stored_config).unwrap();
        assert!(persisted
            .pointer("/runtime/context_budget_overrides")
            .is_none());
    }
}

#[test]
fn app_config_explicit_small_budget_derives_compression_and_preserves_overrides() {
    let mut env = EnvVarGuard::new();
    env.set_var("HOLON_MODEL", "openai@default/gpt-5.4");
    env.set_var("HOLON_PROMPT_BUDGET_ESTIMATED_TOKENS", "1000");
    env.set_var("HOLON_COMPACTION_TRIGGER_ESTIMATED_TOKENS", "700");
    env.set_var("HOLON_COMPACTION_KEEP_RECENT_ESTIMATED_TOKENS", "200");
    let home = tempdir().unwrap();
    let config = AppConfig::load_with_home(Some(home.path().into())).unwrap();
    let catalog = RuntimeModelCatalog::from_config(&config);
    for route in [
        "openai@default/gpt-5.4",
        "openai@default/budget-test-unknown",
        "opencode-go@default/iceman-contributor-free",
    ] {
        let policy =
            catalog.resolved_model_policy(&ContextConfig::default(), Some(&route_ref(route)));
        assert_eq!(policy.prompt_budget_estimated_tokens, 1_000);
        assert_eq!(policy.compaction_trigger_estimated_tokens, 700);
        assert_eq!(policy.compaction_keep_recent_estimated_tokens, 200);
    }
    env.unset_var("HOLON_COMPACTION_TRIGGER_ESTIMATED_TOKENS");
    env.unset_var("HOLON_COMPACTION_KEEP_RECENT_ESTIMATED_TOKENS");
    let config = AppConfig::load_with_home(Some(home.path().into())).unwrap();
    assert_eq!(config.compaction_trigger_estimated_tokens, 850);
    assert_eq!(config.compaction_keep_recent_estimated_tokens, 323);
}

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::MutexGuard;

use serde_json::{json, Value};
use tempfile::tempdir;

use crate::context::ContextConfig;
use crate::model_catalog::ModelRuntimeOverride;
use crate::model_discovery::ModelDiscoveryCacheFile;

use crate::config::{
    built_in_provider_registry_with_settings, credential_store_path, get_config_key,
    load_persisted_config_at, persisted_config_path, provider_registry_for_tests,
    save_persisted_config_at, set_config_key, set_credential_profile_at, unset_config_key,
    AppConfig, ControlAuthMode, ControlTransportKind, CredentialKind, CredentialSource,
    CredentialStoreFile, DaemonDiskMonitorConfig, DaemonDiskThresholdSource, HolonConfigFile,
    ModelConfigFile, ModelRouteCapability, ModelRouteRef, ModelsConfigFile, ProviderAuthConfig,
    ProviderConfigFile, ProviderEndpointConfigFile, ProviderEndpointId, ProviderId,
    ProviderPlanConfigFile, ProviderRuntimeConfig, ProviderTransportKind, RuntimeModelCatalog,
    XSearchRuntimeConfig, DEFAULT_LOCAL_AGENT_ID, DEFAULT_X_SEARCH_MODEL,
    OPENAI_CODEX_CREDENTIAL_PROFILE,
};

struct EnvVarSnapshot {
    key: &'static str,
    original: Option<std::ffi::OsString>,
}

struct EnvVarGuard {
    snapshots: Vec<EnvVarSnapshot>,
    _lock: MutexGuard<'static, ()>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let mut guard = Self::new();
        guard.set_var(key, value);
        guard
    }

    fn unset(key: &'static str) -> Self {
        let mut guard = Self::new();
        guard.unset_var(key);
        guard
    }

    fn unset_many(keys: &[&'static str]) -> Self {
        let mut guard = Self::new();
        for key in keys {
            guard.unset_var(key);
        }
        guard
    }

    fn set_and_unset(
        set_vars: &[(&'static str, &std::ffi::OsStr)],
        unset_vars: &[&'static str],
    ) -> Self {
        let mut guard = Self::new();
        for (key, value) in set_vars {
            guard.set_var(key, value);
        }
        for key in unset_vars {
            guard.unset_var(key);
        }
        guard
    }

    fn new() -> Self {
        Self {
            snapshots: Vec::new(),
            _lock: crate::test_env::lock_env(),
        }
    }

    fn set_var(&mut self, key: &'static str, value: impl AsRef<std::ffi::OsStr>) {
        self.snapshots.push(EnvVarSnapshot {
            key,
            original: std::env::var_os(key),
        });
        std::env::set_var(key, value);
    }

    fn unset_var(&mut self, key: &'static str) {
        self.snapshots.push(EnvVarSnapshot {
            key,
            original: std::env::var_os(key),
        });
        std::env::remove_var(key);
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        for snapshot in self.snapshots.iter().rev() {
            if let Some(value) = &snapshot.original {
                std::env::set_var(snapshot.key, value);
            } else {
                std::env::remove_var(snapshot.key);
            }
        }
    }
}

struct TestAppConfigFixture {
    _home_dir: tempfile::TempDir,
    _workspace_dir: tempfile::TempDir,
    config: AppConfig,
}

fn route_ref(value: &str) -> ModelRouteRef {
    ModelRouteRef::parse_compatible(value).unwrap()
}

fn test_app_config(default_model: &str, fallback_models: &[&str]) -> TestAppConfigFixture {
    let home_dir = tempdir().unwrap();
    let workspace_dir = tempdir().unwrap();
    let home_path = home_dir.path().to_path_buf();
    let workspace_path = workspace_dir.path().to_path_buf();
    let config = AppConfig {
        default_agent_id: "default".into(),
        default_agent_explicitly_configured: false,
        http_addr: "127.0.0.1:0".into(),
        callback_base_url: "http://127.0.0.1:0".into(),
        user_home_dir: None,
        home_dir: home_path.clone(),
        data_dir: home_path.clone(),
        socket_path: home_path.join("run").join("holon.sock"),
        workspace_dir: workspace_path,
        context_window_messages: 8,
        context_window_briefs: 8,
        compaction_trigger_messages: 10,
        compaction_keep_recent_messages: 4,
        prompt_budget_estimated_tokens: 4096,
        compaction_trigger_estimated_tokens: 2048,
        compaction_keep_recent_estimated_tokens: 768,
        recent_episode_candidates: 12,
        max_relevant_episodes: 3,
        control_token: Some("control-value".into()),
        control_auth_mode: ControlAuthMode::Auto,
        auth: Default::default(),
        api_cors: Default::default(),
        api_projection: Default::default(),
        local_apps: Default::default(),
        config_file_path: home_path.join("config.json"),
        stored_config: Default::default(),
        default_model: route_ref(default_model),
        fallback_models: fallback_models
            .iter()
            .map(|value| route_ref(value))
            .collect(),
        vision_model: None,
        image_generation_model: None,
        vision_candidate_models: Vec::new(),
        runtime_max_output_tokens: 8192,
        default_tool_output_tokens: crate::tool::helpers::DEFAULT_TOOL_OUTPUT_TOKENS as u32,
        max_tool_output_tokens: crate::tool::helpers::MAX_TOOL_OUTPUT_TOKENS as u32,
        command_task_output_retention_bytes: 8 * 1024 * 1024,
        command_task_output_quota_bytes: 64 * 1024 * 1024,
        daemon_disk_monitor: Default::default(),
        disable_provider_fallback: false,
        tui_alternate_screen: crate::config::AltScreenMode::Auto,
        validated_model_overrides: HashMap::new(),
        validated_unknown_model_fallback: None,
        model_discovery_cache: ModelDiscoveryCacheFile::default(),
        providers: provider_registry_for_tests(
            Some("openai-key"),
            Some("anthropic-token"),
            PathBuf::from("/tmp/codex-home"),
        ),
        web_config: crate::web::WebConfig::default(),
    };
    TestAppConfigFixture {
        _home_dir: home_dir,
        _workspace_dir: workspace_dir,
        config,
    }
}

#[test]
fn disabled_x_search_config_is_unavailable() {
    let mut fixture = test_app_config("openai/gpt-4o-mini", &[]);
    fixture.config.stored_config.x_search.enabled = Some(false);
    assert!(XSearchRuntimeConfig::from_app_config(&fixture.config)
        .unwrap()
        .is_none());
}

#[test]
fn x_search_auto_enables_with_xai_credential_and_supports_model_override() {
    let mut fixture = test_app_config("openai/gpt-4o-mini", &[]);
    let mut xai = fixture
        .config
        .providers
        .get(&ProviderId::openai())
        .unwrap()
        .clone();
    let xai_id = ProviderId::parse("xai").unwrap();
    xai.id = xai_id.clone();
    xai.route_provider = xai_id.clone();
    xai.base_url = "https://api.x.ai/v1".into();
    xai.credential = Some("xai-key".into());
    xai.builtin_web_search = None;
    fixture.config.providers.insert(xai_id, xai);

    let automatic = XSearchRuntimeConfig::from_app_config(&fixture.config)
        .unwrap()
        .unwrap();
    assert_eq!(automatic.model, DEFAULT_X_SEARCH_MODEL);

    fixture.config.stored_config.x_search.model = Some("xai/grok-4.5".into());
    let overridden = XSearchRuntimeConfig::from_app_config(&fixture.config)
        .unwrap()
        .unwrap();
    assert_eq!(overridden.model, "grok-4.5");
}

#[test]
fn app_config_default_agent_from_env() {
    for (case, agent_env, expected_id, expected_explicit) in [
        ("unset", None, DEFAULT_LOCAL_AGENT_ID, false),
        ("explicit", Some("release-bot"), "release-bot", true),
    ] {
        let dir = tempdir().expect(&format!("case={case}: create config home"));
        let _agent_guard = match agent_env {
            Some(value) => EnvVarGuard::set("HOLON_AGENT_ID", value),
            None => EnvVarGuard::unset("HOLON_AGENT_ID"),
        };
        save_persisted_config_at(
            &persisted_config_path(dir.path()),
            &HolonConfigFile {
                model: ModelConfigFile {
                    default: Some("openai/gpt-5.4".into()),
                    ..ModelConfigFile::default()
                },
                ..HolonConfigFile::default()
            },
        )
        .expect(&format!("case={case}: save config"));
        let config = AppConfig::load_with_home(Some(dir.path().to_path_buf()))
            .expect(&format!("case={case}: load config"));
        assert_eq!(config.default_agent_id, expected_id, "case={case}");
        assert_eq!(
            config.default_agent_explicitly_configured, expected_explicit,
            "case={case}"
        );
    }
}

fn fixture_config_home() -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    save_persisted_config_at(
        &persisted_config_path(dir.path()),
        &HolonConfigFile {
            model: ModelConfigFile {
                default: Some("openai/gpt-5.4".into()),
                ..ModelConfigFile::default()
            },
            ..HolonConfigFile::default()
        },
    )
    .unwrap();
    dir
}

/// A fixture home isolates files only: a hosting runner that exports
/// `HOLON_AGENT_ID` would otherwise make the fixture default identity explicit,
/// so `default_runtime()` refuses to start it. The fixture loader restores
/// the unset-environment identity pair before the first use.
#[test]
fn fixture_config_ignores_host_agent_id_and_starts_the_local_default() {
    let _agent_env = EnvVarGuard::set("HOLON_AGENT_ID", "probe-agent");
    let dir = fixture_config_home();
    let hosted = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(hosted.default_agent_id, "probe-agent");

    let mut config = crate::test_env::load_fixture_config(dir.path()).unwrap();
    assert_eq!(config.default_agent_id, DEFAULT_LOCAL_AGENT_ID);
    assert!(!config.default_agent_explicitly_configured);
    assert_eq!(config.home_dir, hosted.home_dir);
    assert_eq!(config.data_dir, hosted.data_dir);
    config.user_home_dir = None;

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let host = crate::host::RuntimeHost::new_with_provider(
            config,
            std::sync::Arc::new(crate::provider::StubProvider::new("done")),
        )
        .unwrap();
        let runtime = host.default_runtime().await.unwrap();
        assert_eq!(runtime.instance_agent_id(), DEFAULT_LOCAL_AGENT_ID);
        assert!(
            host.agent_identity_record("probe-agent").unwrap().is_none(),
            "the fixture must not materialize the host identity"
        );
        host.shutdown().await.unwrap();
    });
}

/// The fixture loader is opt-in: the real loader still marks an identity
/// exported by the environment as explicit, and an explicit identity without
/// an active record is refused instead of being created.
#[test]
fn explicit_default_agent_from_host_env_still_refuses_to_start() {
    let _agent_env = EnvVarGuard::set("HOLON_AGENT_ID", "probe-agent");
    let dir = fixture_config_home();
    let mut config = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(config.default_agent_id, "probe-agent");
    assert!(config.default_agent_explicitly_configured);
    config.user_home_dir = None;

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let host = crate::host::RuntimeHost::new_with_provider(
            config,
            std::sync::Arc::new(crate::provider::StubProvider::new("done")),
        )
        .unwrap();
        let error = host
            .default_runtime()
            .await
            .err()
            .expect("the explicit identity is refused");
        assert!(
            error
                .to_string()
                .contains("configured default agent probe-agent is unavailable"),
            "{error:#}"
        );
        assert!(host.agent_identity_record("probe-agent").unwrap().is_none());
        host.shutdown().await.unwrap();
    });
}

#[test]
fn app_config_daemon_disk_monitor_defaults_and_legacy_env_precedence() {
    let dir = tempdir().unwrap();
    let mut env = EnvVarGuard::unset_many(&[
        "HOLON_COMMAND_TASK_MIN_FREE_DISK_BYTES",
        "HOLON_COMMAND_TASK_MIN_FREE_DISK_PERCENT",
    ]);
    env.set_var("HOLON_MODEL", "openai@default/gpt-5.4");
    save_persisted_config_at(
        &persisted_config_path(dir.path()),
        &HolonConfigFile::default(),
    )
    .unwrap();

    let config = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(
        config.daemon_disk_monitor,
        DaemonDiskMonitorConfig::default()
    );

    // Legacy env waterlines feed the monitor when no explicit key is set.
    env.set_var("HOLON_COMMAND_TASK_MIN_FREE_DISK_BYTES", "1048576");
    env.set_var("HOLON_COMMAND_TASK_MIN_FREE_DISK_PERCENT", "3");
    let config = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(config.daemon_disk_monitor.warn_free_bytes, 1_048_576);
    assert_eq!(
        config.daemon_disk_monitor.warn_free_bytes_source,
        DaemonDiskThresholdSource::LegacyKey
    );
    assert_eq!(config.daemon_disk_monitor.warn_free_percent, 3);
    assert_eq!(
        config.daemon_disk_monitor.warn_free_percent_source,
        DaemonDiskThresholdSource::LegacyKey
    );

    // An explicit new key (including zero) wins over the legacy env value.
    let mut stored = HolonConfigFile::default();
    set_config_key(&mut stored, "runtime.daemon_disk_warn_free_bytes", "0").unwrap();
    save_persisted_config_at(&persisted_config_path(dir.path()), &stored).unwrap();
    let config = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(config.daemon_disk_monitor.warn_free_bytes, 0);
    assert_eq!(
        config.daemon_disk_monitor.warn_free_bytes_source,
        DaemonDiskThresholdSource::NewKey
    );
    assert_eq!(config.daemon_disk_monitor.warn_free_percent, 3);
    assert_eq!(
        config.daemon_disk_monitor.warn_free_percent_source,
        DaemonDiskThresholdSource::LegacyKey
    );
}

#[test]
fn app_config_daemon_disk_monitor_reloads_from_persisted_config() {
    let dir = tempdir().unwrap();
    let mut env = EnvVarGuard::unset_many(&[
        "HOLON_COMMAND_TASK_MIN_FREE_DISK_BYTES",
        "HOLON_COMMAND_TASK_MIN_FREE_DISK_PERCENT",
    ]);
    env.set_var("HOLON_MODEL", "openai@default/gpt-5.4");
    let path = persisted_config_path(dir.path());
    let mut stored = HolonConfigFile::default();
    set_config_key(&mut stored, "runtime.daemon_disk_monitor_enabled", "false").unwrap();
    set_config_key(
        &mut stored,
        "runtime.daemon_disk_monitor_interval_secs",
        "30",
    )
    .unwrap();
    set_config_key(&mut stored, "runtime.daemon_disk_warn_free_bytes", "2048").unwrap();
    save_persisted_config_at(&path, &stored).unwrap();

    let initial = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();
    assert!(!initial.daemon_disk_monitor.enabled);
    assert_eq!(initial.daemon_disk_monitor.interval_secs, 30);
    assert_eq!(initial.daemon_disk_monitor.warn_free_bytes, 2048);

    set_config_key(&mut stored, "runtime.daemon_disk_monitor_enabled", "true").unwrap();
    set_config_key(&mut stored, "runtime.daemon_disk_warn_free_bytes", "4096").unwrap();
    set_config_key(&mut stored, "runtime.daemon_disk_warn_free_percent", "7").unwrap();
    save_persisted_config_at(&path, &stored).unwrap();

    let reloaded = initial.reload_runtime_config().unwrap();
    assert!(reloaded.daemon_disk_monitor.enabled);
    assert_eq!(reloaded.daemon_disk_monitor.interval_secs, 30);
    assert_eq!(reloaded.daemon_disk_monitor.warn_free_bytes, 4096);
    assert_eq!(
        reloaded.daemon_disk_monitor.warn_free_bytes_source,
        DaemonDiskThresholdSource::NewKey
    );
    assert_eq!(reloaded.daemon_disk_monitor.warn_free_percent, 7);
    assert_eq!(
        reloaded.daemon_disk_monitor.warn_free_percent_source,
        DaemonDiskThresholdSource::NewKey
    );
}

#[test]
fn app_config_load_materializes_openai_codex_profile_from_existing_store() {
    let dir = tempdir().unwrap();
    let _agent_guard = EnvVarGuard::unset("HOLON_AGENT_ID");
    save_persisted_config_at(
        &persisted_config_path(dir.path()),
        &HolonConfigFile {
            model: ModelConfigFile {
                default: Some("openai-codex/gpt-5.4".into()),
                ..ModelConfigFile::default()
            },
            ..HolonConfigFile::default()
        },
    )
    .unwrap();
    set_credential_profile_at(
            &credential_store_path(dir.path()),
            OPENAI_CODEX_CREDENTIAL_PROFILE,
            CredentialKind::OAuth,
            "{\"tokens\":{\"access_token\":\"token\",\"refresh_token\":\"refresh\",\"account_id\":\"acct\"}}"
                .into(),
        )
        .unwrap();

    let config = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();
    let openai_codex = config.providers.get(&ProviderId::openai_codex()).unwrap();

    assert_eq!(
        openai_codex.auth.profile.as_deref(),
        Some(OPENAI_CODEX_CREDENTIAL_PROFILE)
    );
    let credential: Value = serde_json::from_str(
        openai_codex
            .credential
            .as_deref()
            .expect("openai-codex credential material should be loaded"),
    )
    .unwrap();
    assert_eq!(
        credential["tokens"]["access_token"],
        Value::String("token".into())
    );
}

#[test]
fn app_config_applies_provider_overrides_before_materializing_openai_codex_profile() {
    let dir = tempdir().unwrap();
    let _agent_guard = EnvVarGuard::unset("HOLON_AGENT_ID");
    save_persisted_config_at(
        &persisted_config_path(dir.path()),
        &HolonConfigFile {
            model: ModelConfigFile {
                default: Some("openai-codex/gpt-5.4".into()),
                ..ModelConfigFile::default()
            },
            providers: BTreeMap::from([(
                ProviderId::openai_codex(),
                ProviderConfigFile {
                    timeouts: Default::default(),
                    discovery: None,
                    headers: Default::default(),
                    cache_capabilities: None,
                    transport: ProviderTransportKind::OpenAiCodexResponses,
                    base_url: "https://chatgpt.com/backend-api/codex".into(),
                    auth: ProviderAuthConfig {
                        source: CredentialSource::ExternalCli,
                        kind: CredentialKind::SessionToken,
                        env: None,
                        profile: None,
                        external: Some("codex_cli".into()),
                        client_id: None,
                    },
                    reasoning_effort: None,
                    builtin_web_search: None,
                    endpoints: BTreeMap::new(),
                    plans: BTreeMap::new(),
                },
            )]),
            ..HolonConfigFile::default()
        },
    )
    .unwrap();
    set_credential_profile_at(
        &credential_store_path(dir.path()),
        OPENAI_CODEX_CREDENTIAL_PROFILE,
        CredentialKind::ApiKey,
        "wrong-kind-token".into(),
    )
    .unwrap();

    let config = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();
    let openai_codex = config.providers.get(&ProviderId::openai_codex()).unwrap();

    assert_eq!(openai_codex.auth.source, CredentialSource::ExternalCli);
    assert_eq!(openai_codex.auth.kind, CredentialKind::SessionToken);
    assert_eq!(openai_codex.credential, None);
}

#[test]
fn control_token_auto_mode_trusts_only_unix_transport() {
    let mut fixture = test_app_config("openai/gpt-5.4", &[]);

    assert!(fixture
        .config
        .control_token_required(ControlTransportKind::Tcp));
    assert!(!fixture
        .config
        .control_token_required(ControlTransportKind::Unix));

    fixture.config.control_token = None;
    assert!(!fixture
        .config
        .control_token_required(ControlTransportKind::Tcp));

    fixture.config.http_addr = "0.0.0.0:7878".into();
    assert!(fixture
        .config
        .control_token_required(ControlTransportKind::Tcp));
}

#[test]
fn app_config_keeps_user_home_separate_from_holon_home() {
    let _home_guard = EnvVarGuard::set("HOME", "/tmp/holon-user-home-test");
    let holon_home = tempfile::tempdir().unwrap();
    std::fs::write(
        holon_home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();

    let config = AppConfig::load_with_home(Some(holon_home.path().to_path_buf())).unwrap();

    assert_eq!(
        config.user_home_dir,
        Some(PathBuf::from("/tmp/holon-user-home-test"))
    );
    assert_eq!(config.home_dir, holon_home.path());
}

#[test]
fn app_config_rejects_legacy_scheduler_config() {
    // HOLON_SCHEDULER outranks the stored selector; isolate it from parallel
    // env-writing tests so their leaked value cannot shadow "legacy" here.
    let _env = EnvVarGuard::unset("HOLON_SCHEDULER");
    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{
          "model":{"default":"openai/gpt-5.4"},
          "runtime":{"scheduler":"legacy"}
        }"#,
    )
    .unwrap();
    let error = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap_err();
    let msg = error.to_string();
    assert!(msg.contains("v0.31.1"), "unexpected error: {msg}");
}

#[test]
fn app_config_rejects_invalid_scheduler_env() {
    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let _env = EnvVarGuard::set("HOLON_SCHEDULER", "shadow");

    let error = AppConfig::load_with_home_for_config_inspection(Some(home.path().to_path_buf()))
        .unwrap_err();
    assert!(error.to_string().contains("is obsolete"));
}

#[test]
fn app_config_rejects_bad_credential_store_permissions_when_store_exists() {
    let dir = tempdir().unwrap();
    save_persisted_config_at(
        &persisted_config_path(dir.path()),
        &HolonConfigFile {
            model: ModelConfigFile {
                default: Some("openai/gpt-5.4".into()),
                ..ModelConfigFile::default()
            },
            ..HolonConfigFile::default()
        },
    )
    .unwrap();
    let store_path = credential_store_path(dir.path());
    fs::write(&store_path, r#"{"profiles":{}}"#).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&store_path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[cfg(unix)]
    {
        let err = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap_err();
        assert!(err.to_string().contains("chmod 600"));
    }
    #[cfg(not(unix))]
    AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap();

    let mut config = load_persisted_config_at(&persisted_config_path(dir.path())).unwrap();
    config.providers.insert(
        ProviderId::parse("openrouter").unwrap(),
        ProviderConfigFile {
            timeouts: Default::default(),
            discovery: None,
            headers: Default::default(),
            cache_capabilities: None,
            transport: ProviderTransportKind::OpenAiResponses,
            base_url: "https://openrouter.example/v1".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::AuthProfile,
                kind: CredentialKind::ApiKey,
                env: None,
                profile: Some("openrouter:default".into()),
                external: None,
                client_id: None,
            },
            reasoning_effort: None,
            builtin_web_search: None,
            endpoints: BTreeMap::new(),
            plans: BTreeMap::new(),
        },
    );
    save_persisted_config_at(&persisted_config_path(dir.path()), &config).unwrap();

    #[cfg(unix)]
    {
        let err = AppConfig::load_with_home(Some(dir.path().to_path_buf())).unwrap_err();
        assert!(err.to_string().contains("chmod 600"));
    }
}

#[test]
fn config_inspection_loads_provider_state_without_resolved_model() {
    let home = tempdir().unwrap();
    let codex_home = home.path().join("codex-home");
    let _env_guard = EnvVarGuard::set_and_unset(
        &[
            ("HOME", home.path().as_os_str()),
            ("CODEX_HOME", codex_home.as_os_str()),
        ],
        &[
            "HOLON_MODEL",
            "HOLON_MODEL_FALLBACKS",
            "OPENAI_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "AIAPI_NETWORK_API_KEY",
            "ARCEE_API_KEY",
            "BYTEPLUS_API_KEY",
            "BYTEPLUS_CODING_API_KEY",
            "CHUTES_API_KEY",
            "DEEPSEEK_API_KEY",
            "FIREWORKS_API_KEY",
            "HUGGINGFACE_API_KEY",
            "HF_TOKEN",
            "KILOCODE_API_KEY",
            "LITELLM_API_KEY",
            "MISTRAL_API_KEY",
            "MOONSHOT_API_KEY",
            "NEARAI_API_KEY",
            "NVIDIA_API_KEY",
            "OPENCODE_GO_API_KEY",
            "OPENROUTER_API_KEY",
            "QIANFAN_API_KEY",
            "QWEN_API_KEY",
            "DASHSCOPE_API_KEY",
            "STEPFUN_API_KEY",
            "STEPFUN_PLAN_API_KEY",
            "SYNTHETIC_API_KEY",
            "TOKENHUB_API_KEY",
            "TOGETHER_API_KEY",
            "TRUSTEDROUTER_API_KEY",
            "VENICE_API_KEY",
            "VOLCENGINE_API_KEY",
            "VOLCENGINE_IMAGE_OPENAI_API_KEY",
            "VOLCENGINE_AGENT_API_KEY",
            "VOLCENGINE_CODING_API_KEY",
            "ARK_API_KEY",
            "XIAOMI_API_KEY",
            "XIAOMI_TOKEN_PLAN_API_KEY",
            "XAI_API_KEY",
            "ZAI_API_KEY",
            "BIGMODEL_API_KEY",
            "MINIMAX_API_KEY",
            "AI_GATEWAY_API_KEY",
            "VERCEL_AI_GATEWAY_API_KEY",
            "HOLON_TEST_MISSING_CUSTOM_OPENAI_API_KEY",
        ],
    );
    let provider_id = ProviderId::parse("custom-openai").unwrap();
    save_persisted_config_at(
        &persisted_config_path(home.path()),
        &HolonConfigFile {
            providers: BTreeMap::from([(
                provider_id.clone(),
                ProviderConfigFile {
                    timeouts: Default::default(),
                    discovery: None,
                    headers: Default::default(),
                    cache_capabilities: None,
                    transport: ProviderTransportKind::OpenAiChatCompletions,
                    base_url: "https://custom.example/v1".into(),
                    auth: ProviderAuthConfig {
                        source: CredentialSource::Env,
                        kind: CredentialKind::ApiKey,
                        env: Some("HOLON_TEST_MISSING_CUSTOM_OPENAI_API_KEY".into()),
                        profile: None,
                        external: None,
                        client_id: None,
                    },
                    reasoning_effort: None,
                    builtin_web_search: None,
                    endpoints: BTreeMap::new(),
                    plans: BTreeMap::new(),
                },
            )]),
            ..HolonConfigFile::default()
        },
    )
    .unwrap();

    let runtime_error = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap_err();
    assert!(runtime_error
        .to_string()
        .contains("no default model configured"));

    let config =
        AppConfig::load_with_home_for_config_inspection(Some(home.path().to_path_buf())).unwrap();
    let provider = config.providers.get(&provider_id).unwrap();
    let view = super::provider_config_view(&config, provider);

    assert_eq!(view.id, "custom-openai");
    assert!(view.configured_in_config);
    assert!(!view.credential_configured);
    assert_eq!(config.default_model.as_string(), "openai@default/unknown");
}

#[test]
fn runtime_config_surface_reports_inherited_protocol_endpoint_credential() {
    let home = tempdir().unwrap();
    let _env_guard = EnvVarGuard::set_and_unset(
        &[("HOME", home.path().as_os_str())],
        &[
            "OPENCODE_GO_API_KEY",
            "HOLON_MODEL",
            "HOLON_MODEL_FALLBACKS",
        ],
    );
    let mut stored = HolonConfigFile::default();
    set_config_key(
        &mut stored,
        "providers.opencode-go.auth.source",
        "credential_profile",
    )
    .unwrap();
    set_config_key(&mut stored, "providers.opencode-go.auth.kind", "api_key").unwrap();
    set_config_key(
        &mut stored,
        "providers.opencode-go.auth.profile",
        "opencode-go:default",
    )
    .unwrap();
    save_persisted_config_at(&persisted_config_path(home.path()), &stored).unwrap();
    set_credential_profile_at(
        &credential_store_path(home.path()),
        "opencode-go:default",
        CredentialKind::ApiKey,
        "shared-key".to_string(),
    )
    .unwrap();

    let config =
        AppConfig::load_with_home_for_config_inspection(Some(home.path().to_path_buf())).unwrap();
    let provider = config
        .providers
        .get(&ProviderId::parse("opencode-go-messages").unwrap())
        .expect("protocol sub-endpoint");
    let view = super::provider_config_view(&config, provider);

    // The credential saved for the main provider reaches the `@messages`
    // route and stays traceable to the main entry.
    assert_eq!(view.id, "opencode-go-messages");
    assert_eq!(view.auth.source, "credential_profile");
    assert_eq!(view.auth.profile.as_deref(), Some("opencode-go:default"));
    assert!(view.credential_configured);
    assert!(!view.configured_in_config);
}

#[test]
fn provider_chain_contract() {
    let openai = "openai@default/gpt-5.4";
    let anthropic = "anthropic@default/claude-sonnet-4-6";
    let codex = "openai-codex@default/gpt-5.4";
    let mini = "openai@default/gpt-5.4-mini";
    for (case, default, fallbacks, model_override, disable_fallback, expected) in [
        (
            "order_and_deduplication",
            "openai/gpt-5.4",
            &[
                "openai/gpt-5.4",
                "anthropic/claude-sonnet-4-6",
                "openai-codex/gpt-5.4",
                "anthropic/claude-sonnet-4-6",
            ][..],
            None,
            false,
            &[openai, anthropic, codex][..],
        ),
        (
            "fallback_disabled",
            openai,
            &[anthropic, codex],
            None,
            true,
            &[openai],
        ),
        (
            "override_follows_fallbacks_without_runtime_default",
            anthropic,
            &[openai, anthropic],
            Some(mini),
            false,
            &[mini, openai, anthropic],
        ),
        (
            "override_with_fallback_disabled",
            anthropic,
            &[openai, codex],
            Some("openai/gpt-5.4-mini"),
            true,
            &[mini],
        ),
    ] {
        let mut fixture = test_app_config(default, fallbacks);
        fixture
            .config
            .stored_config
            .runtime
            .disable_provider_fallback = disable_fallback.then_some(true);
        fixture.config.disable_provider_fallback = disable_fallback;
        let chain = match model_override {
            Some(model) => fixture
                .config
                .provider_chain_with_override(Some(&route_ref(model))),
            None => fixture.config.provider_chain(),
        };
        let chain: Vec<_> = chain.into_iter().map(|model| model.as_string()).collect();
        assert_eq!(chain, expected, "case={case}");
    }
}

#[test]
fn local_apps_config_set_get_unset_and_persistence() {
    let mut config = HolonConfigFile::default();
    set_config_key(&mut config, "model.default", "openai/gpt-5.4").unwrap();
    let policy = " default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; img-src https: ";
    set_config_key(&mut config, "local_apps.max_asset_bytes", "134217728").unwrap();
    set_config_key(&mut config, "local_apps.csp", policy).unwrap();
    assert_eq!(config.local_apps.max_asset_bytes(), 128 * 1024 * 1024);
    assert_eq!(
        get_config_key(&config, "local_apps.max_asset_bytes").unwrap(),
        json!(128 * 1024 * 1024)
    );
    assert_eq!(
        get_config_key(&config, "local_apps.csp").unwrap(),
        json!(policy)
    );
    assert_eq!(
        config
            .local_apps
            .csp_header_value()
            .unwrap()
            .unwrap()
            .to_str()
            .unwrap(),
        policy
    );
    let encoded = toml::to_string(&config).unwrap();
    assert!(encoded.contains("[local_apps]"));
    let restored: HolonConfigFile = toml::from_str(&encoded).unwrap();
    assert_eq!(restored.local_apps, config.local_apps);

    let home = tempfile::tempdir().unwrap();
    let path = persisted_config_path(home.path());
    save_persisted_config_at(&path, &config).unwrap();
    let restored = load_persisted_config_at(&path).unwrap();
    assert_eq!(restored.local_apps, config.local_apps);
    let runtime =
        AppConfig::load_with_home_for_config_inspection(Some(home.path().to_path_buf())).unwrap();
    assert_eq!(runtime.local_apps, config.local_apps);

    unset_config_key(&mut config, "local_apps.csp").unwrap();
    unset_config_key(&mut config, "local_apps.max_asset_bytes").unwrap();
    assert!(config.local_apps.is_empty());
    assert_eq!(config.local_apps.max_asset_bytes(), 64 * 1024 * 1024);
    assert!(config.local_apps.csp_header_value().unwrap().is_none());
    assert_eq!(
        get_config_key(&config, "local_apps.max_asset_bytes").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "local_apps.csp").unwrap(),
        Value::Null
    );
    save_persisted_config_at(&path, &config).unwrap();
    let reloaded = runtime.reload_runtime_config().unwrap();
    assert_eq!(reloaded.local_apps, config.local_apps);
    assert_eq!(runtime.local_apps.max_asset_bytes(), 128 * 1024 * 1024);
    assert_eq!(runtime.local_apps.csp.as_deref(), Some(policy));
}

#[test]
fn local_apps_config_runtime_load_rejects_invalid_persisted_values() {
    for (local_apps, key) in [
        (json!({"max_asset_bytes": 0}), "local_apps.max_asset_bytes"),
        (json!({"max_asset_bytes": -1}), "failed to parse"),
        (
            json!({"max_asset_bytes": "18446744073709551616"}),
            "failed to parse",
        ),
        (
            json!({"csp": "default-src 'self'\r\nX-Injected: true"}),
            "local_apps.csp",
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            persisted_config_path(home.path()),
            json!({"local_apps": local_apps}).to_string(),
        )
        .unwrap();
        let error =
            AppConfig::load_with_home_for_config_inspection(Some(home.path().to_path_buf()))
                .unwrap_err();
        assert!(format!("{error:#}").contains(key), "{error:#}");
    }
}

#[test]
fn api_prompt_config_rejects_invalid_and_overflowing_limits() {
    for value in ["0", "-1", "1.5", "64m", "18446744073709551615"] {
        let mut config = HolonConfigFile::default();
        assert!(set_config_key(&mut config, "api.prompt.attachment_max_bytes", value).is_err());
        assert!(config.api.prompt.is_empty());
    }
    for value in [0, u64::MAX] {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            json!({"api": {"prompt": {"attachment_max_bytes": value}}}).to_string(),
        )
        .unwrap();
        let error = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap_err();
        assert!(error
            .to_string()
            .contains("api.prompt.attachment_max_bytes"));
    }
}

#[test]
fn load_persisted_config_materializes_auth_settings() {
    let home = tempdir().unwrap();
    save_persisted_config_at(
        &persisted_config_path(home.path()),
        &HolonConfigFile {
            auth: crate::config::AuthConfigFile {
                mode: Some(crate::authentication::AuthenticationMode::Oidc),
                oidc: Some(crate::config::OidcConfigFile {
                    issuer_url: "https://issuer.example".into(),
                    client_id: "client".into(),
                    client_secret_env: None,
                    redirect_uri: Some("http://localhost/callback".into()),
                }),
                session: crate::config::SessionConfigFile {
                    absolute_ttl_seconds: Some(900),
                    idle_ttl_seconds: Some(300),
                },
            },
            model: ModelConfigFile {
                default: Some("anthropic/claude-sonnet-4-6".into()),
                ..ModelConfigFile::default()
            },
            ..HolonConfigFile::default()
        },
    )
    .unwrap();

    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    assert_eq!(
        config.auth.mode,
        crate::authentication::AuthenticationMode::Oidc
    );
    let oidc = config.auth.oidc.as_ref().expect("OIDC settings");
    assert_eq!(oidc.issuer_url, "https://issuer.example");
    assert_eq!(oidc.client_id, "client");
    assert_eq!(
        oidc.redirect_uri.as_deref(),
        Some("http://localhost/callback")
    );
    assert_eq!(config.auth.session.absolute_ttl_seconds, Some(900));
    assert_eq!(config.auth.session.idle_ttl_seconds, 300);
}

#[test]
fn load_persisted_config_rejects_invalid_auth_settings() {
    let oidc = || crate::config::OidcConfigFile {
        issuer_url: "https://issuer.example".into(),
        client_id: "client".into(),
        client_secret_env: None,
        redirect_uri: None,
    };
    let cases = vec![
        (
            "local mode with OIDC settings",
            crate::config::AuthConfigFile {
                mode: Some(crate::authentication::AuthenticationMode::Local),
                oidc: Some(oidc()),
                ..Default::default()
            },
        ),
        (
            "OIDC mode without provider settings",
            crate::config::AuthConfigFile {
                mode: Some(crate::authentication::AuthenticationMode::Oidc),
                ..Default::default()
            },
        ),
        (
            "idle session TTL greater than absolute TTL",
            crate::config::AuthConfigFile {
                session: crate::config::SessionConfigFile {
                    absolute_ttl_seconds: Some(60),
                    idle_ttl_seconds: Some(61),
                },
                ..Default::default()
            },
        ),
    ];

    for (name, auth) in cases {
        let home = tempdir().unwrap();
        save_persisted_config_at(
            &persisted_config_path(home.path()),
            &HolonConfigFile {
                auth,
                model: ModelConfigFile {
                    default: Some("anthropic/claude-sonnet-4-6".into()),
                    ..ModelConfigFile::default()
                },
                ..HolonConfigFile::default()
            },
        )
        .unwrap();

        assert!(
            AppConfig::load_with_home(Some(home.path().to_path_buf())).is_err(),
            "{name} should be rejected"
        );
    }
}

#[test]
fn load_persisted_config_normalizes_zero_absolute_session_ttl_to_unlimited() {
    let home = tempdir().unwrap();
    save_persisted_config_at(
        &persisted_config_path(home.path()),
        &HolonConfigFile {
            auth: crate::config::AuthConfigFile {
                session: crate::config::SessionConfigFile {
                    absolute_ttl_seconds: Some(0),
                    idle_ttl_seconds: Some(1),
                },
                ..Default::default()
            },
            model: ModelConfigFile {
                default: Some("anthropic/claude-sonnet-4-6".into()),
                ..ModelConfigFile::default()
            },
            ..HolonConfigFile::default()
        },
    )
    .unwrap();

    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    assert_eq!(config.auth.session.absolute_ttl_seconds, None);
    assert_eq!(config.auth.session.idle_ttl_seconds, 1);
}

#[test]
fn load_persisted_config_clamps_default_idle_to_explicit_absolute_ttl() {
    let home = tempdir().unwrap();
    save_persisted_config_at(
        &persisted_config_path(home.path()),
        &HolonConfigFile {
            auth: crate::config::AuthConfigFile {
                session: crate::config::SessionConfigFile {
                    absolute_ttl_seconds: Some(259_200),
                    idle_ttl_seconds: None,
                },
                ..Default::default()
            },
            model: ModelConfigFile {
                default: Some("anthropic/claude-sonnet-4-6".into()),
                ..ModelConfigFile::default()
            },
            ..HolonConfigFile::default()
        },
    )
    .unwrap();

    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    assert_eq!(config.auth.session.absolute_ttl_seconds, Some(259_200));
    // An omitted idle TTL stays clamped to the explicit absolute TTL so a
    // config persisted before the 7-day default keeps loading.
    assert_eq!(config.auth.session.idle_ttl_seconds, 259_200);
}

#[test]
fn load_persisted_config_uses_default_endpoint_override_for_runtime_provider() {
    let home = tempdir().unwrap();
    let provider_id = ProviderId::parse("custom-openai").unwrap();
    save_persisted_config_at(
        &persisted_config_path(home.path()),
        &HolonConfigFile {
            model: ModelConfigFile {
                default: Some("custom-openai/test-model".into()),
                ..ModelConfigFile::default()
            },
            models: ModelsConfigFile {
                catalog: BTreeMap::from([(
                    "custom-openai/test-model".to_string(),
                    ModelRuntimeOverride::default(),
                )]),
                ..ModelsConfigFile::default()
            },
            providers: BTreeMap::from([(
                provider_id.clone(),
                ProviderConfigFile {
                    timeouts: Default::default(),
                    discovery: None,
                    headers: Default::default(),
                    cache_capabilities: None,
                    transport: ProviderTransportKind::OpenAiResponses,
                    base_url: "https://legacy.example/v1".into(),
                    auth: ProviderAuthConfig::default(),
                    reasoning_effort: None,
                    builtin_web_search: None,
                    endpoints: BTreeMap::from([(
                        ProviderEndpointId::default_endpoint(),
                        ProviderEndpointConfigFile {
                            timeouts: Default::default(),
                            discovery: None,
                            headers: Default::default(),
                            transport: Some(ProviderTransportKind::OpenAiChatCompletions),
                            base_url: Some("https://endpoint.example/v1".into()),
                            auth: Some(ProviderAuthConfig {
                                source: CredentialSource::None,
                                kind: CredentialKind::None,
                                env: None,
                                profile: None,
                                external: None,
                                client_id: None,
                            }),
                        },
                    )]),
                    plans: BTreeMap::new(),
                },
            )]),
            ..HolonConfigFile::default()
        },
    )
    .unwrap();

    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let provider = config.providers.get(&provider_id).unwrap();
    assert_eq!(
        provider.transport,
        ProviderTransportKind::OpenAiChatCompletions
    );
    assert_eq!(provider.base_url, "https://endpoint.example/v1");
}

#[test]
fn load_persisted_config_materializes_plan_endpoint_alias() {
    let home = tempdir().unwrap();
    let provider_id = ProviderId::parse("custom-openai").unwrap();
    let endpoint_id = ProviderEndpointId::parse("coding").unwrap();
    save_persisted_config_at(
        &persisted_config_path(home.path()),
        &HolonConfigFile {
            model: ModelConfigFile {
                default: Some("custom-openai-coding/test-model".into()),
                ..ModelConfigFile::default()
            },
            providers: BTreeMap::from([(
                provider_id.clone(),
                ProviderConfigFile {
                    timeouts: Default::default(),
                    discovery: None,
                    headers: Default::default(),
                    cache_capabilities: None,
                    transport: ProviderTransportKind::OpenAiResponses,
                    base_url: "https://default.example/v1".into(),
                    auth: ProviderAuthConfig::default(),
                    reasoning_effort: None,
                    builtin_web_search: None,
                    endpoints: BTreeMap::from([(
                        endpoint_id.clone(),
                        ProviderEndpointConfigFile {
                            timeouts: Default::default(),
                            discovery: None,
                            headers: Default::default(),
                            transport: Some(ProviderTransportKind::OpenAiChatCompletions),
                            base_url: Some("https://coding.example/v1".into()),
                            auth: Some(ProviderAuthConfig {
                                source: CredentialSource::None,
                                kind: CredentialKind::None,
                                env: None,
                                profile: None,
                                external: None,
                                client_id: None,
                            }),
                        },
                    )]),
                    plans: BTreeMap::from([(
                        "coding".to_string(),
                        ProviderPlanConfigFile {
                            endpoint: Some(endpoint_id),
                        },
                    )]),
                },
            )]),
            ..HolonConfigFile::default()
        },
    )
    .unwrap();

    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let alias = ProviderId::parse("custom-openai-coding").unwrap();
    let provider = config.providers.get(&alias).unwrap();

    assert_eq!(provider.id, alias);
    assert_eq!(provider.route_provider, provider_id);
    assert_eq!(provider.route_endpoint.as_str(), "coding");
    assert_eq!(
        provider.transport,
        ProviderTransportKind::OpenAiChatCompletions
    );
    assert_eq!(provider.base_url, "https://coding.example/v1");
}

#[test]
fn runtime_model_catalog_deepseek_responses_search_contract() {
    enum Setup {
        Metadata,
        DefaultUrl {
            configured: &'static str,
            responses: &'static str,
        },
        PrivateEndpoint,
    }

    let deepseek = ProviderId::parse("deepseek").unwrap();
    let pro = "deepseek-v4-pro";
    let official = "https://api.deepseek.com/v1";
    let private = "https://private.example/v1";
    let private_endpoint = "https://private.example/deepseek/v1";
    let default_url = |configured, responses| Setup::DefaultUrl {
        configured,
        responses,
    };
    let context = ContextConfig::default();
    for (case, model, setup, supports_search) in [
        ("v4_pro", pro, Setup::Metadata, true),
        ("flash", "deepseek-flash", Setup::Metadata, false),
        ("v4_flash", "deepseek-v4-flash", Setup::Metadata, false),
        ("v3_2", "deepseek-v3.2", Setup::Metadata, false),
        (
            "official_anthropic_url",
            pro,
            default_url("https://api.deepseek.com/anthropic", official),
            true,
        ),
        (
            "official_responses_trailing_slash",
            pro,
            default_url("https://api.deepseek.com/v1/", official),
            true,
        ),
        (
            "private_anthropic_url",
            pro,
            default_url("https://private.example/anthropic", private),
            false,
        ),
        (
            "private_responses_url",
            pro,
            default_url(private, private),
            false,
        ),
        (
            "lookalike_hostname",
            pro,
            default_url(
                "https://api.deepseek.com.private.example/anthropic",
                "https://api.deepseek.com.private.example/v1",
            ),
            false,
        ),
        ("private_endpoint_plan", pro, Setup::PrivateEndpoint, false),
    ] {
        let mut fixture = test_app_config("deepseek/deepseek-v4-pro", &[]);
        let settings = match setup {
            Setup::DefaultUrl { configured, .. } => {
                HashMap::from([("HOLON_DEEPSEEK_BASE_URL".into(), configured.into())])
            }
            _ => HashMap::new(),
        };
        let built_ins = built_in_provider_registry_with_settings(&settings)
            .expect(&format!("case={case}: build provider registry"));
        let mut runtime = built_ins[&deepseek].clone();
        if matches!(setup, Setup::PrivateEndpoint) {
            let responses = ProviderEndpointId::parse("responses").unwrap();
            let mut stored_config = HolonConfigFile::default();
            stored_config.providers.insert(
                deepseek.clone(),
                ProviderConfigFile {
                    transport: runtime.transport,
                    base_url: runtime.base_url,
                    auth: runtime.auth,
                    endpoints: BTreeMap::from([(
                        responses.clone(),
                        ProviderEndpointConfigFile {
                            transport: Some(ProviderTransportKind::OpenAiResponses),
                            base_url: Some(private_endpoint.into()),
                            ..Default::default()
                        },
                    )]),
                    plans: BTreeMap::from([(
                        "private".into(),
                        ProviderPlanConfigFile {
                            endpoint: Some(responses.clone()),
                        },
                    )]),
                    ..Default::default()
                },
            );
            fixture.config.providers = super::resolve_provider_registry(
                &stored_config,
                &settings,
                &CredentialStoreFile::default(),
            )
            .expect(&format!("case={case}: resolve private provider registry"));
            assert!(
                fixture.config.providers[&deepseek]
                    .builtin_web_search
                    .as_ref()
                    .is_some_and(|search| search.enabled),
                "case={case}: built-in default must keep search"
            );
            let alias = fixture
                .config
                .providers
                .get_mut(&ProviderId::parse("deepseek-private").unwrap())
                .expect(&format!("case={case}: private provider alias"));
            alias.credential = Some("test-deepseek-key".into());
            assert_eq!(
                alias.route_provider, deepseek,
                "case={case}: alias provider"
            );
            assert_eq!(
                alias.route_endpoint, responses,
                "case={case}: alias endpoint"
            );
            assert!(
                alias.builtin_web_search.is_none(),
                "case={case}: alias must not advertise search"
            );
        } else {
            if let Setup::DefaultUrl { configured, .. } = setup {
                assert_eq!(runtime.base_url, configured, "case={case}: default URL");
            }
            runtime.credential = Some("test-deepseek-key".into());
            fixture.config.providers.insert(deepseek.clone(), runtime);
        }

        let catalog = RuntimeModelCatalog::from_config(&fixture.config);
        let model_route = route_ref(&format!("deepseek@responses/{model}"));
        let metadata;
        let route;
        let provider_config = match setup {
            Setup::Metadata => {
                // Metadata resolution covers unknown/new model IDs without catalog entries.
                metadata = catalog
                    .resolve_explicit_model_metadata(&context, &model_route)
                    .expect(&format!("case={case}: resolve metadata"));
                &metadata.endpoint.runtime_config
            }
            Setup::DefaultUrl { .. } | Setup::PrivateEndpoint => {
                route = catalog
                    .resolve_explicit_model_route(
                        &context,
                        &model_route,
                        ModelRouteCapability::Turn,
                    )
                    .expect(&format!("case={case}: resolve turn route"));
                let expected_url = match setup {
                    Setup::DefaultUrl { responses, .. } => responses,
                    _ => private_endpoint,
                };
                assert_eq!(
                    route.provider_config().base_url,
                    expected_url,
                    "case={case}: Responses URL"
                );
                route.provider_config()
            }
        };
        assert_eq!(
            provider_config.builtin_web_search.is_some(),
            supports_search,
            "case={case}: search advertised"
        );
        let provider = crate::provider::OpenAiProvider::from_runtime_config(
            provider_config,
            model,
            1_024,
            &fixture.config.home_dir,
        )
        .expect(&format!("case={case}: construct provider"));
        assert_eq!(
            crate::provider::AgentProvider::builtin_web_search(&provider).is_some(),
            supports_search,
            "case={case}: provider search capability"
        );
    }
}

#[test]
fn default_provider_ready_contract() {
    enum Setup {
        Unchanged,
        CodingEndpoint,
        CredentialFree,
    }

    for (case, default, setup, expected) in [
        (
            "configured_credential",
            "openai/gpt-4o",
            Setup::Unchanged,
            true,
        ),
        (
            "selected_endpoint",
            "openai@coding/gpt-4o",
            Setup::CodingEndpoint,
            true,
        ),
        (
            "credential_source_none",
            "vllm/test-model",
            Setup::CredentialFree,
            true,
        ),
        (
            "missing_provider",
            "nonexistent/model",
            Setup::Unchanged,
            false,
        ),
    ] {
        let mut fixture = test_app_config(default, &[]);
        let providers = &mut fixture.config.providers;
        let openai = ProviderId::openai();
        match setup {
            Setup::Unchanged => {}
            Setup::CodingEndpoint => {
                let base = providers
                    .get_mut(&openai)
                    .expect(&format!("case={case}: OpenAI fixture provider"));
                base.credential = None;
                let coding = ProviderId::parse("openai-coding").unwrap();
                let runtime = ProviderRuntimeConfig {
                    id: coding.clone(),
                    route_endpoint: ProviderEndpointId::parse("coding").unwrap(),
                    transport: ProviderTransportKind::OpenAiResponses,
                    base_url: "https://coding.example/v1".into(),
                    auth: ProviderAuthConfig {
                        env: Some("OPENAI_CODING_API_KEY".into()),
                        ..base.auth.clone()
                    },
                    credential: Some("coding-key".into()),
                    builtin_web_search: None,
                    ..base.clone()
                };
                providers.insert(coding, runtime);
            }
            Setup::CredentialFree => {
                let vllm = ProviderId::parse("vllm").unwrap();
                providers.insert(
                    vllm.clone(),
                    ProviderRuntimeConfig {
                        id: vllm.clone(),
                        route_provider: vllm,
                        route_endpoint: ProviderEndpointId::default_endpoint(),
                        transport: ProviderTransportKind::OpenAiChatCompletions,
                        base_url: "http://127.0.0.1:8000/v1".into(),
                        auth: ProviderAuthConfig {
                            source: CredentialSource::None,
                            kind: CredentialKind::None,
                            env: None,
                            profile: None,
                            external: None,
                            client_id: None,
                        },
                        credential: None,
                        builtin_web_search: None,
                        ..providers[&openai].clone()
                    },
                );
            }
        }
        assert_eq!(
            fixture.config.default_provider_ready(),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn diagnostics_writer_config_resolves_runtime_values() {
    let config: HolonConfigFile = serde_json::from_value(json!({
        "runtime": {
            "diagnostics": {
                "queue_capacity": 17,
                "slow_trace_threshold_ms": 2500,
                "sample_rate_permyriad": 1250,
                "retention_age_days": 3,
                "retention_max_traces": 400,
                "retention_min_traces": 40,
                "retention_delete_batch": 25
            }
        }
    }))
    .unwrap();

    let resolved = super::resolve_diagnostics_writer_config(&config).unwrap();

    assert_eq!(resolved.queue_capacity, 17);
    assert_eq!(
        resolved.slow_trace_threshold,
        std::time::Duration::from_millis(2500)
    );
    assert_eq!(resolved.sample_rate_permyriad, 1250);
    assert_eq!(
        resolved.retention_age,
        std::time::Duration::from_secs(3 * 24 * 60 * 60)
    );
    assert_eq!(resolved.retention_max_traces, 400);
    assert_eq!(resolved.retention_min_traces, 40);
    assert_eq!(resolved.retention_delete_batch, 25);
}

#[test]
fn diagnostics_writer_config_rejects_invalid_values() {
    for (case, diagnostics, expected) in [
        (
            "sample_rate_above_maximum",
            json!({"sample_rate_permyriad": 10001}),
            "diagnostics sample rate must not exceed 10000 permyriad",
        ),
        (
            "retention_age_out_of_range",
            json!({"retention_age_days": u64::MAX}),
            "diagnostics retention age is out of range",
        ),
    ] {
        let config: HolonConfigFile =
            serde_json::from_value(json!({"runtime": {"diagnostics": diagnostics}}))
                .expect(&format!("case={case}: deserialize config"));
        let error = super::resolve_diagnostics_writer_config(&config).expect_err(&format!(
            "case={case}: invalid writer config should be rejected"
        ));
        assert!(
            error.to_string().contains(expected),
            "case={case}: expected {expected:?}, got {error:#}"
        );
    }
}

#[test]
fn otlp_exporter_config_is_disabled_by_default_and_validates_bounds() {
    let mut config = HolonConfigFile::default();
    let credentials = CredentialStoreFile::default();

    assert!(super::resolve_otlp_exporter_config(&config, &credentials)
        .unwrap()
        .is_none());

    config.runtime.observability.otlp.enabled = Some(true);
    let error = super::resolve_otlp_exporter_config(&config, &credentials).unwrap_err();
    assert!(error
        .to_string()
        .contains("OTLP endpoint must not be empty"));

    config.runtime.observability.otlp.endpoint =
        Some("http://127.0.0.1:4318/v1/traces".to_string());
    config.runtime.observability.otlp.queue_capacity = Some(0);
    let error = super::resolve_otlp_exporter_config(&config, &credentials).unwrap_err();
    assert!(error
        .to_string()
        .contains("OTLP queue capacity must be greater than zero"));
}

#[test]
fn otlp_exporter_config_loads_authorization_from_credential_profile() {
    let mut config = HolonConfigFile::default();
    config.runtime.observability.otlp.enabled = Some(true);
    config.runtime.observability.otlp.endpoint =
        Some("http://127.0.0.1:4318/v1/traces".to_string());
    config.runtime.observability.otlp.credential_profile = Some("collector".to_string());
    config
        .runtime
        .observability
        .otlp
        .headers
        .insert("x-tenant".to_string(), "test".to_string());

    let mut credentials = CredentialStoreFile::default();
    credentials.profiles.insert(
        "collector".to_string(),
        crate::config::CredentialProfileFile {
            kind: CredentialKind::BearerToken,
            material: "secret-token".to_string(),
            ..Default::default()
        },
    );

    let resolved = super::resolve_otlp_exporter_config(&config, &credentials)
        .unwrap()
        .unwrap();
    assert_eq!(
        resolved.headers.get("authorization").map(String::as_str),
        Some("Bearer secret-token")
    );
    assert_eq!(
        resolved.headers.get("x-tenant").map(String::as_str),
        Some("test")
    );

    config
        .runtime
        .observability
        .otlp
        .headers
        .insert("Authorization".to_string(), "inline-secret".to_string());
    let error = super::resolve_otlp_exporter_config(&config, &credentials).unwrap_err();
    assert!(error
        .to_string()
        .contains("must not configure authorization when credential_profile is set"));
}

#[test]
fn retired_scheduler_selector_accepts_only_canonical_compatibility_value() {
    let mut config = HolonConfigFile::default();
    super::validate_retired_scheduler_selector_values(None, None).unwrap();
    config.runtime.scheduler = Some("legacy".into());
    super::validate_retired_scheduler_selector_values(Some("canonical"), Some("legacy")).unwrap();
    let legacy = super::validate_retired_scheduler_selector_values(
        None,
        config.runtime.scheduler.as_deref(),
    )
    .unwrap_err();
    assert!(legacy.to_string().contains("v0.31.1"));
    let obsolete =
        super::validate_retired_scheduler_selector_values(Some("shadow"), None).unwrap_err();
    assert!(obsolete.to_string().contains("is obsolete"));
}

#[test]
fn claude_settings_with_non_string_env_keeps_config_load_working() {
    struct HomeGuard(Option<std::ffi::OsString>);

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    let config_home = tempdir().unwrap();
    let os_home = tempdir().unwrap();
    fs::create_dir_all(os_home.path().join(".claude")).unwrap();
    // A non-string env value is common in real Claude settings files and must
    // not reject unrelated built-in providers.
    fs::write(
        os_home.path().join(".claude/settings.json"),
        r#"{"env": {"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": 1, "UNSET_VALUE": null}}"#,
    )
    .unwrap();

    let path = persisted_config_path(config_home.path());
    let mut stored = HolonConfigFile::default();
    set_config_key(&mut stored, "model.default", "deepseek/deepseek-chat").unwrap();
    save_persisted_config_at(&path, &stored).unwrap();

    let _env_lock = crate::test_env::lock_env();
    let _home_guard = HomeGuard(std::env::var_os("HOME"));
    std::env::set_var("HOME", os_home.path());

    let config = AppConfig::load_with_home(Some(config_home.path().to_path_buf())).unwrap();
    let deepseek = ProviderId::parse("deepseek").unwrap();
    assert!(
        config.providers.contains_key(&deepseek),
        "built-in provider defaults must survive a partially compatible Claude settings file"
    );

    let reloaded = config.reload_runtime_config().unwrap();
    assert!(reloaded.providers.contains_key(&deepseek));
}
