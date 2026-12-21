use super::*;
use holon_config::ConnectorTransportConfigFile;
use std::collections::BTreeMap;

fn sample_installation() -> ConnectorInstanceConfigFile {
    ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Stdio {
            program: "/usr/local/bin/playwright-mcp".into(),
            args: vec!["--headless".into()],
        },
        credential_profile: Some("browser-auth".into()),
        env: BTreeMap::from([("TOKEN".into(), "{{secret}}".into())]),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: Some(300),
        session_scope: Some(McpSessionScope::PerAgent),
        poll_scope: None,
        exclusive_keys: vec!["chrome:profile-a".into()],
    }
}

#[test]
fn session_fingerprint_changes_on_config_or_credential_or_policy_edits() {
    let base = sample_installation();
    let fp_base = session_config_fingerprint(&base, Some("cred-hash-1"));

    let fp_cred_changed = session_config_fingerprint(&base, Some("cred-hash-2"));
    assert_ne!(fp_base, fp_cred_changed);

    let mut args_changed = base.clone();
    args_changed.transport = ConnectorTransportConfigFile::Stdio {
        program: "/usr/local/bin/playwright-mcp".into(),
        args: vec!["--headed".into()],
    };
    assert_ne!(
        fp_base,
        session_config_fingerprint(&args_changed, Some("cred-hash-1"))
    );

    let mut excl_changed = base.clone();
    excl_changed.exclusive_keys = vec!["chrome:profile-b".into()];
    assert_ne!(
        fp_base,
        session_config_fingerprint(&excl_changed, Some("cred-hash-1"))
    );

    let mut ttl_changed = base.clone();
    ttl_changed.idle_ttl_secs = Some(60);
    assert_ne!(
        fp_base,
        session_config_fingerprint(&ttl_changed, Some("cred-hash-1"))
    );

    // Session key never contains raw secret strings.
    assert!(!fp_base.contains("cred-hash-1"));
}

#[test]
fn parse_session_key_extracts_scope_agent_and_connector() {
    let per_agent = parse_session_key("agent:agent-a|inst:github-inbox|fp:abcdef0123")
        .expect("valid per_agent key");
    assert_eq!(
        per_agent,
        ParsedSessionKey {
            scope: McpSessionScope::PerAgent,
            agent_id: Some("agent-a".into()),
            connector_id: "github-inbox".into(),
        }
    );

    let shared =
        parse_session_key("shared|inst:github-inbox|fp:abcdef0123").expect("valid shared key");
    assert_eq!(
        shared,
        ParsedSessionKey {
            scope: McpSessionScope::Shared,
            agent_id: None,
            connector_id: "github-inbox".into(),
        }
    );

    let pipe_id = parse_session_key("agent:agent-a|inst:foo|inst:bar|fp:abcdef0123")
        .expect("valid connector ID containing |inst:");
    assert_eq!(pipe_id.connector_id, "foo|inst:bar");
    assert_ne!(pipe_id.connector_id, "bar");

    for invalid in [
        "",
        "agent:|inst:github-inbox|fp:abc",
        "agent:a|inst:|fp:abc",
        "agent:a|inst:github-inbox|fp:",
        "other|inst:github-inbox|fp:abc",
        "shared|fp:abc",
    ] {
        assert!(
            parse_session_key(invalid).is_none(),
            "expected invalid key: {invalid}"
        );
    }
}
