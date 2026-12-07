use std::{collections::HashMap, path::Path};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use holon_config::{
    provider_registry_for_tests, HolonConfigFile, ModelCatalogConfig, ModelCatalogSource, ModelRef,
    ModelRouteRef, ProviderRegistry, RuntimeModelCatalog,
};
use holon_domain::ContextConfig;
use holon_model_catalog::ModelRuntimeOverride;
use holon_provider::model_discovery::ModelDiscoveryCacheFile;
use serde_json::json;
use tempfile::TempDir;

use crate::RoutingConfig;

pub(crate) struct TestConfig {
    pub home_dir: TempDir,
    pub context: ContextConfig,
    pub stored_config: HolonConfigFile,
    pub default_model: ModelRouteRef,
    pub fallback_models: Vec<ModelRouteRef>,
    pub vision_model: Option<ModelRouteRef>,
    pub image_generation_model: Option<ModelRouteRef>,
    pub vision_candidate_models: Vec<ModelRouteRef>,
    pub disable_provider_fallback: bool,
    pub runtime_max_output_tokens: u32,
    pub providers: ProviderRegistry,
    pub model_discovery_cache: ModelDiscoveryCacheFile,
    pub validated_model_overrides: HashMap<ModelRef, ModelRuntimeOverride>,
}

impl TestConfig {
    pub fn new(
        default_model: &str,
        fallback_models: &[&str],
        openai_key: Option<&str>,
        anthropic_token: Option<&str>,
        with_codex_auth: bool,
    ) -> Self {
        let home_dir = tempfile::tempdir().unwrap();
        let codex_home = home_dir.path().join(".codex");
        if with_codex_auth {
            write_codex_auth(&codex_home);
        }
        let providers = provider_registry_for_tests(openai_key, anthropic_token, codex_home);
        Self {
            home_dir,
            context: ContextConfig {
                recent_messages: 8,
                recent_briefs: 8,
                compaction_trigger_messages: 10,
                compaction_keep_recent_messages: 4,
                prompt_budget_estimated_tokens: 4096,
                compaction_trigger_estimated_tokens: 2048,
                compaction_keep_recent_estimated_tokens: 768,
                recent_episode_candidates: 12,
                max_relevant_episodes: 3,
                ..ContextConfig::default()
            },
            stored_config: Default::default(),
            default_model: ModelRouteRef::parse_compatible(default_model).unwrap(),
            fallback_models: fallback_models
                .iter()
                .map(|value| ModelRouteRef::parse_compatible(value).unwrap())
                .collect(),
            vision_model: None,
            image_generation_model: None,
            vision_candidate_models: Vec::new(),
            disable_provider_fallback: false,
            runtime_max_output_tokens: 8192,
            providers,
            model_discovery_cache: Default::default(),
            validated_model_overrides: HashMap::new(),
        }
    }

    pub fn provider_chain(&self) -> Vec<ModelRouteRef> {
        RuntimeModelCatalog::from_config(self).provider_chain(None)
    }
}

impl ModelCatalogSource for TestConfig {
    fn model_catalog_config(&self) -> ModelCatalogConfig<'_> {
        ModelCatalogConfig {
            stored_config: &self.stored_config,
            default_model: &self.default_model,
            fallback_models: &self.fallback_models,
            vision_model: self.vision_model.as_ref(),
            image_generation_model: self.image_generation_model.as_ref(),
            vision_candidate_models: &self.vision_candidate_models,
            disable_provider_fallback: self.disable_provider_fallback,
            providers: &self.providers,
            model_discovery_cache: &self.model_discovery_cache,
            validated_model_overrides: &self.validated_model_overrides,
            validated_unknown_model_fallback: None,
            explicitly_refreshed_providers: None,
            runtime_max_output_tokens: self.runtime_max_output_tokens,
        }
    }
}

impl<'a> From<&'a TestConfig> for RoutingConfig<'a> {
    fn from(config: &'a TestConfig) -> Self {
        Self {
            catalog: config.model_catalog_config(),
            context: config.context.clone(),
            home_dir: config.home_dir.path(),
        }
    }
}

fn write_codex_auth(home: &Path) {
    std::fs::create_dir_all(home).unwrap();
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(br#"{"account_id":"acct_test","exp":4102444800}"#);
    let signature = URL_SAFE_NO_PAD.encode(br#""sig""#);
    std::fs::write(
        home.join("auth.json"),
        json!({
            "tokens": {
                "access_token": format!("{header}.{claims}.{signature}"),
                "refresh_token": "refresh-token",
                "account_id": "acct_test"
            }
        })
        .to_string(),
    )
    .unwrap();
}
