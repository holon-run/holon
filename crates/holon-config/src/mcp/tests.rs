use super::*;
use serde_json::json;

#[test]
fn openapi_literals_are_public_only_and_scoped_to_packages() {
    let mixed = json!({"type":"headers","fields":[{"name":"key","sensitive":true}],
        "headers":[{"name":"Authorization","template":"Bearer {{key}}"},
                   {"name":"X-Revision","template":"2026-03-11"}]});
    let parse = |value| serde_json::from_value::<HttpConnectorAuth>(value).unwrap();
    let valid = parse(mixed.clone());
    assert!(crate::http_auth_templates(&valid).is_err());
    assert_eq!(crate::openapi_package_templates(&valid).unwrap().len(), 2);
    for (field, invalid) in [
        ("name", "AUTHORIZATION"),
        ("name", "x-apI_Key"),
        ("name", "X-AuthToken"),
        ("name", "X-Signature"),
        ("name", "X-Forwarded-For"),
        ("name", "Cookie"),
        ("template", "{{key}}"),
        ("template", "{{other}}"),
        ("template", "Bearer {{key}}"),
        ("template", "{invalid}"),
        ("template", "${env.KEY}"),
        ("template", "env:KEY"),
        ("template", "Basic fixture"),
        ("template", "ghp_fixture"),
        ("template", "sk-fixture"),
        ("template", "bad\r\nvalue"),
        ("template", "bad\u{7f}"),
        ("template", " leading"),
        ("template", "trailing "),
        ("template", ""),
    ] {
        let mut auth = mixed.clone();
        auth["headers"][1][field] = json!(invalid);
        let err = crate::openapi_package_templates(&parse(auth)).unwrap_err();
        assert!(!err.to_string().contains("fixture"));
    }
    let mut unused = mixed.clone();
    unused["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"extra","sensitive":true}));
    assert!(crate::openapi_package_templates(&parse(unused)).is_err());
    let mut many = mixed;
    for i in 3..=17 {
        many["headers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":format!("X-Revision-{i}"),"template":"alpha"}));
        assert_eq!(
            crate::openapi_package_templates(&parse(many.clone())).is_ok(),
            i <= 16
        );
    }
}

#[test]
fn legacy_connector_config_reads_toml_and_json_and_projects_legacy_migrated_access() {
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
    assert_eq!(
        from_toml.connectors.effective_access_source(),
        ConnectorAccessSource::LegacyMigrated
    );
    assert!(from_toml
        .connectors
        .legacy_migration_warning()
        .is_some_and(|w| w.contains("source=legacy_migrated")));
    // Legacy binding expands to connector-wide access (any tool on demo is admitted).
    assert!(from_toml
        .connectors
        .resolve_tool_binding("reader", "demo", "list")
        .is_ok());
    assert!(from_toml
        .connectors
        .resolve_tool_binding("reader", "demo", "any_other_tool")
        .is_ok());
    assert!(from_toml
        .connectors
        .resolve_tool_binding("other", "demo", "list")
        .is_err());
    let listed = from_toml.connectors.list_bound_instances("reader");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].source,
        Some(ConnectorAccessSource::LegacyMigrated)
    );
    assert_eq!(listed[0].access_scope, Some(ConnectorAccessScope::Direct));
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
fn unauthorized_agent_remains_denied_and_accessible_connector_allows_all_events_and_deliveries() {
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
    // Under connector-wide access, legacy per-event/per-delivery ceilings no
    // longer restrict admission; MCP server EventDescriptor decides supported
    // events and delivery modes.
    let resolved = cfg
        .resolve_event_binding(
            "agent-1",
            Some("github-work"),
            "github.other.events",
            args.as_object().unwrap(),
        )
        .unwrap();
    assert!(resolved.allows_delivery("poll"));
    assert!(resolved.allows_delivery("stream"));
    assert!(resolved.allows_delivery("push"));
}

#[test]
fn tool_access_is_connector_wide_and_fail_closed_for_unauthorized_agents() {
    let cfg = sample_config();
    assert!(cfg
        .resolve_tool_binding("agent-1", "github-work", "get_pr")
        .is_ok());
    // Legacy narrowed tool list expands to connector-wide access for agent-1.
    assert!(cfg
        .resolve_tool_binding("agent-1", "github-work", "delete_repo")
        .is_ok());
    // Event-only legacy binding on github-personal also projects to connector-wide access.
    assert!(cfg
        .resolve_tool_binding("agent-1", "github-personal", "any_tool")
        .is_ok());
    // Unauthorized agent-2 remains denied.
    assert!(matches!(
        cfg.resolve_tool_binding("agent-2", "github-work", "get_pr"),
        Err(McpBindingError::GrantDenied(_))
    ));
}

#[test]
fn canonical_access_is_sole_admission_source_even_when_empty_and_legacy_bindings_exist() {
    let mut cfg = sample_config();
    assert_eq!(
        cfg.effective_access_source(),
        ConnectorAccessSource::LegacyMigrated
    );
    // Materializing canonical access preserves legacy bindings on disk while switching source.
    let report = cfg.materialize_access();
    assert!(report.materialized);
    assert!(!report.already_canonical);
    assert_eq!(report.access_count, 2);
    assert_eq!(report.legacy_binding_count, 2);
    assert!(report
        .warning
        .as_deref()
        .is_some_and(|w| w.contains("source=legacy_migrated")));
    assert_eq!(cfg.bindings.len(), 2);
    assert_eq!(
        cfg.effective_access_source(),
        ConnectorAccessSource::Canonical
    );

    // Second materialize is idempotent.
    let second = cfg.materialize_access();
    assert!(!second.materialized);
    assert!(second.already_canonical);
    assert!(second.warning.is_none());

    // Emptying canonical access must NOT re-admit from legacy bindings, and
    // serializes `"access": []` so reload preserves empty canonical access.
    cfg.access = Some(Vec::new());
    let serialized = serde_json::to_value(&cfg).unwrap();
    assert_eq!(serialized["access"], json!([]));
    assert!(serialized["bindings"].as_array().unwrap().len() == 2);
    let reloaded: ConnectorConfigFile = serde_json::from_value(serialized).unwrap();
    assert!(reloaded.has_canonical_access());
    assert!(reloaded.has_legacy_bindings());
    assert!(!reloaded.is_legacy_migrated());
    assert!(reloaded.effective_access().is_empty());
    assert!(reloaded
        .resolve_tool_binding("agent-1", "github-work", "get_pr")
        .is_err());
    assert!(reloaded
        .resolve_event_binding(
            "agent-1",
            Some("github-work"),
            "github.repo.events",
            &serde_json::Map::new(),
        )
        .is_err());
}

#[test]
fn canonical_access_classifies_direct_inherited_and_both_scopes() {
    let mut cfg = sample_config();
    cfg.access = Some(vec![
        ConnectorAccessConfigFile {
            agent_id: "agent-1".into(),
            connector_id: "github-work".into(),
        },
        ConnectorAccessConfigFile {
            agent_id: "*".into(),
            connector_id: "github-work".into(),
        },
        ConnectorAccessConfigFile {
            agent_id: "*".into(),
            connector_id: "github-personal".into(),
        },
    ]);
    assert_eq!(
        cfg.access_scope_for("agent-1", "github-work"),
        Some(ConnectorAccessScope::DirectAndInherited)
    );
    assert_eq!(
        cfg.access_scope_for("agent-1", "github-personal"),
        Some(ConnectorAccessScope::Inherited)
    );
    assert_eq!(
        cfg.access_scope_for("agent-2", "github-work"),
        Some(ConnectorAccessScope::Inherited)
    );
    let listed = cfg.list_bound_instances("agent-1");
    assert_eq!(listed.len(), 2);
    let personal = listed
        .iter()
        .find(|i| i.connector_id == "github-personal")
        .unwrap();
    let work = listed
        .iter()
        .find(|i| i.connector_id == "github-work")
        .unwrap();
    assert_eq!(personal.source, Some(ConnectorAccessSource::Canonical));
    assert_eq!(personal.access_scope, Some(ConnectorAccessScope::Inherited));
    assert_eq!(work.source, Some(ConnectorAccessSource::Canonical));
    assert_eq!(
        work.access_scope,
        Some(ConnectorAccessScope::DirectAndInherited)
    );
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
