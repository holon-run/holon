use super::super::mapping::{
    CapabilityCeiling, LimitCeiling, MappingProvenance, ModelIdAllow, ModelIdMatchMode,
};
use super::*;
use crate::models_dev::dto::{
    ModelsDevLimit, ModelsDevModalities, ModelsDevModel, ModelsDevProvider,
};
use std::collections::BTreeMap;

/// A valid Anthropic baseline manifest entry.
fn anthropic_entry() -> ProviderMappingEntry {
    ProviderMappingEntry {
        models_dev_id: "anthropic".to_string(),
        holon_provider_id: "anthropic".to_string(),
        kind: ProviderKind::Direct,
        transport: "anthropic_messages".to_string(),
        route_registration: "anthropic@default".to_string(),
        model_id: ModelIdAllow {
            mode: ModelIdMatchMode::ExactOrPattern,
            allow: vec!["claude-*".to_string()],
        },
        capability_ceiling: CapabilityCeiling {
            tool_calling: true,
            image_input: true,
            image_generation: false,
            reasoning: true,
            structured_output: false,
        },
        limit_ceiling: LimitCeiling {
            context_window_tokens: Some(200_000),
            max_output_tokens: Some(32_000),
        },
        credential_ref: "anthropic".to_string(),
        enabled: false,
        provenance: MappingProvenance {
            owner: "holon".to_string(),
            reviewed_at: Some("2026-08-31".to_string()),
        },
    }
}

/// A valid DeepSeek baseline manifest entry using the derived
/// `deepseek@responses` route with `openai_responses` transport.
fn deepseek_entry() -> ProviderMappingEntry {
    ProviderMappingEntry {
        models_dev_id: "deepseek".to_string(),
        holon_provider_id: "deepseek".to_string(),
        kind: ProviderKind::OpenAiCompatible,
        transport: "openai_responses".to_string(),
        route_registration: "deepseek@responses".to_string(),
        model_id: ModelIdAllow {
            mode: ModelIdMatchMode::ExactOrPattern,
            allow: vec![
                "deepseek-v4-pro".to_string(),
                "deepseek-v4-flash".to_string(),
            ],
        },
        capability_ceiling: CapabilityCeiling {
            tool_calling: true,
            image_input: false,
            image_generation: false,
            reasoning: true,
            structured_output: false,
        },
        limit_ceiling: LimitCeiling {
            context_window_tokens: Some(1_000_000),
            max_output_tokens: Some(384_000),
        },
        credential_ref: "deepseek".to_string(),
        enabled: false,
        provenance: MappingProvenance {
            owner: "holon".to_string(),
            reviewed_at: Some("2026-08-31".to_string()),
        },
    }
}

fn simple_manifest(entry: ProviderMappingEntry) -> ProviderMappingManifest {
    ProviderMappingManifest {
        schema_version: MAPPING_SCHEMA_VERSION,
        providers: vec![entry],
    }
}

/// Minimal models.dev snapshot with one Anthropic model and one unmapped provider.
fn anthropic_snapshot() -> ModelsDevSnapshot {
    let mut providers = BTreeMap::new();
    providers.insert(
        "anthropic".to_string(),
        ModelsDevProvider {
            id: "anthropic".to_string(),
            env: vec![],
            npm: None,
            api: None,
            name: None,
            doc: None,
            models: BTreeMap::from([(
                "claude-sonnet-4-20250514".to_string(),
                ModelsDevModel {
                    id: "claude-sonnet-4-20250514".to_string(),
                    name: Some("Claude Sonnet 4".to_string()),
                    description: None,
                    family: None,
                    attachment: Some(true),
                    reasoning: Some(true),
                    reasoning_options: vec![],
                    tool_call: Some(true),
                    structured_output: None,
                    temperature: None,
                    knowledge: None,
                    release_date: None,
                    last_updated: None,
                    modalities: Some(ModelsDevModalities {
                        input: vec!["text".to_string(), "image".to_string()],
                        output: vec!["text".to_string()],
                    }),
                    open_weights: None,
                    limit: Some(ModelsDevLimit {
                        context: Some(200_000),
                        output: Some(8_192),
                        input: None,
                    }),
                    cost: None,
                    interleaved: None,
                },
            )]),
        },
    );
    providers.insert(
        "unknown-provider".to_string(),
        ModelsDevProvider {
            id: "unknown-provider".to_string(),
            env: vec![],
            npm: None,
            api: None,
            name: None,
            doc: None,
            models: BTreeMap::from([(
                "mystery-model".to_string(),
                ModelsDevModel {
                    id: "mystery-model".to_string(),
                    name: Some("Mystery".to_string()),
                    description: None,
                    family: None,
                    attachment: None,
                    reasoning: None,
                    reasoning_options: vec![],
                    tool_call: None,
                    structured_output: None,
                    temperature: None,
                    knowledge: None,
                    release_date: None,
                    last_updated: None,
                    modalities: None,
                    open_weights: None,
                    limit: None,
                    cost: None,
                    interleaved: None,
                },
            )]),
        },
    );
    ModelsDevSnapshot { providers }
}

/// Minimal models.dev snapshot with one DeepSeek model.
fn deepseek_snapshot() -> ModelsDevSnapshot {
    ModelsDevSnapshot {
        providers: BTreeMap::from([(
            "deepseek".to_string(),
            ModelsDevProvider {
                id: "deepseek".to_string(),
                env: vec!["DEEPSEEK_API_KEY".to_string()],
                npm: None,
                api: None,
                name: None,
                doc: None,
                models: BTreeMap::from([(
                    "deepseek-v4-flash".to_string(),
                    ModelsDevModel {
                        id: "deepseek-v4-flash".to_string(),
                        name: Some("DeepSeek V4 Flash".to_string()),
                        description: None,
                        family: None,
                        attachment: Some(false),
                        reasoning: Some(true),
                        reasoning_options: vec![],
                        tool_call: Some(true),
                        structured_output: Some(true),
                        temperature: None,
                        knowledge: None,
                        release_date: None,
                        last_updated: None,
                        modalities: Some(ModelsDevModalities {
                            input: vec!["text".to_string()],
                            output: vec!["text".to_string()],
                        }),
                        open_weights: None,
                        limit: Some(ModelsDevLimit {
                            context: Some(1_000_000),
                            output: Some(384_000),
                            input: None,
                        }),
                        cost: None,
                        interleaved: None,
                    },
                )]),
            },
        )]),
    }
}

#[test]
fn validates_anthropic_and_deepseek_baselines_with_and_without_snapshots() {
    let engine = ValidationEngine::new();

    let manifest = simple_manifest(anthropic_entry());
    let without_snapshot = engine.validate(&manifest, None);
    assert!(!without_snapshot.has_errors());
    assert_eq!(without_snapshot.total_upstream_providers, 0);
    assert!(without_snapshot.unmapped_providers.is_empty());
    assert!(without_snapshot.offerings.is_empty());
    assert!(without_snapshot
        .entries
        .iter()
        .any(|e| e.code == "mapping_disabled" && e.severity == ValidationSeverity::Info));

    let anthropic = engine.validate(&manifest, Some(&anthropic_snapshot()));
    assert!(
        !anthropic.has_errors(),
        "expected no errors, got: {:?}",
        anthropic
            .entries
            .iter()
            .filter(|e| e.severity == ValidationSeverity::Error)
            .collect::<Vec<_>>()
    );
    assert_eq!(anthropic.mapped_providers, 1);
    assert_eq!(anthropic.total_upstream_providers, 2);
    assert_eq!(anthropic.unmapped_providers, vec!["unknown-provider"]);
    assert_eq!(anthropic.offerings.len(), 1);
    assert_eq!(
        anthropic.offerings[0].model_identity,
        "claude-sonnet-4-20250514"
    );
    assert_eq!(
        anthropic.offerings[0].callability,
        Callability::DiscoveryOnly
    );
    assert!(anthropic
        .entries
        .iter()
        .any(|e| e.code == "mapping_disabled" && e.severity == ValidationSeverity::Info));

    let deepseek = engine.validate(
        &simple_manifest(deepseek_entry()),
        Some(&deepseek_snapshot()),
    );
    assert!(!deepseek.has_errors());
    assert_eq!(deepseek.mapped_providers, 1);
    assert_eq!(deepseek.offerings.len(), 1);
    assert_eq!(deepseek.offerings[0].model_identity, "deepseek-v4-flash");
    assert_eq!(
        deepseek.offerings[0].route_registration,
        "deepseek@responses"
    );
    assert_eq!(
        deepseek.offerings[0].callability,
        Callability::DiscoveryOnly
    );
    assert!(deepseek
        .entries
        .iter()
        .any(|e| e.code == "mapping_disabled" && e.severity == ValidationSeverity::Info));
    assert!(deepseek
        .entries
        .iter()
        .any(|e| e.code == "capability_widening_structured_output"));
}

#[test]
fn checked_in_baseline_fixtures_parse_and_validate() {
    let engine = ValidationEngine::new();
    for (case, raw) in [
        (
            "anthropic_v1",
            include_str!("../manifests/anthropic_v1.json"),
        ),
        ("deepseek_v1", include_str!("../manifests/deepseek_v1.json")),
    ] {
        let manifest = ProviderMappingManifest::parse(raw).unwrap();
        let report = engine.validate(&manifest, None);
        assert!(!report.has_errors(), "case={case}");
        assert!(
            report
                .entries
                .iter()
                .any(|e| e.code == "mapping_disabled" && e.severity == ValidationSeverity::Info),
            "case={case}"
        );
    }
}

#[test]
fn rejects_invalid_provider_mapping_entries() {
    let engine = ValidationEngine::new();
    let cases: [(&str, ProviderMappingManifest, &str); 10] = [
        (
            "unsupported_schema_version",
            {
                let mut m = simple_manifest(anthropic_entry());
                m.schema_version = 99;
                m
            },
            "unsupported_schema_version",
        ),
        (
            "duplicate_models_dev_id",
            {
                let mut entry = anthropic_entry();
                entry.holon_provider_id = "anthropic-alt".to_string();
                ProviderMappingManifest {
                    schema_version: MAPPING_SCHEMA_VERSION,
                    providers: vec![anthropic_entry(), entry],
                }
            },
            "duplicate_models_dev_id",
        ),
        (
            "conflicting_holon_provider_id",
            {
                let mut entry2 = anthropic_entry();
                entry2.models_dev_id = "anthropic-clone".to_string();
                entry2.transport = "openai_chat_completions".to_string();
                entry2.kind = ProviderKind::OpenAiCompatible;
                ProviderMappingManifest {
                    schema_version: MAPPING_SCHEMA_VERSION,
                    providers: vec![anthropic_entry(), entry2],
                }
            },
            "conflicting_holon_provider_id",
        ),
        (
            "anthropic_missing_route_registration",
            {
                let mut entry = anthropic_entry();
                entry.route_registration = "nonexistent@default".to_string();
                simple_manifest(entry)
            },
            "missing_route_registration",
        ),
        (
            "anthropic_transport_mismatch",
            {
                let mut entry = anthropic_entry();
                entry.transport = "openai_chat_completions".to_string();
                simple_manifest(entry)
            },
            "transport_mismatch",
        ),
        (
            "kind_transport_mismatch",
            {
                let mut entry = anthropic_entry();
                entry.kind = ProviderKind::OpenAiCompatible;
                entry.transport = "anthropic_messages".to_string();
                simple_manifest(entry)
            },
            "kind_transport_mismatch",
        ),
        (
            "anthropic_unknown_credential_ref",
            {
                let mut entry = anthropic_entry();
                entry.credential_ref = "totally-unknown".to_string();
                simple_manifest(entry)
            },
            "unknown_credential_ref",
        ),
        (
            "deepseek_transport_mismatch",
            {
                let mut entry = deepseek_entry();
                entry.transport = "anthropic_messages".to_string();
                simple_manifest(entry)
            },
            "transport_mismatch",
        ),
        (
            "deepseek_unknown_credential_ref",
            {
                let mut entry = deepseek_entry();
                entry.credential_ref = "totally-unknown".to_string();
                simple_manifest(entry)
            },
            "unknown_credential_ref",
        ),
        (
            "deepseek_missing_route_registration",
            {
                let mut entry = deepseek_entry();
                entry.route_registration = "deepseek@nonexistent".to_string();
                simple_manifest(entry)
            },
            "missing_route_registration",
        ),
    ];

    for (case, manifest, expected_code) in cases {
        let report = engine.validate(&manifest, None);
        assert!(report.has_errors(), "case={case}");
        assert!(
            report.entries.iter().any(|e| e.code == expected_code),
            "case={case} missing {expected_code:?} in {:?}",
            report
                .entries
                .iter()
                .map(|e| e.code.as_str())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn warns_on_allowlist_capability_limit_and_provenance_violations() {
    let engine = ValidationEngine::new();

    for (case, manifest, snapshot, expected_codes, expect_empty_offerings) in [
        (
            "anthropic_model_outside_allowlist",
            {
                let mut entry = anthropic_entry();
                entry.model_id.allow = vec!["claude-opus-*".to_string()];
                simple_manifest(entry)
            },
            Some(anthropic_snapshot()),
            &["model_outside_allowlist"][..],
            true,
        ),
        (
            "deepseek_model_outside_allowlist",
            {
                let mut entry = deepseek_entry();
                entry.model_id.allow = vec!["deepseek-v4-pro".to_string()];
                simple_manifest(entry)
            },
            Some(deepseek_snapshot()),
            &["model_outside_allowlist"][..],
            true,
        ),
        (
            "capability_widening",
            {
                let mut entry = anthropic_entry();
                entry.capability_ceiling.image_input = false;
                entry.capability_ceiling.reasoning = false;
                entry.capability_ceiling.tool_calling = false;
                simple_manifest(entry)
            },
            Some(anthropic_snapshot()),
            &[
                "capability_widening_image_input",
                "capability_widening_reasoning",
                "capability_widening_tool_calling",
            ][..],
            false,
        ),
        (
            "limit_exceeds_ceiling",
            {
                let mut entry = anthropic_entry();
                entry.limit_ceiling.context_window_tokens = Some(100_000);
                entry.limit_ceiling.max_output_tokens = Some(4_096);
                simple_manifest(entry)
            },
            Some(anthropic_snapshot()),
            &[
                "limit_exceeds_ceiling_context",
                "limit_exceeds_ceiling_output",
            ][..],
            false,
        ),
        (
            "incomplete_provenance",
            {
                let mut entry = anthropic_entry();
                entry.provenance.reviewed_at = None;
                simple_manifest(entry)
            },
            None,
            &["incomplete_provenance"][..],
            true,
        ),
    ] {
        let report = engine.validate(&manifest, snapshot.as_ref());
        assert!(!report.has_errors(), "case={case}");
        for code in expected_codes {
            assert!(
                report
                    .entries
                    .iter()
                    .any(|e| e.code == *code && e.severity == ValidationSeverity::Warning),
                "case={case} missing warning {code:?}"
            );
        }
        assert_eq!(
            report.offerings.is_empty(),
            expect_empty_offerings,
            "case={case}"
        );
    }
}

#[test]
fn deepseek_manifest_permits_flash_vision_without_allowing_similar_ids() {
    let raw = include_str!("../manifests/deepseek_v1.json");
    let mut manifest = ProviderMappingManifest::parse(raw).unwrap();
    let mut snapshot = deepseek_snapshot();
    let models = &mut snapshot.providers.get_mut("deepseek").unwrap().models;
    let mut flash = models.get("deepseek-v4-flash").unwrap().clone();
    flash.id = "deepseek-flash".into();
    flash.name = Some("DeepSeek Flash".into());
    flash.attachment = Some(true);
    flash
        .modalities
        .as_mut()
        .unwrap()
        .input
        .push("image".into());
    flash.limit = None;
    models.insert(flash.id.clone(), flash.clone());
    flash.id = "deepseek-flash-preview".into();
    models.insert(flash.id.clone(), flash);

    let engine = ValidationEngine::new();
    let report = engine.validate(&manifest, Some(&snapshot));
    assert!(!report.has_errors());
    assert_eq!(report.offerings.len(), 2);
    assert!(report.offerings.iter().any(|offering| {
        offering.model_identity == "deepseek-flash"
            && offering.route_registration == "deepseek@responses"
            && offering.callability == Callability::DiscoveryOnly
    }));
    assert!(!report
        .offerings
        .iter()
        .any(|offering| offering.model_identity == "deepseek-flash-preview"));
    assert!(!report
        .entries
        .iter()
        .any(|entry| entry.code == "capability_widening_image_input"));
    assert!(report.entries.iter().any(|entry| {
        entry.code == "model_outside_allowlist"
            && entry.entry_identity.as_deref() == Some("deepseek/deepseek-flash-preview")
    }));

    // A closed ceiling would suppress Flash's documented vision.
    manifest.providers[0].capability_ceiling.image_input = false;
    let report = engine.validate(&manifest, Some(&snapshot));
    assert!(report.entries.iter().any(|entry| {
        entry.code == "capability_widening_image_input"
            && entry.entry_identity.as_deref() == Some("deepseek/deepseek-flash")
    }));
}
