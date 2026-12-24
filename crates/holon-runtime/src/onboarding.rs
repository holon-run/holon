pub use holon_tui::onboarding::{
    OnboardingModelChoice, OnboardingProviderChoice, OnboardingSearchChoice,
    OnboardingSearchSelection, OnboardingWizardDraft, OnboardingWizardSubmission,
};

pub use holon_client::wire::{RuntimeSetup, RuntimeSetupStatus};

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    auth::load_codex_cli_credential,
    config::{
        built_in_provider_default_config_with_settings, credential_store_path,
        set_credential_profile_at, validate_provider_config, AppConfig, CredentialKind,
        CredentialSource, ModelRef, ModelRouteRef, PersistedConfigTransaction, ProviderAuthConfig,
        ProviderConfigFile, ProviderId, ProviderRuntimeConfig,
    },
    model_catalog::BuiltInModelCatalog,
    provider::provider_exposure,
    web::{WebProviderAuthClass, WebProviderSupportStatus},
};

const DUCKDUCKGO_SEARCH_PROVIDER_ID: &str = "duckduckgo";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OnboardingReport {
    pub schema_version: u32,
    pub status: OnboardingStatus,
    pub sections: Vec<OnboardingSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_actions: Vec<OnboardingAction>,
}

pub fn runtime_setup(config: &AppConfig) -> RuntimeSetup {
    // Match bootstrap's provider-chain gate, including supported local auth and
    // OAuth. Optional onboarding sections must not become turn prerequisites.
    let catalog = crate::config::RuntimeModelCatalog::from_config(config);
    let credential_available = |model: &ModelRouteRef| {
        let Some(route) = catalog
            .resolve_explicit_model_metadata(&crate::context::ContextConfig::default(), model)
        else {
            return true; // The provider builder reports unresolved routes.
        };
        let provider = &route.endpoint.runtime_config;
        // Generic OAuth transports defer profile parsing until their first
        // request. Inspect locally without refreshing tokens or doing network IO.
        if provider.auth.source == CredentialSource::AuthProfile
            && provider.auth.kind == CredentialKind::OAuth
            && !provider.id.is_openai_codex()
        {
            return provider.credential.as_deref().is_some_and(|material| {
                crate::auth::load_oauth_profile_credential(
                    material,
                    provider
                        .auth
                        .profile
                        .as_deref()
                        .unwrap_or(provider.id.as_str()),
                )
                .is_ok_and(|credential| !credential.access_token.trim().is_empty())
            });
        }
        true
    };
    let default_credential_missing = !credential_available(&config.default_model);
    let chain = config
        .provider_chain()
        .into_iter()
        .filter(credential_available)
        .collect::<Vec<_>>();
    let ready = crate::provider::build_provider_from_model_chain(config, &chain).is_ok();
    let actions = if ready {
        Vec::new()
    } else {
        let section = model_provider_section(config);
        let mut actions = section
            .actions
            .into_iter()
            .filter_map(|action| match action.id.as_str() {
                "configure_model_provider" | "configure_model_credential" => Some(action.id),
                _ => None,
            })
            .collect::<Vec<_>>();
        if default_credential_missing {
            actions = vec!["configure_model_credential".into()];
        }
        if actions.is_empty() {
            actions.push("configure_model_provider".into());
        }
        actions
    };
    RuntimeSetup {
        status: if ready {
            RuntimeSetupStatus::Ready
        } else {
            RuntimeSetupStatus::Blocked
        },
        default_model: Some(config.default_model.as_string()),
        provider: Some(config.default_model.provider.as_str().into()),
        actions,
    }
}

pub fn credential_repair_plan(config: &AppConfig) -> Option<OnboardingCredentialRepair> {
    let provider_id = &config.default_model.provider;
    let provider = config.providers.get(provider_id);
    let provider_configured = provider.is_some();
    let persisted_provider_configured = config.stored_config.providers.contains_key(provider_id);
    let credential_configured = provider
        .map(|provider| {
            provider.has_configured_credential() || provider.auth.source == CredentialSource::None
        })
        .unwrap_or(false);

    if credential_configured {
        return None;
    }

    Some(OnboardingCredentialRepair {
        provider: provider_id.as_str().to_string(),
        credential_profile: provider
            .and_then(|provider| provider.auth.profile.clone())
            .unwrap_or_else(|| default_credential_profile(provider_id)),
        credential_kind: provider
            .map(|provider| provider.auth.kind)
            .unwrap_or(CredentialKind::ApiKey)
            .as_str()
            .into(),
        provider_configured,
        credential_configured,
        requires_confirmation: persisted_provider_configured,
        summary: if persisted_provider_configured {
            "Update the default model provider to use a stored credential profile.".into()
        } else {
            "Configure the default model provider with a stored credential profile.".into()
        },
    })
}

fn default_credential_profile(provider_id: &ProviderId) -> String {
    provider_id.as_str().to_string()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStatus {
    Configured,
    Missing,
    Unavailable,
    Restricted,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OnboardingSection {
    pub id: String,
    pub title: String,
    pub status: OnboardingStatus,
    pub summary: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<OnboardingAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OnboardingAction {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OnboardingCredentialRepair {
    pub provider: String,
    pub credential_profile: String,
    pub credential_kind: String,
    pub provider_configured: bool,
    pub credential_configured: bool,
    pub requires_confirmation: bool,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingApplySummary {
    pub applied_via: String,
    pub provider: String,
    pub credential_profile: String,
    pub credential_kind: String,
    pub default_model: String,
    pub search: String,
    pub credential_written: bool,
}

pub fn onboarding_provider_choices(config: &AppConfig) -> Vec<OnboardingProviderChoice> {
    config
        .providers
        .values()
        .filter(|provider| provider_exposure(config, provider).is_some())
        .map(|provider| {
            let auth = match provider.auth.kind {
                CredentialKind::OAuth => "OAuth login/profile",
                CredentialKind::ApiKey => "API key",
                CredentialKind::None => "no credential",
                _ => provider.auth.kind.as_str(),
            };
            OnboardingProviderChoice {
                id: provider.id.clone(),
                title: provider_title(&provider.id),
                detail: format!("{} · {}", provider.transport.as_str(), auth),
                credential_kind: provider.auth.kind,
                credential_profile: provider
                    .auth
                    .profile
                    .clone()
                    .unwrap_or_else(|| provider.id.as_str().to_string()),
                credential_configured: provider_credential_configured(provider),
                codex_home: provider.codex_home.clone(),
                // Runtime auth already folds the default endpoint layer in,
                // so this covers both root and endpoint client_id config.
                oauth_client_id: provider.auth.client_id.clone(),
                configured: config.stored_config.providers.contains_key(&provider.id),
            }
        })
        .collect()
}

fn provider_title(provider_id: &ProviderId) -> String {
    match provider_id.as_str() {
        ProviderId::OPENAI_CODEX => "OpenAI Codex".to_string(),
        ProviderId::OPENAI => "OpenAI".to_string(),
        ProviderId::ANTHROPIC => "Anthropic".to_string(),
        ProviderId::GEMINI => "Gemini".to_string(),
        other => other
            .split(['-', '_'])
            .filter(|part| !part.is_empty())
            .map(|part| {
                let mut chars = part.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn provider_credential_configured(provider: &ProviderRuntimeConfig) -> bool {
    provider.has_configured_credential()
        || provider.auth.source == CredentialSource::None
        || (provider.id.is_openai_codex()
            && provider.auth.external.as_deref() == Some("codex_cli")
            && provider
                .codex_home
                .as_deref()
                .map(|home| load_codex_cli_credential(home).is_ok())
                .unwrap_or(false))
}

pub fn onboarding_model_choices(
    config: &AppConfig,
    provider: &ProviderId,
) -> Vec<OnboardingModelChoice> {
    let mut models = configured_model_choices(config, provider);
    for choice in RuntimeModelCatalogShim::choices(config, provider) {
        if !models.iter().any(|existing| existing.model == choice.model) {
            models.push(choice);
        }
    }
    if models.is_empty() {
        models.push(OnboardingModelChoice {
            model: ModelRouteRef::from_legacy_model_ref(&ModelRef::new(
                provider.clone(),
                "unknown",
            )),
            title: format!("{}@default/unknown", provider.as_str()),
            detail: "custom provider model placeholder".into(),
            custom: false,
        });
    }
    models.push(OnboardingModelChoice {
        model: ModelRouteRef::from_legacy_model_ref(&ModelRef::new(provider.clone(), "__custom__")),
        title: "Custom model…".into(),
        detail: format!("enter any {} model id", provider.as_str()),
        custom: true,
    });
    models
}

fn configured_model_choices(
    config: &AppConfig,
    provider: &ProviderId,
) -> Vec<OnboardingModelChoice> {
    let mut models = Vec::new();
    push_configured_model_choice(
        &mut models,
        &config.default_model,
        provider,
        "current default model",
    );
    for model in &config.fallback_models {
        push_configured_model_choice(&mut models, model, provider, "configured fallback model");
    }
    let mut override_models = config
        .validated_model_overrides
        .keys()
        .filter(|model| &model.provider == provider)
        .cloned()
        .collect::<Vec<_>>();
    override_models.sort_by_key(ModelRef::as_string);
    for model in override_models {
        push_configured_model_choice(
            &mut models,
            &ModelRouteRef::from_legacy_model_ref(&model),
            provider,
            "configured model override",
        );
    }
    models
}

fn push_configured_model_choice(
    models: &mut Vec<OnboardingModelChoice>,
    model: &ModelRouteRef,
    provider: &ProviderId,
    detail: &str,
) {
    if &model.provider != provider || models.iter().any(|choice| choice.model == *model) {
        return;
    }
    models.push(OnboardingModelChoice {
        model: model.clone(),
        title: model.as_string(),
        detail: detail.into(),
        custom: false,
    });
}

struct RuntimeModelCatalogShim;

impl RuntimeModelCatalogShim {
    fn choices(config: &AppConfig, provider: &ProviderId) -> Vec<OnboardingModelChoice> {
        let preferred = BuiltInModelCatalog::default().preferred_model_for_provider(provider);
        let mut entries = crate::config::RuntimeModelCatalog::from_config(config)
            .available_models()
            .into_iter()
            .filter(|entry| &entry.model_ref.provider == provider)
            .collect::<Vec<_>>();
        entries.sort_by(|left, right| {
            let left_preferred = preferred.as_ref() == Some(&left.model_ref);
            let right_preferred = preferred.as_ref() == Some(&right.model_ref);
            right_preferred
                .cmp(&left_preferred)
                .then_with(|| left.display_name.cmp(&right.display_name))
                .then_with(|| left.model_ref.as_string().cmp(&right.model_ref.as_string()))
        });
        entries
            .into_iter()
            .map(|entry| {
                let preferred_suffix = if preferred.as_ref() == Some(&entry.model_ref) {
                    " · recommended"
                } else {
                    ""
                };
                OnboardingModelChoice {
                    title: format!("{}{}", entry.display_name, preferred_suffix),
                    detail: ModelRouteRef::from_legacy_model_ref(&entry.model_ref).as_string(),
                    model: ModelRouteRef::from_legacy_model_ref(&entry.model_ref),
                    custom: false,
                }
            })
            .collect()
    }
}

pub fn onboarding_search_choices(config: &AppConfig) -> Vec<OnboardingSearchChoice> {
    let native_detail = if config
        .providers
        .get(&config.default_model.provider)
        .and_then(|provider| provider.builtin_web_search.as_ref())
        .is_some()
    {
        "current provider declares native search; runtime still probes the active model"
    } else {
        "current provider has no native search declaration; managed WebSearch remains available"
    };
    vec![
        OnboardingSearchChoice {
            selection: OnboardingSearchSelection::Auto,
            title: OnboardingSearchSelection::Auto.label().into(),
            detail: format!(
                "{native_detail}; managed fallback chain: Firecrawl (keyless) -> Keenable -> DuckDuckGo"
            ),
        },
        OnboardingSearchChoice {
            selection: OnboardingSearchSelection::ManagedDuckDuckGo,
            title: OnboardingSearchSelection::ManagedDuckDuckGo.label().into(),
            detail: "global agent WebSearch provider; no per-model native search".into(),
        },
        OnboardingSearchChoice {
            selection: OnboardingSearchSelection::Disabled,
            title: OnboardingSearchSelection::Disabled.label().into(),
            detail: "keep WebSearch off; WebFetch can still fetch explicit URLs".into(),
        },
    ]
}

pub fn apply_onboarding_wizard_draft(
    config: &AppConfig,
    draft: &OnboardingWizardDraft,
    credential_material: Option<String>,
) -> Result<OnboardingApplySummary> {
    // Use the same best-effort Claude-compatible env result as the rest of the
    // config load, and surface its aggregated diagnostic instead of silently
    // dropping it with `ok().flatten()`.
    let claude_settings = crate::config::load_settings_env();
    if let Some(diagnostic) = claude_settings.diagnostic() {
        tracing::warn!(target: "holon::config", "{diagnostic}");
    }
    let claude_env = claude_settings.into_env();
    let transaction = PersistedConfigTransaction::begin(&config.config_file_path)?;
    let mut persisted = transaction.load()?;
    let mut provider_config = persisted
        .providers
        .remove(&draft.provider)
        .or_else(|| {
            config
                .providers
                .get(&draft.provider)
                .map(provider_config_file_from_runtime)
        })
        .or_else(|| {
            built_in_provider_default_config_with_settings(&draft.provider, &claude_env)
                .ok()
                .flatten()
        })
        .with_context(|| {
            format!(
                "provider {} is not configured and has no built-in default",
                draft.provider.as_str()
            )
        })?;
    let credential_written = credential_material
        .map(|mut material| {
            trim_trailing_newlines(&mut material);
            provider_config.auth = ProviderAuthConfig {
                source: CredentialSource::AuthProfile,
                kind: draft.credential_kind,
                env: None,
                profile: Some(draft.credential_profile.clone()),
                external: provider_config.auth.external.clone(),
                // Keep the configured OAuth client id for later logins.
                client_id: provider_config.auth.client_id.clone(),
            };
            set_credential_profile_at(
                &credential_store_path(&config.home_dir),
                &draft.credential_profile,
                draft.credential_kind,
                material,
            )
            .map(|_| true)
        })
        .transpose()?
        .unwrap_or(false);
    validate_provider_config(&draft.provider, &provider_config)?;

    persisted.model.default = Some(draft.default_model.as_string());
    persisted
        .providers
        .insert(draft.provider.clone(), provider_config);
    match draft.search {
        OnboardingSearchSelection::Disabled => {
            persisted.web.search.enabled = Some(false);
        }
        OnboardingSearchSelection::Auto => {
            persisted.web.search.enabled = Some(true);
            persisted.web.search.builtin_provider.enabled = Some(true);
            persisted.web.search.provider = Some("auto".into());
            persisted.web.search.providers.clear();
        }
        OnboardingSearchSelection::ManagedDuckDuckGo => {
            persisted.web.search.enabled = Some(true);
            persisted.web.search.builtin_provider.enabled = Some(false);
            persisted.web.search.provider = Some(DUCKDUCKGO_SEARCH_PROVIDER_ID.into());
            persisted.web.search.providers = vec![DUCKDUCKGO_SEARCH_PROVIDER_ID.into()];
        }
    }
    transaction.save(&persisted)?;

    Ok(OnboardingApplySummary {
        applied_via: "offline_store".into(),
        provider: draft.provider.as_str().into(),
        credential_profile: draft.credential_profile.clone(),
        credential_kind: draft.credential_kind.as_str().into(),
        default_model: draft.default_model.as_string(),
        search: draft.search.label().into(),
        credential_written,
    })
}

fn provider_config_file_from_runtime(provider: &ProviderRuntimeConfig) -> ProviderConfigFile {
    ProviderConfigFile {
        headers: provider.headers.clone(),
        timeouts: Default::default(),
        transport: provider.transport,
        base_url: provider.base_url.clone(),
        auth: provider.auth.clone(),
        reasoning_effort: provider.reasoning_effort.clone(),
        builtin_web_search: provider.builtin_web_search.clone(),
        cache_capabilities: None,
        discovery: None,
        endpoints: BTreeMap::new(),
        plans: BTreeMap::new(),
    }
}

fn trim_trailing_newlines(value: &mut String) {
    while value.ends_with('\n') || value.ends_with('\r') {
        value.pop();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchDiagnostics {
    pub status: OnboardingStatus,
    pub summary: String,
    pub enabled: bool,
    pub builtin_provider_enabled: bool,
    pub provider: String,
    pub providers: Vec<String>,
    pub mode: String,
    pub max_results: usize,
    pub managed_providers: Vec<SearchManagedProviderDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_provider: Option<SearchBuiltinProviderDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<OnboardingAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchManagedProviderDiagnostic {
    pub id: String,
    pub kind: String,
    pub configured: bool,
    pub available: bool,
    pub status: String,
    pub auth: String,
    pub credential_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchBuiltinProviderDiagnostic {
    pub provider: String,
    pub configured: bool,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_model_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertised_tool_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub fn onboarding_report(config: &AppConfig) -> OnboardingReport {
    let sections = vec![
        home_section(config),
        agent_section(config),
        model_provider_section(config),
        search_section(config),
        credentials_section(config),
    ];
    let status = overall_status(&sections);
    let next_actions = sections
        .iter()
        .flat_map(|section| section.actions.iter().cloned())
        .collect();

    OnboardingReport {
        schema_version: 1,
        status,
        sections,
        next_actions,
    }
}

pub fn search_diagnostics(config: &AppConfig) -> SearchDiagnostics {
    let search = &config.web_config.search;
    let providers = configured_search_providers(config);
    let managed_providers = providers
        .iter()
        .map(|provider| managed_search_provider_diagnostic(config, provider))
        .collect::<Vec<_>>();
    let builtin_provider = search
        .builtin_provider_enabled
        .then(|| builtin_search_provider_diagnostic(config));

    if !search.enabled {
        return SearchDiagnostics {
            status: OnboardingStatus::Skipped,
            summary: "Search tools are disabled.".into(),
            enabled: false,
            builtin_provider_enabled: search.builtin_provider_enabled,
            provider: search.provider.clone(),
            providers,
            mode: search.mode.as_str().into(),
            max_results: search.max_results,
            managed_providers,
            builtin_provider,
            actions: Vec::new(),
        };
    }

    let has_available_managed_provider =
        managed_providers.iter().any(|provider| provider.available);
    let has_available_builtin_provider = builtin_provider
        .as_ref()
        .map(|provider| provider.available)
        .unwrap_or(false);
    let has_configured_path = has_available_managed_provider || has_available_builtin_provider;
    let has_unavailable_path = managed_providers
        .iter()
        .any(|provider| provider.configured && !provider.available)
        || builtin_provider
            .as_ref()
            .map(|provider| provider.configured && !provider.available)
            .unwrap_or(false);
    let status = if has_configured_path {
        OnboardingStatus::Configured
    } else if has_unavailable_path {
        OnboardingStatus::Unavailable
    } else {
        OnboardingStatus::Missing
    };
    let actions = if status == OnboardingStatus::Configured {
        Vec::new()
    } else {
        vec![OnboardingAction {
            id: "configure_search_provider".into(),
            title: "Configure a search provider or enable a provider-declared built-in search capability.".into(),
            command: Some(vec![
                "holon".into(),
                "config".into(),
                "set".into(),
                "web.search.provider".into(),
                DUCKDUCKGO_SEARCH_PROVIDER_ID.into(),
            ]),
        }]
    };

    let summary = match status {
        OnboardingStatus::Configured => "Search tools have at least one available provider path.",
        OnboardingStatus::Unavailable => {
            "Search tools are enabled, but the configured provider path is unavailable."
        }
        OnboardingStatus::Missing => "Search tools are enabled but no provider path is configured.",
        _ => "Search tools require attention.",
    };

    SearchDiagnostics {
        status,
        summary: summary.into(),
        enabled: true,
        builtin_provider_enabled: search.builtin_provider_enabled,
        provider: search.provider.clone(),
        providers,
        mode: search.mode.as_str().into(),
        max_results: search.max_results,
        managed_providers,
        builtin_provider,
        actions,
    }
}

fn home_section(config: &AppConfig) -> OnboardingSection {
    section(
        "home",
        "Holon home",
        OnboardingStatus::Configured,
        "Holon home and config paths are resolved.",
        [
            ("home_dir", json!(config.home_dir)),
            ("data_dir", json!(config.data_dir)),
            ("config_file", json!(config.config_file_path)),
            ("socket_path", json!(config.socket_path)),
        ],
        [],
    )
}

fn agent_section(config: &AppConfig) -> OnboardingSection {
    section(
        "agent",
        "Default agent",
        OnboardingStatus::Configured,
        "A default agent id is configured.",
        [("default_agent_id", json!(config.default_agent_id))],
        [],
    )
}

fn model_provider_section(config: &AppConfig) -> OnboardingSection {
    let model_ref = &config.default_model;
    let Some(provider) = config.providers.get(&model_ref.provider) else {
        return section(
            "model_provider",
            "Model provider",
            OnboardingStatus::Missing,
            "The default model provider is not configured.",
            [
                ("default_model", json!(model_ref.as_string())),
                ("provider", json!(model_ref.provider.as_str())),
            ],
            [OnboardingAction {
                id: "configure_model_provider".into(),
                title: "Run the interactive onboarding setup.".into(),
                command: Some(vec!["holon".into(), "onboard".into()]),
            }],
        );
    };

    let credential_configured =
        provider.has_configured_credential() || provider.auth.source == CredentialSource::None;
    let security_warning = provider.unauthenticated_cleartext_remote_warning();
    let status = if security_warning.is_some() {
        OnboardingStatus::Restricted
    } else if credential_configured {
        OnboardingStatus::Configured
    } else {
        OnboardingStatus::Missing
    };
    let actions = if credential_configured {
        Vec::new()
    } else {
        vec![OnboardingAction {
            id: "configure_model_credential".into(),
            title: "Run onboarding to repair the provider credential.".into(),
            command: Some(vec!["holon".into(), "onboard".into()]),
        }]
    };

    section(
        "model_provider",
        "Model provider",
        status,
        if security_warning.is_some() {
            "The default model provider uses remote, cleartext, unauthenticated transport."
        } else if credential_configured {
            "The default model provider has a configured credential path."
        } else {
            "The default model provider is missing a configured credential path."
        },
        [
            ("default_model", json!(model_ref.as_string())),
            ("provider", json!(model_ref.provider.as_str())),
            ("transport", json!(provider.transport.as_str())),
            ("credential_source", json!(provider.auth.source.as_str())),
            ("credential_kind", json!(provider.auth.kind.as_str())),
            ("credential_configured", json!(credential_configured)),
            ("security_warning", json!(security_warning)),
        ],
        actions,
    )
}

fn search_section(config: &AppConfig) -> OnboardingSection {
    let diagnostics = search_diagnostics(config);

    section(
        "search",
        "Search tools",
        diagnostics.status,
        &diagnostics.summary,
        [
            ("enabled", json!(diagnostics.enabled)),
            (
                "builtin_provider_enabled",
                json!(diagnostics.builtin_provider_enabled),
            ),
            ("provider", json!(diagnostics.provider)),
            ("providers", json!(diagnostics.providers)),
            ("mode", json!(diagnostics.mode)),
            ("max_results", json!(diagnostics.max_results)),
            ("managed_providers", json!(diagnostics.managed_providers)),
            ("builtin_provider", json!(diagnostics.builtin_provider)),
        ],
        diagnostics.actions,
    )
}

fn configured_search_providers(config: &AppConfig) -> Vec<String> {
    let search = &config.web_config.search;
    let mut providers = search.providers.clone();
    if !search.provider.trim().is_empty() && search.provider != "auto" {
        providers.push(search.provider.clone());
    }
    providers.sort();
    providers.dedup();
    providers
}

fn managed_search_provider_diagnostic(
    config: &AppConfig,
    provider_id: &str,
) -> SearchManagedProviderDiagnostic {
    if provider_id == DUCKDUCKGO_SEARCH_PROVIDER_ID {
        let capabilities = crate::web::WebProviderKind::DuckDuckGo.capabilities();
        return SearchManagedProviderDiagnostic {
            id: provider_id.into(),
            kind: crate::web::WebProviderKind::DuckDuckGo.as_str().into(),
            configured: true,
            available: true,
            status: web_provider_support_status(capabilities.status).into(),
            auth: web_provider_auth(capabilities.auth).into(),
            credential_configured: true,
            reason: None,
        };
    }

    let Some(provider) = config.web_config.providers.get(provider_id) else {
        return SearchManagedProviderDiagnostic {
            id: provider_id.into(),
            kind: "unknown".into(),
            configured: false,
            available: false,
            status: "unknown_provider".into(),
            auth: "unknown".into(),
            credential_configured: false,
            reason: Some("configured search provider id is not defined in web.providers".into()),
        };
    };
    let capabilities = provider.kind.capabilities();
    let credential_configured =
        capabilities.auth != WebProviderAuthClass::ApiKey || !provider.api_key.trim().is_empty();
    let supported = capabilities.status == WebProviderSupportStatus::Supported;
    let available = supported && credential_configured;
    let reason = if !supported {
        Some(format!(
            "provider kind {} is {}",
            provider.kind.as_str(),
            web_provider_support_status(capabilities.status)
        ))
    } else if !credential_configured {
        Some("provider requires an API key credential profile".into())
    } else {
        None
    };

    SearchManagedProviderDiagnostic {
        id: provider_id.into(),
        kind: provider.kind.as_str().into(),
        configured: true,
        available,
        status: web_provider_support_status(capabilities.status).into(),
        auth: web_provider_auth(capabilities.auth).into(),
        credential_configured,
        reason,
    }
}

fn builtin_search_provider_diagnostic(config: &AppConfig) -> SearchBuiltinProviderDiagnostic {
    let provider_id = config.default_model.provider.as_str().to_string();
    let provider = config.providers.get(&config.default_model.provider);
    let capability = provider.and_then(|provider| provider.builtin_web_search.as_ref());
    let Some(capability) = capability else {
        return SearchBuiltinProviderDiagnostic {
            provider: provider_id,
            configured: false,
            available: false,
            provider_model_ref: None,
            transport: provider.map(|provider| provider.transport.as_str().into()),
            advertised_tool_type: None,
            backend_kind: None,
            reason: Some("default model provider does not declare built-in web search".into()),
        };
    };

    SearchBuiltinProviderDiagnostic {
        provider: provider_id.clone(),
        configured: capability.enabled,
        available: capability.enabled,
        provider_model_ref: Some(config.default_model.as_string()),
        transport: provider.map(|provider| provider.transport.as_str().into()),
        advertised_tool_type: Some(capability.advertised_tool_type.clone()),
        backend_kind: Some(capability.backend_kind.clone()),
        reason: (!capability.enabled).then(|| {
            format!("provider {provider_id} declares built-in web search but it is disabled")
        }),
    }
}

fn web_provider_support_status(status: WebProviderSupportStatus) -> &'static str {
    match status {
        WebProviderSupportStatus::Supported => "supported",
        WebProviderSupportStatus::Unsupported => "unsupported",
        WebProviderSupportStatus::NativeOnly => "native_only",
    }
}

fn web_provider_auth(auth: WebProviderAuthClass) -> &'static str {
    match auth {
        WebProviderAuthClass::None => "none",
        WebProviderAuthClass::ApiKey => "api_key",
        WebProviderAuthClass::ApiKeyOptional => "api_key_optional",
        WebProviderAuthClass::NativeProvider => "native_provider",
        WebProviderAuthClass::SelfHosted => "self_hosted",
    }
}

fn credentials_section(config: &AppConfig) -> OnboardingSection {
    let mut provider_credentials = Vec::new();
    for (id, provider) in &config.providers {
        provider_credentials.push(json!({
            "provider": id.as_str(),
            "source": provider.auth.source.as_str(),
            "kind": provider.auth.kind.as_str(),
            "configured": provider.has_configured_credential()
                || provider.auth.source == CredentialSource::None,
        }));
    }

    section(
        "credentials",
        "Credential safety",
        OnboardingStatus::Configured,
        "Credential report is secret-safe and only exposes source metadata.",
        [
            ("provider_credentials", json!(provider_credentials)),
            ("redaction", json!("material_never_included")),
        ],
        [],
    )
}

fn section<D, A>(
    id: &str,
    title: &str,
    status: OnboardingStatus,
    summary: &str,
    details: D,
    actions: A,
) -> OnboardingSection
where
    D: IntoIterator<Item = (&'static str, Value)>,
    A: IntoIterator<Item = OnboardingAction>,
{
    OnboardingSection {
        id: id.into(),
        title: title.into(),
        status,
        summary: summary.into(),
        details: details
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
        actions: actions.into_iter().collect(),
    }
}

fn overall_status(sections: &[OnboardingSection]) -> OnboardingStatus {
    if sections
        .iter()
        .any(|section| section.status == OnboardingStatus::Failed)
    {
        OnboardingStatus::Failed
    } else if sections
        .iter()
        .any(|section| section.status == OnboardingStatus::Unavailable)
    {
        OnboardingStatus::Unavailable
    } else if sections
        .iter()
        .any(|section| section.status == OnboardingStatus::Missing)
    {
        OnboardingStatus::Missing
    } else if sections
        .iter()
        .any(|section| section.status == OnboardingStatus::Restricted)
    {
        OnboardingStatus::Restricted
    } else {
        OnboardingStatus::Configured
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
