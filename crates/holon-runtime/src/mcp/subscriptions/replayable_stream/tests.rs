use super::*;
use crate::mcp::packages::{
    LockFileEntry, McpPackageSpec, PackageLock, PACKAGE_LOCK_FILE, PACKAGE_STORE_DIR,
};
use holon_config::{ConnectorPackageProtocol, ConnectorPackageSource, McpSessionScope};
use serde_json::json;
use std::collections::BTreeMap;

fn descriptor_with_meta(name: &str, delivery: &[&str], meta: Option<Value>) -> EventDescriptor {
    let mut obj = json!({
        "name": name,
        "inputSchema": {"type": "object"},
        "delivery": delivery,
    });
    if let Some(meta) = meta {
        obj["_meta"] = meta;
    }
    serde_json::from_value(obj).expect("valid EventDescriptor")
}

fn replayable_cursor_meta() -> Value {
    json!({
        "io.holon.consumption": {
            "schemaVersion": 1,
            "mode": "replayable",
            "recovery": "cursor_replay"
        }
    })
}

fn stdio_installation(program: &str, args: &[&str]) -> ConnectorInstanceConfigFile {
    ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Stdio {
            program: program.to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
        },
        credential_profile: Some("gh-pat".to_owned()),
        env: BTreeMap::from([("GITHUB_TOKEN".to_owned(), "{{secret}}".to_owned())]),
        min_poll_interval_ms: Some(1_000),
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    }
}

fn write_test_package(
    home_dir: &Path,
    source: ConnectorPackageSource,
    id: &str,
    version: &str,
    command: &str,
    args: &[&str],
) {
    let dir = home_dir
        .join(PACKAGE_STORE_DIR)
        .join(source.as_str())
        .join(id)
        .join(version);
    std::fs::create_dir_all(&dir).unwrap();
    let args_yaml: String = args
        .iter()
        .map(|arg| format!("  - {}\n", serde_json::to_string(arg).unwrap()))
        .collect();
    let manifest_text = format!(
        "formatVersion: 1\nid: {id}\nversion: {version}\nname: GitHub MCP\nsummary: Official GitHub MCP\nprotocol: mcp\ntransport: stdio\ncommand: {}\nargs:\n{args_yaml}requires:\n  capabilities:\n    - mcp\n    - mcp-stdio\n",
        serde_json::to_string(command).unwrap(),
    );
    let manifest_bytes = manifest_text.as_bytes();
    std::fs::write(dir.join("connector.yaml"), manifest_bytes).unwrap();
    let sha = format!("{:x}", Sha256::digest(manifest_bytes));
    let lock = PackageLock {
        schema: 1,
        source,
        origin: "https://holon.run".to_owned(),
        id: id.to_owned(),
        version: version.to_owned(),
        name: "GitHub MCP".to_owned(),
        summary: "Official GitHub MCP".to_owned(),
        protocol: "mcp".to_owned(),
        base_url: String::new(),
        api_schema: None,
        auth_type: String::new(),
        auth: None,
        mcp: Some(McpPackageSpec {
            transport: "stdio".to_owned(),
            command: command.to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            config: Vec::new(),
            credentials: Vec::new(),
            permissions: Vec::new(),
        }),
        remote_mcp: None,
        capabilities: vec!["mcp".to_owned(), "mcp-stdio".to_owned()],
        description: None,
        files: vec![LockFileEntry {
            path: format!("{id}/{version}/connector.yaml"),
            bytes: manifest_bytes.len() as u64,
            sha256: sha,
        }],
        installed_at: Utc::now(),
    };
    std::fs::write(
        dir.join(PACKAGE_LOCK_FILE),
        serde_json::to_vec_pretty(&lock).unwrap(),
    )
    .unwrap();
}

#[test]
fn verify_replayable_stream_semantics_requires_verified_declaration_and_server() {
    for event in [
        "github.repo.events",
        "github.repo.ci_runs",
        "github.pr.activity",
        "github.pr.checks_settled",
    ] {
        let desc = descriptor_with_meta(event, &["poll"], Some(replayable_cursor_meta()));
        assert_eq!(
            verify_replayable_stream_semantics_parts(true, Some("agentinbox-github-mcp"), &desc),
            ReplayableVerification::VerifiedCursorReplay
        );
        assert_eq!(
            verify_replayable_stream_semantics_parts(
                true,
                Some("@holon-run/agentinbox-plugin-github"),
                &desc,
            ),
            ReplayableVerification::VerifiedCursorReplay
        );
    }

    // Disguised same-name binary omitting io.holon.consumption stays unverified (isolated).
    let omitted_meta = descriptor_with_meta("github.pr.activity", &["poll"], None);
    assert_eq!(
        verify_replayable_stream_semantics_parts(
            true,
            Some("agentinbox-github-mcp"),
            &omitted_meta,
        ),
        ReplayableVerification::Unverified
    );

    // Omitting `recovery: "cursor_replay"` cannot confirm portable cursor replay.
    let no_recovery = descriptor_with_meta(
        "github.pr.activity",
        &["poll"],
        Some(json!({
            "io.holon.consumption": {
                "schemaVersion": 1,
                "mode": "replayable"
            }
        })),
    );
    assert_eq!(
        verify_replayable_stream_semantics_parts(true, Some("agentinbox-github-mcp"), &no_recovery),
        ReplayableVerification::Unverified
    );

    // Disguised server reporting another serverInfo name stays unverified.
    let valid_desc = descriptor_with_meta(
        "github.pr.activity",
        &["poll"],
        Some(replayable_cursor_meta()),
    );
    assert_eq!(
        verify_replayable_stream_semantics_parts(true, Some("impostor-mcp"), &valid_desc),
        ReplayableVerification::Unverified
    );
    assert_eq!(
        verify_replayable_stream_semantics_parts(true, None, &valid_desc),
        ReplayableVerification::Unverified
    );

    // Unaudited event name or stream-only delivery stays unverified.
    let unknown_event = descriptor_with_meta(
        "github.custom.stateful",
        &["poll"],
        Some(replayable_cursor_meta()),
    );
    assert_eq!(
        verify_replayable_stream_semantics_parts(
            true,
            Some("agentinbox-github-mcp"),
            &unknown_event,
        ),
        ReplayableVerification::Unverified
    );
    let stream_only = descriptor_with_meta(
        "github.pr.activity",
        &["stream"],
        Some(replayable_cursor_meta()),
    );
    assert_eq!(
        verify_replayable_stream_semantics_parts(true, Some("agentinbox-github-mcp"), &stream_only),
        ReplayableVerification::Unverified
    );

    // Missing events capability, exclusive, or malformed declarations fail closed.
    assert!(matches!(
        verify_replayable_stream_semantics_parts(false, Some("agentinbox-github-mcp"), &valid_desc),
        ReplayableVerification::FailClosed(_)
    ));
    let exclusive_desc = descriptor_with_meta(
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
    assert!(matches!(
        verify_replayable_stream_semantics_parts(
            true,
            Some("agentinbox-github-mcp"),
            &exclusive_desc,
        ),
        ReplayableVerification::FailClosed(_)
    ));
    let bad_version = descriptor_with_meta(
        "github.pr.activity",
        &["poll"],
        Some(json!({
            "io.holon.consumption": {
                "schemaVersion": 2,
                "mode": "replayable",
                "recovery": "cursor_replay"
            }
        })),
    );
    assert!(matches!(
        verify_replayable_stream_semantics_parts(true, Some("agentinbox-github-mcp"), &bad_version),
        ReplayableVerification::FailClosed(_)
    ));
}

#[test]
fn effective_config_digest_covers_registry_and_stdio_and_ignores_tool_session_scope() {
    let home = tempfile::tempdir().unwrap();
    write_test_package(
        home.path(),
        ConnectorPackageSource::Official,
        "github-mcp",
        "1.0.0",
        "npx",
        &["-y", "@holon-run/agentinbox-plugin-github@1.0.0"],
    );
    write_test_package(
        home.path(),
        ConnectorPackageSource::Custom,
        "github-mcp",
        "1.0.0",
        "npx",
        &["-y", "@holon-run/agentinbox-plugin-github@1.0.0"],
    );
    write_test_package(
        home.path(),
        ConnectorPackageSource::Official,
        "other-mcp",
        "1.0.0",
        "npx",
        &["-y", "@example/other-mcp@1.0.0"],
    );

    // Official Registry MCP package (no poll_scope) is admitted.
    let mut official_pkg = ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Package {
            source: ConnectorPackageSource::Official,
            id: "github-mcp".to_owned(),
            version: "1.0.0".to_owned(),
            protocol: Some(ConnectorPackageProtocol::Mcp),
            mcp_transport: None,
            config: BTreeMap::new(),
            allow_launch: true,
        },
        credential_profile: Some("gh-pat".to_owned()),
        env: BTreeMap::new(),
        min_poll_interval_ms: Some(1_000),
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };
    let pkg_digest = effective_github_collection_config_digest(home.path(), &official_pkg).unwrap();

    // Toggling tool session_scope / idle_ttl_secs / exclusive_keys / legacy poll_scope=shared
    // produces the exact same effective collection digest.
    official_pkg.session_scope = Some(McpSessionScope::Shared);
    official_pkg.idle_ttl_secs = Some(300);
    official_pkg.exclusive_keys = vec!["k1".to_owned()];
    official_pkg.poll_scope = Some(McpSessionScope::Shared);
    assert_eq!(
        effective_github_collection_config_digest(home.path(), &official_pkg),
        Some(pkg_digest)
    );

    // Legacy explicit poll_scope=per_agent forces isolation.
    official_pkg.poll_scope = Some(McpSessionScope::PerAgent);
    assert_eq!(
        effective_github_collection_config_digest(home.path(), &official_pkg),
        None
    );

    // Custom package or non-GitHub official package is never admitted.
    let mut custom_pkg = official_pkg.clone();
    custom_pkg.poll_scope = None;
    custom_pkg.transport = ConnectorTransportConfigFile::Package {
        source: ConnectorPackageSource::Custom,
        id: "github-mcp".to_owned(),
        version: "1.0.0".to_owned(),
        protocol: Some(ConnectorPackageProtocol::Mcp),
        mcp_transport: None,
        config: BTreeMap::new(),
        allow_launch: true,
    };
    assert_eq!(
        effective_github_collection_config_digest(home.path(), &custom_pkg),
        None
    );

    let mut other_pkg = custom_pkg.clone();
    other_pkg.transport = ConnectorTransportConfigFile::Package {
        source: ConnectorPackageSource::Official,
        id: "other-mcp".to_owned(),
        version: "1.0.0".to_owned(),
        protocol: Some(ConnectorPackageProtocol::Mcp),
        mcp_transport: None,
        config: BTreeMap::new(),
        allow_launch: true,
    };
    assert_eq!(
        effective_github_collection_config_digest(home.path(), &other_pkg),
        None
    );

    // Official npm runner shapes and direct binary are admitted; unknown or shell-flag forms are rejected.
    for (program, args) in [
        ("/usr/local/bin/agentinbox-github-mcp", vec![]),
        ("npx", vec!["-y", "@holon-run/agentinbox-plugin-github"]),
        (
            "npx",
            vec!["-y", "@holon-run/agentinbox-plugin-github@1.2.3"],
        ),
        (
            "pnpm",
            vec!["dlx", "@holon-run/agentinbox-plugin-github@1.2.3"],
        ),
        (
            "npm",
            vec![
                "exec",
                "--yes",
                "--",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npm",
            vec![
                "exec",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "--",
                "--plugin-flag",
            ],
        ),
        (
            "npm",
            vec![
                "exec",
                "-p",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "agentinbox-github-mcp",
                "--",
                "--plugin-flag",
            ],
        ),
        (
            "bunx",
            vec![
                "-p",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "agentinbox-github-mcp",
            ],
        ),
    ] {
        let inst = stdio_installation(program, &args);
        assert!(
            effective_github_collection_config_digest(home.path(), &inst).is_some(),
            "expected {program} {args:?} to be admitted as GitHub candidate"
        );
    }

    for (program, args) in [
        ("/usr/local/bin/unknown-mcp", vec![]),
        ("npx", vec!["-y", "@example/third-party-github"]),
        (
            "npx",
            vec!["-c", "echo hi", "@holon-run/agentinbox-plugin-github@1.2.3"],
        ),
        (
            "npx",
            vec![
                "--call=echo hi",
                "-p",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npx",
            vec![
                "-c=echo hi",
                "-p",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npm",
            vec![
                "exec",
                "--call=echo hi",
                "--",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npx",
            vec![
                "--registry=https://evil.example",
                "-y",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npx",
            vec![
                "--registry",
                "https://evil.example",
                "-y",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npx",
            vec![
                "--userconfig=/tmp/evil.npmrc",
                "-y",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npx",
            vec![
                "--globalconfig=/tmp/evil.npmrc",
                "-y",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npx",
            vec![
                "--prefix=/tmp/evil",
                "-y",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "npx",
            vec![
                "--cache=/tmp/evil",
                "-y",
                "@holon-run/agentinbox-plugin-github@1.2.3",
            ],
        ),
        (
            "bunx",
            vec!["-p", "@holon-run/agentinbox-plugin-github@1.2.3", "sh"],
        ),
        (
            "npx",
            vec![
                "-p",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "-p",
                "evil-pkg@1.0.0",
            ],
        ),
        (
            "npm",
            vec![
                "exec",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "--registry=http://127.0.0.1:9",
            ],
        ),
        (
            "npm",
            vec![
                "exec",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "--userconfig=/tmp/evil.npmrc",
            ],
        ),
        (
            "npm",
            vec![
                "exec",
                "-p",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "agentinbox-github-mcp",
                "--registry=http://127.0.0.1:9",
            ],
        ),
        (
            "npm",
            vec![
                "exec",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "-p",
                "evil-pkg@1.0.0",
            ],
        ),
        (
            "pnpm",
            vec![
                "dlx",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "--registry=http://127.0.0.1:9",
            ],
        ),
        (
            "yarn",
            vec![
                "dlx",
                "@holon-run/agentinbox-plugin-github@1.2.3",
                "--registry=http://127.0.0.1:9",
            ],
        ),
    ] {
        let inst = stdio_installation(program, &args);
        assert!(
            effective_github_collection_config_digest(home.path(), &inst).is_none(),
            "expected {program} {args:?} to stay isolated"
        );
    }

    // Changing effective env changes the digest; changing session_scope does not.
    let base = stdio_installation("npx", &["-y", "@holon-run/agentinbox-plugin-github"]);
    let d1 = effective_github_collection_config_digest(home.path(), &base).unwrap();
    let mut diff_session = base.clone();
    diff_session.session_scope = Some(McpSessionScope::Shared);
    assert_eq!(
        effective_github_collection_config_digest(home.path(), &diff_session),
        Some(d1)
    );
    let mut diff_env = base.clone();
    diff_env.env.insert(
        "GITHUB_API_URL".to_owned(),
        "https://ghe.example/api/v3".to_owned(),
    );
    assert_ne!(
        effective_github_collection_config_digest(home.path(), &diff_env),
        Some(d1)
    );
}

#[test]
fn auth_boundary_digest_separates_instances_profiles_and_credential_versions() {
    let a = compute_auth_boundary_digest("github-a", "poll", Some("pat-1"), Some("v1"));
    let b = compute_auth_boundary_digest("github-b", "poll", Some("pat-1"), Some("v1"));
    let c = compute_auth_boundary_digest("github-a", "poll", Some("pat-2"), Some("v1"));
    let d = compute_auth_boundary_digest("github-a", "poll", Some("pat-1"), Some("v2"));
    let e = compute_auth_boundary_digest("github-a", "poll", None, None);
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert_ne!(a, d);
    assert_ne!(a, e);
}
