use super::*;

#[test]
fn parses_anthropic_manifest() {
    let raw = include_str!("../manifests/anthropic_v1.json");
    let manifest = ProviderMappingManifest::parse(raw).unwrap();
    assert_eq!(manifest.schema_version, 1);
    assert_eq!(manifest.providers.len(), 1);
    assert!(manifest.find_provider("anthropic").is_some());
    assert!(manifest.find_provider("openai").is_none());
    let entry = &manifest.providers[0];
    assert_eq!(entry.models_dev_id, "anthropic");
    assert_eq!(entry.holon_provider_id, "anthropic");
    assert_eq!(entry.kind, ProviderKind::Direct);
    assert_eq!(entry.transport, "anthropic_messages");
    assert_eq!(entry.route_registration, "anthropic@default");
    assert!(!entry.enabled);
    assert_eq!(entry.provenance.owner, "holon");
    assert_eq!(entry.provenance.reviewed_at.as_deref(), Some("2026-08-31"));
}

#[test]
fn parses_deepseek_manifest() {
    let raw = include_str!("../manifests/deepseek_v1.json");
    let manifest = ProviderMappingManifest::parse(raw).unwrap();
    assert_eq!(manifest.schema_version, 1);
    assert_eq!(manifest.providers.len(), 1);
    let entry = &manifest.providers[0];
    assert_eq!(entry.models_dev_id, "deepseek");
    assert_eq!(entry.holon_provider_id, "deepseek");
    assert_eq!(entry.kind, ProviderKind::OpenAiCompatible);
    assert_eq!(entry.transport, "openai_responses");
    assert_eq!(entry.route_registration, "deepseek@responses");
    assert!(!entry.enabled);
    assert_eq!(entry.provenance.owner, "holon");
    assert_eq!(entry.provenance.reviewed_at.as_deref(), Some("2026-10-17"));
    assert_eq!(entry.model_id.mode, ModelIdMatchMode::Exact);
    assert_eq!(entry.model_id.allow.len(), 3);
    for model in ["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-flash"] {
        assert!(is_model_allowed(&entry.model_id, model));
    }
    for model in [
        "deepseek-chat",
        "deepseek-reasoner",
        "deepseek-flash-preview",
        "deepseek-v4.1-flash",
    ] {
        assert!(!is_model_allowed(&entry.model_id, model));
    }
    // A provider ceiling permits vision; only model metadata can assert it.
    assert!(entry.capability_ceiling.image_input);
}

#[test]
fn model_id_allowlist_matching_modes_and_globs() {
    for (case, mode, allow, candidate, expected) in [
        (
            "exact_hit",
            ModelIdMatchMode::Exact,
            &["claude-sonnet-4-20250514"][..],
            "claude-sonnet-4-20250514",
            true,
        ),
        (
            "exact_miss_other",
            ModelIdMatchMode::Exact,
            &["claude-sonnet-4-20250514"][..],
            "claude-opus-4",
            false,
        ),
        (
            "exact_miss_suffix",
            ModelIdMatchMode::Exact,
            &["claude-sonnet-4-20250514"][..],
            "claude-sonnet-4-20250514-v2",
            false,
        ),
        (
            "exact_or_pattern_glob_hit",
            ModelIdMatchMode::ExactOrPattern,
            &["claude-*"][..],
            "claude-sonnet-4-20250514",
            true,
        ),
        (
            "exact_or_pattern_glob_miss",
            ModelIdMatchMode::ExactOrPattern,
            &["claude-*"][..],
            "gpt-4o",
            false,
        ),
        (
            "exact_or_pattern_exact_hit",
            ModelIdMatchMode::ExactOrPattern,
            &["claude-sonnet-4-20250514"][..],
            "claude-sonnet-4-20250514",
            true,
        ),
        (
            "exact_or_pattern_exact_miss",
            ModelIdMatchMode::ExactOrPattern,
            &["claude-sonnet-4-20250514"][..],
            "claude-opus-4",
            false,
        ),
        (
            "pattern_glob_hit",
            ModelIdMatchMode::Pattern,
            &["claude-*"][..],
            "claude-sonnet-4",
            true,
        ),
        (
            "pattern_literal_hit",
            ModelIdMatchMode::Pattern,
            &["claude-sonnet-4"][..],
            "claude-sonnet-4",
            true,
        ),
        (
            "pattern_literal_miss",
            ModelIdMatchMode::Pattern,
            &["claude-sonnet-4"][..],
            "claude-opus-4",
            false,
        ),
        (
            "empty_allowlist_rejects_all",
            ModelIdMatchMode::ExactOrPattern,
            &[][..],
            "anything",
            false,
        ),
    ] {
        let rule = ModelIdAllow {
            mode,
            allow: allow.iter().map(|s| (*s).to_string()).collect(),
        };
        assert_eq!(is_model_allowed(&rule, candidate), expected, "case={case}");
    }

    for (pattern, candidate, expected) in [
        ("claude-*", "claude-sonnet-4", true),
        ("claude-*-4", "claude-sonnet-4", true),
        ("claude-*-4", "claude-sonnet-3", false),
        ("*", "anything", true),
        ("exact", "exact", true),
        ("exact", "different", false),
        ("prefix-*", "prefix-suffix", true),
        ("*-suffix", "mid-suffix", true),
    ] {
        assert_eq!(
            glob_match(pattern, candidate),
            expected,
            "pattern={pattern} candidate={candidate}"
        );
    }
}
