use super::*;
use std::fs;

fn load(contents: &str) -> ClaudeSettingsEnv {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    fs::write(&path, contents).unwrap();
    load_settings_env_at(&path)
}

#[test]
fn filesystem_load_handles_missing_and_unreadable_paths() {
    let directory = tempfile::tempdir().unwrap();

    let missing = load_settings_env_at(&directory.path().join("settings.json"));
    assert!(missing.env.is_empty());
    assert_eq!(missing.diagnostic, None);

    // A directory is never readable as a settings file.
    let unreadable = load_settings_env_at(directory.path());
    assert!(unreadable.env.is_empty());
    assert_eq!(
        unreadable.diagnostic.map(|diagnostic| diagnostic.category),
        Some(ClaudeSettingsIssue::Unreadable)
    );
}

#[test]
fn malformed_or_incompatible_settings_yields_single_diagnostic() {
    for (case, content, expected_category, expected_detail) in [
        (
            "malformed_json",
            "{\"env\": {\"KEY\": 1}",
            ClaudeSettingsIssue::InvalidJson,
            "line 1 column",
        ),
        (
            "incompatible_root",
            "[\"env\"]",
            ClaudeSettingsIssue::IncompatibleRoot,
            "array",
        ),
        (
            "incompatible_env",
            "{\"env\": \"KEY=value\"}",
            ClaudeSettingsIssue::IncompatibleEnv,
            "/env",
        ),
    ] {
        let loaded = load(content);
        assert!(loaded.env.is_empty(), "case={case}");
        let diagnostic = loaded
            .diagnostic
            .unwrap_or_else(|| panic!("case={case}: expected diagnostic"));
        assert_eq!(diagnostic.category, expected_category, "case={case}");
        assert!(
            diagnostic.detail.contains(expected_detail),
            "case={case}: missing `{expected_detail}` in `{}`",
            diagnostic.detail
        );
        assert!(
            diagnostic.to_string().contains(CLAUDE_SETTINGS_SOURCE),
            "case={case}"
        );
    }
}

#[test]
fn scalar_env_values_stringify_null_is_unset_and_unknown_top_level_fields_ignored() {
    let loaded = load(
        r#"{"env": {"STRING": "value", "INT": 1, "FLOAT": 1.50, "TRUE": true, "FALSE": false, "UNSET": null}, "permissions": {"allow": []}}"#,
    );
    assert_eq!(loaded.diagnostic, None);
    let mut expected = HashMap::new();
    expected.insert("STRING".to_string(), "value".to_string());
    expected.insert("INT".to_string(), "1".to_string());
    expected.insert("FLOAT".to_string(), "1.5".to_string());
    expected.insert("TRUE".to_string(), "true".to_string());
    expected.insert("FALSE".to_string(), "false".to_string());
    assert_eq!(loaded.env, expected);
}

#[test]
fn unsupported_env_values_are_skipped_escaped_and_aggregated_once() {
    let loaded = load(
        r#"{"env": {"KEEP": "1", "OBJECT": {"nested": "secret"}, "ARRAY": ["secret"], "A/B~C": ["secret"]}}"#,
    );
    assert_eq!(
        loaded.env.get("KEEP").map(String::as_str),
        Some("1"),
        "legal entries must survive"
    );
    assert_eq!(loaded.env.len(), 1);
    let diagnostic = loaded.diagnostic.unwrap();
    assert_eq!(
        diagnostic.category,
        ClaudeSettingsIssue::UnsupportedEnvValues
    );
    assert!(diagnostic.detail.contains("/env/OBJECT (object)"));
    assert!(diagnostic.detail.contains("/env/ARRAY (array)"));
    assert!(diagnostic.detail.contains("/env/A~1B~0C (array)"));
    assert!(!diagnostic.to_string().contains("secret"));
}
