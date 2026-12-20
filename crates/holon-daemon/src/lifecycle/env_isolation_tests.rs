use super::*;

/// `holon daemon start/restart` must not bake single-turn variables into
/// the long-lived `holon serve` child (#4937 AC4).
#[test]
fn daemon_launch_strips_single_turn_env_keys_only() {
    let vars = vec![
        ("HOLON_AGENT_HOME".to_string(), "/agent/home".to_string()),
        ("HOLON_RUNTIME".to_string(), "1".to_string()),
        (
            "HOLON_CALLER_AGENT_ID".to_string(),
            "other-agent".to_string(),
        ),
        (
            "HOLON_CALLER_SOURCE_WORK_ITEM_ID".to_string(),
            "work_123".to_string(),
        ),
        (
            "HOLON_EXTERNAL_TRIGGER_URL".to_string(),
            "http://127.0.0.1/trigger".to_string(),
        ),
        // Legitimate serve-environment links stay inherited.
        (
            "HOLON_CONTROL_TOKEN".to_string(),
            "control-token".to_string(),
        ),
        ("HOLON_CONTROL_AUTH_MODE".to_string(), "token".to_string()),
        ("HOLON_AGENT_ID".to_string(), "default-agent".to_string()),
        ("PATH".to_string(), "/usr/bin".to_string()),
    ];

    let mut stripped = daemon_single_turn_env_keys_from(vars);
    stripped.sort();
    assert_eq!(
        stripped,
        vec![
            "HOLON_AGENT_HOME".to_string(),
            "HOLON_CALLER_AGENT_ID".to_string(),
            "HOLON_CALLER_SOURCE_WORK_ITEM_ID".to_string(),
            "HOLON_EXTERNAL_TRIGGER_URL".to_string(),
            "HOLON_RUNTIME".to_string(),
        ],
        "single-turn keys must be stripped, keep control-plane and explicit-agent keys"
    );
}
