use super::*;
use serde_json::json;

#[test]
fn legacy_connector_config_reads_toml_and_json_and_writes_new_keys() {
    let legacy_toml = r#"
[mcp.installations.demo]
transport = "streamable_http"
url = "https://example.test/mcp"

[[mcp.grants]]
agent_id = "reader"
installation_id = "demo"
tools = ["list"]
"#;
    let legacy_json = json!({
        "mcp": {
            "installations": {
                "demo": { "transport": "streamable_http", "url": "https://example.test/mcp" }
            },
            "grants": [{ "agent_id": "reader", "installation_id": "demo", "tools": ["list"] }]
        }
    });
    let from_toml: HolonConfigFile = toml::from_str(legacy_toml).unwrap();
    let from_json: HolonConfigFile = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(from_toml.connectors, from_json.connectors);
    assert!(from_toml
        .connectors
        .resolve_tool_binding("reader", "demo", "list")
        .is_ok());
    assert!(from_toml
        .connectors
        .resolve_tool_binding("other", "demo", "list")
        .is_err());
    let json = serde_json::to_value(&from_json).unwrap();
    assert!(json.get("mcp").is_none());
    let binding = &json["connectors"]["bindings"][0];
    assert_eq!(binding["connector_id"], "demo");
    assert!(binding.get("installation_id").is_none());
    let toml = toml::to_string(&from_toml).unwrap();
    assert!(toml.contains("[connectors.instances.demo]"));
    assert!(toml.contains("connector_id = \"demo\""));
    assert!(!toml.contains("installation_id"));
}

#[test]
fn connector_registry_rejects_invalid_transport_options() {
    let valid = json!({
        "transport": "openapi",
        "url": "https://example.test/api",
        "schema_url": "file:///operator/approved-schema.json",
        "headers": {"X-Api-Version": "1"},
        "idle_ttl_secs": 0
    });
    let deserialize = |install: Value| {
        serde_json::from_value::<ConnectorConfigFile>(json!({
            "installations": { "demo": install }
        }))
    };
    assert!(deserialize(valid.clone()).is_ok());

    for (field, invalid) in [
        ("url", json!("ftp://example.test/api")),
        ("url", json!("https://example.test/api#fragment")),
        ("url", json!("https://user:fixture@example.test/api")),
        ("schema_url", json!("relative/schema.json")),
        ("schema_url", json!("https://example.test/schema#fragment")),
        ("headers", json!({"": "v"})),
        ("headers", json!({"X-Version": "line\r\nbreak"})),
        ("env", json!({"K": "V"})),
        ("idle_ttl_secs", json!(1)),
        ("exclusive_keys", json!(["resource"])),
        ("session_scope", json!("shared")),
        ("poll_scope", json!("shared")),
    ] {
        let mut raw = valid.clone();
        raw[field] = invalid;
        assert!(deserialize(raw).is_err(), "accepted invalid {field}");
    }

    for transport in ["openapi", "graphql", "jsonrpc"] {
        let parsed = serde_json::from_value::<ConnectorConfigFile>(json!({
            "installations": { "demo": { "transport": transport, "url": "https://example.test" } },
            "grants": [{ "agent_id": "reader", "connector_id": "demo", "events": [{"event_name": "changed"}] }]
        }));
        assert!(parsed.unwrap_err().to_string().contains("MCP only"));
    }
}

fn sample_config() -> ConnectorConfigFile {
    let mut cfg = ConnectorConfigFile::default();
    cfg.instances.insert(
        "github-work".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::StreamableHttp {
                url: "https://mcp.work.example/mcp".into(),
            },
            credential_profile: Some("github-work".into()),
            env: BTreeMap::new(),
            min_poll_interval_ms: None,
            connect_timeout_ms: None,
            request_timeout_ms: None,
            close_timeout_ms: None,
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    cfg.instances.insert(
        "github-personal".into(),
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::Stdio {
                program: "/usr/local/bin/github-mcp".into(),
                args: vec!["--stdio".into()],
            },
            credential_profile: Some("github-personal".into()),
            env: BTreeMap::from([("GITHUB_TOKEN".into(), "{{secret}}".into())]),
            min_poll_interval_ms: Some(2_000),
            connect_timeout_ms: None,
            request_timeout_ms: None,
            close_timeout_ms: None,
            idle_ttl_secs: None,
            session_scope: None,
            poll_scope: None,
            exclusive_keys: Vec::new(),
        },
    );
    cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent-1".into(),
        connector_id: "github-work".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "github.repo.events".into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!("holon-run/holon"))]),
            allowed_delivery: vec!["poll".into()],
        }],
        tools: vec!["get_pr".into()],
    });
    cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent-1".into(),
        connector_id: "github-personal".into(),
        events: vec![McpEventBindingConfigFile {
            event_name: "github.repo.events".into(),
            allowed_arguments: BTreeMap::from([("repo".into(), json!("me/personal"))]),
            allowed_delivery: Vec::new(),
        }],
        tools: vec![],
    });
    cfg
}

#[test]
fn overlapping_installations_return_ambiguous_source_until_explicitly_selected() {
    let cfg = sample_config();
    let args = json!({ "repo": "holon-run/holon" })
        .as_object()
        .unwrap()
        .clone();
    let err = cfg
        .resolve_event_binding("agent-1", None, "github.repo.events", &args)
        .unwrap_err();
    assert_eq!(
        err,
        McpBindingError::AmbiguousSource {
            event_name: "github.repo.events".into(),
            candidates: vec!["github-personal".into(), "github-work".into()],
        }
    );

    let resolved = cfg
        .resolve_event_binding("agent-1", Some("github-work"), "github.repo.events", &args)
        .expect("explicit installation binds");
    assert_eq!(resolved.installation_id, "github-work");
}

#[test]
fn event_delivery_is_the_union_of_all_grants_for_the_event() {
    let mut cfg = sample_config();
    let event_name = "github.repo.events";
    let agent_id = "agent-1";
    let installation_id = "github-work";
    let exact = cfg
        .bindings
        .iter_mut()
        .find(|grant| grant.agent_id == agent_id && grant.connector_id == installation_id)
        .unwrap();
    exact.events[0].allowed_delivery = vec!["poll".into()];
    let mut wildcard = exact.clone();
    wildcard.agent_id = "*".into();
    // Advisory arguments do not exclude a grant from the delivery union.
    wildcard.events[0].allowed_arguments = BTreeMap::from([("repo".into(), json!("other/repo"))]);
    wildcard.events[0].allowed_delivery = vec!["stream".into()];
    cfg.bindings.push(wildcard);

    let args = json!({ "repo": "holon-run/holon" });
    for _ in 0..2 {
        let resolved = cfg
            .resolve_event_binding(
                agent_id,
                Some(installation_id),
                event_name,
                args.as_object().unwrap(),
            )
            .unwrap();
        assert!(resolved.allows_delivery("poll"));
        assert!(resolved.allows_delivery("stream"));
        cfg.bindings.reverse();
    }
}

#[test]
fn binding_for_repo_a_admits_subscription_for_repo_b() {
    let cfg = sample_config();
    let args = json!({ "repo": "other/repo" });
    let resolved = cfg
        .resolve_event_binding(
            "agent-1",
            Some("github-work"),
            "github.repo.events",
            args.as_object().unwrap(),
        )
        .expect("advisory allowed_arguments must not block the subscription");
    assert_eq!(resolved.installation_id, "github-work");
    assert_eq!(
        cfg.bindings[0].events[0].allowed_arguments.get("repo"),
        Some(&json!("holon-run/holon"))
    );
}

#[test]
fn advisory_argument_hints_do_not_gate_subscription_admission() {
    let cfg = sample_config();
    for args in [
        json!({ "repo": "other/repo" }),
        json!({ "repo": "*" }),
        json!({}),
        json!({ "repo": "holon-run/holon", "state": "open" }),
    ] {
        let resolved = cfg
            .resolve_event_binding(
                "agent-1",
                Some("github-work"),
                "github.repo.events",
                args.as_object().unwrap(),
            )
            .expect("advisory hints must not reject subscription arguments");
        assert_eq!(resolved.installation_id, "github-work");
    }
}

#[test]
fn unbound_event_and_delivery_mode_remain_denied() {
    let cfg = sample_config();
    let args = json!({ "repo": "holon-run/holon" });
    assert!(matches!(
        cfg.resolve_event_binding(
            "agent-2",
            Some("github-work"),
            "github.repo.events",
            args.as_object().unwrap(),
        ),
        Err(McpBindingError::SourceUnavailable(_))
    ));
    assert!(matches!(
        cfg.resolve_event_binding(
            "agent-1",
            Some("github-work"),
            "github.other.events",
            args.as_object().unwrap(),
        ),
        Err(McpBindingError::SourceUnavailable(_))
    ));
    let resolved = cfg
        .resolve_event_binding(
            "agent-1",
            Some("github-work"),
            "github.repo.events",
            args.as_object().unwrap(),
        )
        .unwrap();
    assert!(resolved.allows_delivery("poll"));
    assert!(!resolved.allows_delivery("stream"));
}

#[test]
fn tool_grant_is_fail_closed() {
    let cfg = sample_config();
    assert!(cfg
        .resolve_tool_binding("agent-1", "github-work", "get_pr")
        .is_ok());
    assert!(matches!(
        cfg.resolve_tool_binding("agent-1", "github-work", "delete_repo"),
        Err(McpBindingError::GrantDenied(_))
    ));
    assert!(matches!(
        cfg.resolve_tool_binding("agent-2", "github-work", "get_pr"),
        Err(McpBindingError::GrantDenied(_))
    ));
}

#[test]
fn credential_template_expands_and_fails_closed_on_missing_field() {
    let mut profile = CredentialProfileFile::new(CredentialKind::BearerToken, "ghp_secret".into());
    profile.fields.insert("app_id".into(), "cli_abc".into());
    assert_eq!(
        render_credential_template("Bearer {{secret}} ({{app_id}})", Some(&profile)).unwrap(),
        "Bearer ghp_secret (cli_abc)"
    );
    assert!(render_credential_template("{{missing}}", Some(&profile)).is_err());
    assert!(render_credential_template("plain-value", None).unwrap() == "plain-value");
}

#[test]
fn session_pool_fields_default_to_ephemeral_per_agent_and_validate_exclusive_keys() {
    let raw = json!({
        "transport": "stdio",
        "program": "/usr/local/bin/playwright-mcp"
    });
    let parsed: ConnectorInstanceConfigFile = serde_json::from_value(raw).unwrap();
    assert_eq!(parsed.idle_ttl_secs(), 0);
    assert_eq!(parsed.session_scope(), McpSessionScope::PerAgent);
    assert!(!parsed.forces_isolated_polling());
    assert!(serde_json::to_value(&parsed)
        .unwrap()
        .get("poll_scope")
        .is_none());

    // Legacy `shared` reads cleanly, does not isolate, and omits `poll_scope` on write.
    let mut legacy_shared: ConnectorInstanceConfigFile = serde_json::from_value(json!({
        "transport": "stdio",
        "program": "/usr/local/bin/playwright-mcp",
        "poll_scope": "shared"
    }))
    .unwrap();
    assert_eq!(legacy_shared.session_scope(), McpSessionScope::PerAgent);
    assert!(!legacy_shared.forces_isolated_polling());
    assert!(serde_json::to_value(&legacy_shared)
        .unwrap()
        .get("poll_scope")
        .is_none());
    legacy_shared.poll_scope = Some(McpSessionScope::PerAgent);
    assert!(legacy_shared.forces_isolated_polling());
    assert_eq!(
        serde_json::to_value(&legacy_shared).unwrap()["poll_scope"],
        "per_agent"
    );
    // Legacy explicit `per_agent` round-trips without silently relaxing isolation.
    let round_tripped: ConnectorInstanceConfigFile =
        serde_json::from_value(serde_json::to_value(&legacy_shared).unwrap()).unwrap();
    assert!(round_tripped.forces_isolated_polling());
    assert!(parsed.exclusive_keys.is_empty());
    assert!(parsed.validate("playwright").is_ok());

    let pooled_raw = json!({
        "transport": "stdio",
        "program": "/usr/local/bin/playwright-mcp",
        "idle_ttl_secs": 300,
        "session_scope": "shared",
        "exclusive_keys": ["chrome-profile:/tmp/profile-a"]
    });
    let pooled: ConnectorInstanceConfigFile = serde_json::from_value(pooled_raw).unwrap();
    assert_eq!(pooled.idle_ttl_secs(), 300);
    assert_eq!(pooled.session_scope(), McpSessionScope::Shared);
    assert!(!pooled.forces_isolated_polling());
    assert_eq!(pooled.exclusive_keys, vec!["chrome-profile:/tmp/profile-a"]);
    assert!(pooled.validate("playwright").is_ok());

    let mut bad = pooled.clone();
    bad.exclusive_keys = vec!["   ".into()];
    assert!(bad.validate("playwright").is_err());
    bad.exclusive_keys = vec!["line1\nline2".into()];
    assert!(bad.validate("playwright").is_err());
}
