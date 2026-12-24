use super::*;
use holon_config::{
    ConnectorInstanceConfigFile, ConnectorPackageMcpTransport, ConnectorPackageProtocol,
    ConnectorPackageSource, ConnectorTransportConfigFile,
};
use serde_json::{json, Value};
use uxc_mcp::EventDescriptor;

fn descriptor(name: &str, delivery: &[&str], meta: Option<Value>) -> EventDescriptor {
    let mut obj = json!({
        "name": name,
        "delivery": delivery,
    });
    if let Some(m) = meta {
        obj.as_object_mut().unwrap().insert("_meta".to_owned(), m);
    }
    serde_json::from_value(obj).expect("valid EventDescriptor")
}

fn make_package(id: &str) -> ConnectorInstanceConfigFile {
    ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Package {
            source: ConnectorPackageSource::Official,
            id: id.to_owned(),
            version: "0.2.0".to_owned(),
            protocol: Some(ConnectorPackageProtocol::Mcp),
            mcp_transport: Some(ConnectorPackageMcpTransport::Stdio),
            config: Default::default(),
            allow_launch: true,
        },
        credential_profile: None,
        env: Default::default(),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    }
}

fn make_stdio(program: &str, args: &[&str]) -> ConnectorInstanceConfigFile {
    ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Stdio {
            program: program.to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
        },
        credential_profile: None,
        env: Default::default(),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    }
}

#[test]
fn classify_consumption_declaration_rejects_removed_legacy_exclusive_protocol() {
    let legacy_tg = descriptor(
        "telegram.bot.updates",
        &["poll"],
        Some(json!({
            "io.holon.consumption": {
                "schemaVersion": 1,
                "mode": "exclusive_single_consumer",
                "recovery": "offset"
            }
        })),
    );
    let legacy_fs = descriptor(
        "feishu.mentions",
        &["poll"],
        Some(json!({
            "io.holon.consumption": {
                "schemaVersion": 1,
                "mode": "exclusive_single_consumer",
                "recovery": "live_only"
            }
        })),
    );

    // Rejected for both known exclusive providers AND unknown/custom servers.
    assert!(matches!(
        classify_consumption_declaration(&legacy_tg, true),
        Err(SourceHostError::LegacyExclusiveProtocolRemoved { ref event_name })
            if event_name == "telegram.bot.updates"
    ));
    assert!(matches!(
        classify_consumption_declaration(&legacy_tg, false),
        Err(SourceHostError::LegacyExclusiveProtocolRemoved { .. })
    ));
    assert!(matches!(
        classify_consumption_declaration(&legacy_fs, true),
        Err(SourceHostError::LegacyExclusiveProtocolRemoved { ref event_name })
            if event_name == "feishu.mentions"
    ));

    // Known exclusive source declaring `replayable` is rejected.
    let fake_replayable = descriptor(
        "telegram.bot.updates",
        &["push"],
        Some(json!({
            "io.holon.consumption": {
                "schemaVersion": 1,
                "mode": "replayable",
                "recovery": "cursor_replay"
            }
        })),
    );
    assert!(matches!(
        classify_consumption_declaration(&fake_replayable, true),
        Err(SourceHostError::InvalidConsumptionDeclaration(_))
    ));

    // Standard Push descriptor (no legacy consumption declaration) on a known
    // exclusive source classifies as ExclusiveStandardPush.
    let standard_tg = descriptor("telegram.bot.updates", &["push"], None);
    assert_eq!(
        classify_consumption_declaration(&standard_tg, true),
        Ok(ConsumptionPath::ExclusiveStandardPush)
    );

    // Non-exclusive standard Poll / Replayable descriptors classify cleanly.
    let gh = descriptor(
        "github.pr.activity",
        &["poll"],
        Some(json!({
            "io.holon.consumption": {
                "schemaVersion": 1,
                "mode": "replayable",
                "recovery": "cursor_replay"
            }
        })),
    );
    assert_eq!(
        classify_consumption_declaration(&gh, false),
        Ok(ConsumptionPath::ReplayableExistingPath)
    );
    let ntfy = descriptor("ntfy.message.received", &["poll"], None);
    assert_eq!(
        classify_consumption_declaration(&ntfy, false),
        Ok(ConsumptionPath::ReplayableExistingPath)
    );

    // Unsupported version & malformed declarations fail closed.
    let future_ver = descriptor(
        "demo.events",
        &["push"],
        Some(json!({
            "io.holon.consumption": {
                "schemaVersion": 99,
                "mode": "replayable"
            }
        })),
    );
    assert!(matches!(
        classify_consumption_declaration(&future_ver, false),
        Err(SourceHostError::UnsupportedContractVersion { version: 99 })
    ));
}

#[test]
fn trusted_provider_derivation_and_exclusive_host_key_validation() {
    assert_eq!(
        derive_trusted_provider_id(&make_package("agentinbox-telegram-mcp")).as_deref(),
        Some("telegram-mcp")
    );
    assert_eq!(
        derive_trusted_provider_id(&make_stdio("/usr/local/bin/agentinbox-telegram-mcp", &[]))
            .as_deref(),
        Some("telegram-mcp")
    );
    assert_eq!(
        derive_trusted_provider_id(&make_package("agentinbox-feishu-mcp")).as_deref(),
        Some("feishu-mcp")
    );
    assert_eq!(
        derive_trusted_provider_id(&make_stdio("agentinbox-feishu-mcp", &[])).as_deref(),
        Some("feishu-mcp")
    );
    assert_eq!(
        derive_trusted_provider_id(&make_package("agentinbox-github-mcp")).as_deref(),
        Some("github-mcp")
    );
    assert_eq!(
        derive_trusted_provider_id(&make_stdio(
            "npx",
            &["-y", "@holon-run/agentinbox-plugin-github@0.2.0"]
        ))
        .as_deref(),
        Some("github-mcp")
    );
    assert_eq!(
        derive_trusted_provider_id(&make_stdio("/tmp/custom-mcp", &[])),
        None
    );

    assert!(is_known_exclusive_provider(Some("telegram-mcp")));
    assert!(is_known_exclusive_provider(Some("feishu-mcp")));
    assert!(!is_known_exclusive_provider(Some("github-mcp")));
    assert!(!is_known_exclusive_provider(None));

    // Deterministic RFC 3986 percent-encoded ExclusiveHostKey derivation.
    let tg_key = ExclusiveHostKey::from_verified_parts(
        "telegram-mcp",
        "127.0.0.1:8080",
        "telegram_bot",
        "7700112233",
    )
    .unwrap();
    assert_eq!(
        tg_key.as_str(),
        "host:v1:telegram-mcp:127.0.0.1%3A8080:telegram_bot:7700112233"
    );

    // Reject credential-like markers and secret shapes in identity segments.
    assert!(ExclusiveHostKey::from_verified_parts(
        "telegram-mcp",
        "api.telegram.org",
        "telegram_bot",
        "7700112233:AAHsecretTokenValue12345678901234567890",
    )
    .is_err());
    assert!(validate_identity_segment("Bearer supersecret1234567890", "field").is_err());
    assert!(validate_identity_segment("secret_value", "field").is_err());
    assert!(validate_identity_segment("", "field").is_err());
}
