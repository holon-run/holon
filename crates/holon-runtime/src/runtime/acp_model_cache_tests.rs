use std::collections::BTreeMap;
use std::time::Duration;

use holon_domain::{AcpModelChoice, AcpThinkingChoice};

use super::*;

fn key(profile: &str, fp: &str) -> AcpModelCacheKey {
    AcpModelCacheKey {
        profile_name: profile.into(),
        config_fingerprint: fp.into(),
    }
}

fn model(id: &str, name: &str) -> AcpModelChoice {
    AcpModelChoice {
        id: id.into(),
        name: name.into(),
    }
}

fn thinking(value: &str, name: &str) -> AcpThinkingChoice {
    AcpThinkingChoice {
        value: value.into(),
        name: name.into(),
    }
}

#[test]
fn round_trips_per_model_thinking_and_strictly_avoids_cross_model_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("acp-model-cache.json");
    let cache = AcpModelDiscoveryCache::open(path.clone());

    let mut by_model = BTreeMap::new();
    by_model.insert(
        "gemini-4-carbon".into(),
        CachedModelThinkingEntry {
            choices: vec![thinking("low", "Low"), thinking("high", "High")],
            default_level: Some("high".into()),
        },
    );
    by_model.insert(
        "gemini-pro-orchestrator".into(),
        CachedModelThinkingEntry {
            choices: Vec::new(),
            default_level: None,
        },
    );

    cache
        .save_refresh(
            key("antigravity", "fp-1"),
            AcpProbeChoices {
                models: vec![
                    model("gemini-4-neon", "Gemini Neon"),
                    model("gemini-4-carbon", "Gemini Carbon"),
                    model("gemini-pro-orchestrator", "Orchestrator"),
                    model("unprobed-model", "Unprobed"),
                ],
                current_model: Some("gemini-4-neon".into()),
                thinking_choices: vec![
                    thinking("low", "Low"),
                    thinking("high", "High"),
                    thinking("xhigh", "Extra"),
                ],
                current_thinking_level: Some("high".into()),
                by_model,
                has_thinking_advertisement: true,
            },
        )
        .unwrap();

    // Reload from disk in a fresh instance to verify atomic JSON persistence.
    let reopened = AcpModelDiscoveryCache::open(path);
    let loaded = reopened
        .get(&key("antigravity", "fp-1"))
        .expect("cache entry persisted");
    assert_eq!(loaded.models.len(), 4);
    assert_eq!(
        loaded
            .thinking
            .entry_for_model("gemini-4-neon")
            .unwrap()
            .choices
            .len(),
        3
    );
    assert_eq!(
        loaded
            .thinking
            .entry_for_model("gemini-4-carbon")
            .unwrap()
            .choices
            .len(),
        2
    );
    assert!(loaded
        .thinking
        .entry_for_model("gemini-pro-orchestrator")
        .unwrap()
        .choices
        .is_empty());
    // Unprobed model MUST return None rather than silently borrowing Neon's default_choices.
    assert!(loaded.thinking.entry_for_model("unprobed-model").is_none());
    // Unknown-model fallback still returns default_choices for brand-new harness-default agents.
    assert_eq!(loaded.thinking.choices_for_unknown_model().len(), 3);
}

#[test]
fn recovers_from_corrupt_file_and_enforces_ttl_and_max_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("acp-model-cache.json");
    std::fs::write(&path, "{not valid json").unwrap();

    // Corrupt file must not panic or fail open.
    let cache = AcpModelDiscoveryCache::open_with_limits(path.clone(), Duration::from_secs(60), 2);
    assert!(cache.get(&key("antigravity", "fp-1")).is_none());

    // Enforce max_entries = 2 (oldest entry evicted on 3rd insert).
    for idx in 1..=3 {
        cache
            .replace(
                key("antigravity", &format!("fp-{idx}")),
                vec![model(&format!("m-{idx}"), &format!("M{idx}"))],
                CachedAcpThinkingChoices::default(),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    let reopened =
        AcpModelDiscoveryCache::open_with_limits(path.clone(), Duration::from_secs(60), 2);
    assert!(reopened.get(&key("antigravity", "fp-1")).is_none());
    assert!(reopened.get(&key("antigravity", "fp-2")).is_some());
    assert!(reopened.get(&key("antigravity", "fp-3")).is_some());

    // Zero TTL treats entries as expired on read and prunes on open.
    std::thread::sleep(Duration::from_millis(5));
    let expired = AcpModelDiscoveryCache::open_with_limits(path, Duration::from_millis(1), 2);
    assert!(expired.get(&key("antigravity", "fp-2")).is_none());
    assert!(expired.get(&key("antigravity", "fp-3")).is_none());
}
