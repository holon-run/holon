use std::{
    collections::VecDeque,
    future::Future,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
};

use anyhow::anyhow;
use axum::{
    extract::State,
    http::{header::AUTHORIZATION, HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use clap::{CommandFactory, Parser};
use holon_runtime::{
    client::{
        profile_auth::{
            check_remote_profile, fetch_remote_whoami, logout_remote_session, CheckState,
            LogoutStepState, ProfileCredentialInput, REQUIRED_REMOTE_CAPABILITIES,
        },
        session_store::{
            ProfileSessionStore, SessionLookupKey, SessionSecretBackend, SessionStoreError,
        },
        transport_security::{HostResolver, SystemHostResolver},
        TUI_REMOTE_NETWORK_POLICY,
    },
    config::{
        credential_store_path, load_credential_store_at, load_profiles_config_at,
        normalize_profile_origin, profiles_config_path, set_credential_profile_at, AppConfig,
        ControlAuthMode, CredentialKind, ProfilesConfigTransaction, SessionStoreBackendMode,
    },
    host::RuntimeHost,
    provider::StubProvider,
};
use serde_json::json;
use tokio::net::TcpListener;

use super::*;
use crate::cli::{
    Cli, Commands, ConfigCommands, ConfigCredentialCommands, ProfileCommands, SessionStoreArg,
};

struct StubInteraction {
    interactive: bool,
    hidden_inputs: VecDeque<String>,
    confirmations: VecDeque<bool>,
    warnings: Vec<String>,
    prompts: Vec<String>,
}

impl StubInteraction {
    fn non_interactive() -> Self {
        Self {
            interactive: false,
            hidden_inputs: VecDeque::new(),
            confirmations: VecDeque::new(),
            warnings: Vec::new(),
            prompts: Vec::new(),
        }
    }

    fn interactive(hidden: Vec<&str>, confirms: Vec<bool>) -> Self {
        Self {
            interactive: true,
            hidden_inputs: hidden.into_iter().map(ToString::to_string).collect(),
            confirmations: confirms.into_iter().collect(),
            warnings: Vec::new(),
            prompts: Vec::new(),
        }
    }
}

impl ProfileInteraction for StubInteraction {
    fn is_interactive(&self) -> bool {
        self.interactive
    }

    fn read_hidden_line(&mut self, prompt: &str) -> Result<String> {
        self.prompts.push(prompt.to_string());
        if !self.interactive {
            bail!("pairing requires an interactive terminal");
        }
        self.hidden_inputs
            .pop_front()
            .ok_or_else(|| anyhow!("no stub hidden input"))
    }

    fn confirm(&mut self, prompt: &str) -> Result<bool> {
        self.prompts.push(prompt.to_string());
        if !self.interactive {
            return Ok(false);
        }
        Ok(self.confirmations.pop_front().unwrap_or(false))
    }

    fn warn(&mut self, message: &str) {
        self.warnings.push(message.to_string());
    }
}

struct MockDnsResolver {
    answers: Mutex<VecDeque<Result<Vec<SocketAddr>>>>,
}

impl MockDnsResolver {
    fn new(runs: Vec<Vec<IpAddr>>, port: u16) -> Self {
        let answers = runs
            .into_iter()
            .map(|ips| {
                Ok(ips
                    .into_iter()
                    .map(|ip| SocketAddr::new(ip, port))
                    .collect())
            })
            .collect();
        Self {
            answers: Mutex::new(answers),
        }
    }
}

impl HostResolver for MockDnsResolver {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>>> + Send + 'a>> {
        let next = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(anyhow!("mock DNS exhausted")));
        Box::pin(async move { next })
    }
}

struct FailingSaveBackend;

impl SessionSecretBackend for FailingSaveBackend {
    fn backend_name(&self) -> &'static str {
        "failing-save"
    }

    fn check_available(&self) -> Result<()> {
        Ok(())
    }

    fn load_raw(&self, _storage_key: &str) -> Result<Option<String>> {
        Ok(None)
    }

    fn save_raw(&self, _storage_key: &str, _payload: &str) -> Result<()> {
        Err(SessionStoreError::BackendFailure("simulated disk/keychain write error".into()).into())
    }

    fn delete_raw(&self, _storage_key: &str) -> Result<bool> {
        Ok(false)
    }
}

fn test_app_config(home_dir: &Path) -> AppConfig {
    let config_path = home_dir.join("config.json");
    if !config_path.exists() {
        std::fs::write(&config_path, r#"{"model":{"default":"openai/gpt-5.4"}}"#).unwrap();
    }
    let mut cfg = AppConfig::load_with_home(Some(home_dir.to_path_buf())).unwrap();
    cfg.home_dir = home_dir.to_path_buf();
    cfg.socket_path = home_dir.join("run").join("holon.sock");
    cfg.http_addr = "127.0.0.1:1".to_string();
    cfg
}

#[test]
fn root_profile_parsing_preserves_credential_positionals_and_enforces_conflicts() {
    // 1. Root `--profile` before subcommand parses cleanly.
    let cli = Cli::try_parse_from(["holon", "--profile", "lab", "whoami"]).unwrap();
    assert_eq!(cli.profile.as_deref(), Some("lab"));
    assert!(matches!(cli.command, Commands::Whoami));
    validate_cli_profile_matrix(cli.profile.as_deref(), &cli.command).unwrap();

    let cli = Cli::try_parse_from(["holon", "--profile", "lab", "logout"]).unwrap();
    assert_eq!(cli.profile.as_deref(), Some("lab"));
    assert!(matches!(cli.command, Commands::Logout));
    validate_cli_profile_matrix(cli.profile.as_deref(), &cli.command).unwrap();

    let cli = Cli::try_parse_from(["holon", "--profile", "lab", "tui"]).unwrap();
    assert_eq!(cli.profile.as_deref(), Some("lab"));
    validate_cli_profile_matrix(cli.profile.as_deref(), &cli.command).unwrap();

    let cli = Cli::try_parse_from(["holon", "--profile", "local", "tui"]).unwrap();
    assert_eq!(cli.profile.as_deref(), Some("local"));
    validate_cli_profile_matrix(cli.profile.as_deref(), &cli.command).unwrap();

    // 2. Duplicate `--profile` or `--profile` after subcommand is rejected by clap.
    assert!(Cli::try_parse_from(["holon", "--profile", "a", "--profile", "b", "whoami"]).is_err());
    assert!(Cli::try_parse_from(["holon", "tui", "--profile", "lab"]).is_err());
    assert!(Cli::try_parse_from(["holon", "whoami", "--profile", "lab"]).is_err());

    // 3. Existing credential positional `profile` arguments are NEVER captured by root `--profile`.
    let set_cli = Cli::try_parse_from([
        "holon",
        "config",
        "credentials",
        "set",
        "server-token",
        "--kind",
        "bearer_token",
        "--stdin",
    ])
    .unwrap();
    assert_eq!(set_cli.profile, None);
    assert!(matches!(
        set_cli.command,
        Commands::Config {
            command: ConfigCommands::Credentials {
                command: ConfigCredentialCommands::Set { ref profile, .. },
                ..
            }
        } if profile == "server-token"
    ));

    let rm_cli =
        Cli::try_parse_from(["holon", "config", "credentials", "remove", "server-token"]).unwrap();
    assert_eq!(rm_cli.profile, None);
    assert!(matches!(
        rm_cli.command,
        Commands::Config {
            command: ConfigCommands::Credentials {
                command: ConfigCredentialCommands::Remove { ref profile },
                ..
            }
        } if profile == "server-token"
    ));

    // 4. TUI conflict matrix (checked BEFORE reading secret files or networking!).
    for conflicting in [
        vec![
            "holon",
            "--profile",
            "local",
            "tui",
            "--connect",
            "http://127.0.0.1:7878",
            "--token",
            "t",
        ],
        vec![
            "holon",
            "--profile",
            "local",
            "tui",
            "--token-file",
            "/nonexistent",
        ],
        vec![
            "holon",
            "--profile",
            "local",
            "tui",
            "--token-profile",
            "missing",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "tui",
            "--connect",
            "http://127.0.0.1:7878",
            "--token",
            "t",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "tui",
            "--token-file",
            "/nonexistent",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "tui",
            "--token-profile",
            "missing",
        ],
        vec!["holon", "tui", "--connect", "http://127.0.0.1:7878"],
        vec![
            "holon",
            "tui",
            "--connect",
            "http://127.0.0.1:7878",
            "--token",
            "a",
            "--token-file",
            "/nonexistent",
        ],
        vec![
            "holon",
            "tui",
            "--connect",
            "http://127.0.0.1:7878",
            "--token-file",
            "/nonexistent",
            "--token-profile",
            "missing",
        ],
        vec!["holon", "tui", "--token-file", "/nonexistent"],
        vec!["holon", "--profile", "lab", "profile", "list"],
        vec!["holon", "--profile", "local", "profile", "list"],
        vec!["holon", "--profile", "lab", "serve"],
        vec!["holon", "--profile", "lab", "daemon", "start"],
        vec![
            "holon",
            "--profile",
            "lab",
            "events",
            "tail",
            "--agent",
            "a",
            "--offline",
        ],
    ] {
        let parsed = Cli::try_parse_from(&conflicting).unwrap();
        assert!(
            validate_cli_profile_matrix_with_caller(
                parsed.profile.as_deref(),
                &parsed.command,
                None,
            )
            .is_err(),
            "expected conflict rejection for {conflicting:?}"
        );
    }

    // 5. Legacy direct TUI with a single credential option remains valid, and adapted remote commands pass.
    for valid_legacy in [
        vec![
            "holon",
            "tui",
            "--connect",
            "http://127.0.0.1:7878",
            "--token",
            "t",
        ],
        vec![
            "holon",
            "tui",
            "--connect",
            "http://127.0.0.1:7878",
            "--token-file",
            "/tmp/tok",
        ],
        vec![
            "holon",
            "tui",
            "--connect",
            "http://127.0.0.1:7878",
            "--token-profile",
            "p",
        ],
        vec!["holon", "--profile", "local", "agent", "list"],
        vec!["holon", "--profile", "lab", "agent", "list"],
        vec!["holon", "--profile", "lab", "daemon", "status"],
    ] {
        let parsed = Cli::try_parse_from(&valid_legacy).unwrap();
        validate_cli_profile_matrix_with_caller(parsed.profile.as_deref(), &parsed.command, None)
            .unwrap();
    }

    // 6. Help text documents profiles, legacy direct connect, and shared session permissions.
    let root_help = Cli::command().render_long_help().to_string();
    assert!(root_help.contains("--profile"));
    assert!(root_help.contains("profiles.toml"));
    assert!(root_help.contains("HOLON_SESSION_STORE"));

    let mut cmd = Cli::command();
    let profile_help = cmd
        .find_subcommand_mut("profile")
        .unwrap()
        .render_long_help()
        .to_string();
    assert!(profile_help.contains("Shared session permissions"));
    assert!(profile_help.contains("pair"));

    let tui_help = cmd
        .find_subcommand_mut("tui")
        .unwrap()
        .render_long_help()
        .to_string();
    assert!(tui_help.contains("--connect"));
    assert!(tui_help.contains("--profile"));
}

#[tokio::test]
async fn lan_http_confirmation_rejects_declined_and_noninteractive_and_invalidates_on_url_change() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_app_config(dir.path());
    let resolver = SystemHostResolver;

    // Private IP non-interactive -> refused.
    let mut non_interactive = StubInteraction::non_interactive();
    let err = handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Add {
            name: "lan-ip".into(),
            url: "http://192.168.1.10:7878".into(),
            credential: None,
        },
        &mut non_interactive,
        &resolver,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("confirmation"));
    assert!(!non_interactive.warnings.is_empty());
    assert!(load_profiles_config_at(&profiles_config_path(dir.path()))
        .unwrap()
        .profiles
        .is_empty());

    // Private IP interactive declined -> refused.
    let mut declined = StubInteraction::interactive(vec![], vec![false]);
    assert!(handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Add {
            name: "lan-ip".into(),
            url: "http://192.168.1.10:7878".into(),
            credential: None,
        },
        &mut declined,
        &resolver,
        None,
    )
    .await
    .is_err());

    // Private hostname interactive confirmed -> saved with confirmation bound to exact URL.
    let private_dns = MockDnsResolver::new(vec![vec!["192.168.1.20".parse().unwrap()]], 7878);
    let mut accepted = StubInteraction::interactive(vec![], vec![true]);
    handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Add {
            name: "lan-host".into(),
            url: "http://lab.internal:7878".into(),
            credential: None,
        },
        &mut accepted,
        &private_dns,
        None,
    )
    .await
    .unwrap();
    assert!(accepted.warnings[0].contains("http://lab.internal:7878"));
    assert!(accepted.warnings[0].contains("eavesdropped"));

    let saved = load_profiles_config_at(&profiles_config_path(dir.path())).unwrap();
    let entry = saved.profiles.get("lan-host").unwrap();
    assert!(entry.is_lan_http_confirmed_for_current_url());

    // Changing URL in profiles.toml invalidates prior confirmation.
    let tx = ProfilesConfigTransaction::begin(&profiles_config_path(dir.path())).unwrap();
    let mut updated = tx.load().unwrap();
    updated.profiles.get_mut("lan-host").unwrap().url = "http://192.168.1.99:7878".into();
    tx.save(&updated).unwrap();
    drop(tx);

    let reloaded = load_profiles_config_at(&profiles_config_path(dir.path())).unwrap();
    assert!(!reloaded
        .profiles
        .get("lan-host")
        .unwrap()
        .is_lan_http_confirmed_for_current_url());

    // Mixed public+private DNS and pure public IP are rejected even before prompting.
    let mixed_dns = MockDnsResolver::new(
        vec![vec![
            "192.168.1.20".parse().unwrap(),
            "93.184.216.34".parse().unwrap(),
        ]],
        7878,
    );
    let mut yes_io = StubInteraction::interactive(vec![], vec![true]);
    assert!(handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Add {
            name: "mixed".into(),
            url: "http://mixed.internal:7878".into(),
            credential: None,
        },
        &mut yes_io,
        &mixed_dns,
        None,
    )
    .await
    .is_err());
    assert!(yes_io.prompts.is_empty());

    assert!(handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Add {
            name: "public".into(),
            url: "http://93.184.216.34:7878".into(),
            credential: None,
        },
        &mut yes_io,
        &resolver,
        None,
    )
    .await
    .is_err());
}

#[tokio::test]
async fn management_commands_offline_preserve_shared_credentials_and_forbid_local_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_app_config(dir.path());
    let resolver = SystemHostResolver;
    let store = ProfileSessionStore::open(dir.path(), SessionStoreBackendMode::File);

    // Create a shared credential in credentials.json.
    let cred_path = credential_store_path(dir.path());
    set_credential_profile_at(
        &cred_path,
        "shared-tok",
        CredentialKind::BearerToken,
        "super-secret-static-token".into(),
    )
    .unwrap();

    let mut io = StubInteraction::non_interactive();
    // Built-in `local` cannot be added or removed.
    assert!(handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Add {
            name: "local".into(),
            url: "http://127.0.0.1:7878".into(),
            credential: None,
        },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .is_err());
    assert!(handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Remove {
            name: "local".into(),
        },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .is_err());

    // Add remote profile with credential reference.
    handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Add {
            name: "srv".into(),
            url: "https://server.example.com".into(),
            credential: Some("shared-tok".into()),
        },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();

    // Duplicate name fails.
    assert!(handle_profile_command_with(
        &cfg,
        false,
        ProfileCommands::Add {
            name: "srv".into(),
            url: "https://other.example.com".into(),
            credential: None,
        },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .is_err());

    // profiles.toml must contain NO secrets.
    let raw_toml = std::fs::read_to_string(profiles_config_path(dir.path())).unwrap();
    assert!(!raw_toml.contains("super-secret-static-token"));

    // Offline list/show succeed even though server.example.com is unreachable.
    handle_profile_command_with(
        &cfg,
        true,
        ProfileCommands::List,
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    handle_profile_command_with(
        &cfg,
        true,
        ProfileCommands::Show { name: "srv".into() },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();

    // Token-mode logout must NOT modify or remove shared static token.
    handle_logout_command_with(
        &cfg,
        Some("srv"),
        true,
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    assert!(load_credential_store_at(&cred_path)
        .unwrap()
        .unbound_profile("shared-tok")
        .unwrap()
        .is_some());

    // Removing profile clears any session but preserves shared credential in credentials.json.
    handle_profile_command_with(
        &cfg,
        true,
        ProfileCommands::Remove { name: "srv".into() },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    assert!(load_credential_store_at(&cred_path)
        .unwrap()
        .unbound_profile("shared-tok")
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn real_runtime_host_end_to_end_pairing_whoami_dual_profiles_replay_and_logout() {
    // Boot a real RuntimeHost HTTP server in local mode with required static control token.
    let server_home = tempfile::tempdir().unwrap();
    std::fs::write(
        server_home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut server_cfg = AppConfig::load_with_home(Some(server_home.path().to_path_buf())).unwrap();
    server_cfg.control_token = Some("node-static-control-secret".to_string());
    server_cfg.control_auth_mode = ControlAuthMode::Required;
    let host =
        RuntimeHost::new_with_provider(server_cfg, Arc::new(StubProvider::new("done"))).unwrap();
    let runtime_service =
        holon_runtime::daemon::RuntimeServiceHandle::new(host.config().as_ref()).unwrap();
    let app_state =
        crate::http::AppState::for_tcp_with_runtime_service(host.clone(), Some(runtime_service));
    let router = crate::http::router(app_state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base_url = format!("http://{addr}");

    // Client home directory with explicit restricted file store.
    let client_home = tempfile::tempdir().unwrap();
    let client_cfg = test_app_config(client_home.path());
    let store = ProfileSessionStore::open(client_home.path(), SessionStoreBackendMode::File);
    let resolver = SystemHostResolver;

    // Issue two one-time pairing tickets from the real server using the control token.
    let http = reqwest::Client::new();
    let issue_ticket = |client: &reqwest::Client, url: &str| {
        let client = client.clone();
        let url = format!("{url}/api/auth/pairing/issue");
        async move {
            let resp = client
                .post(url)
                .bearer_auth("node-static-control-secret")
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let json: serde_json::Value = resp.json().await.unwrap();
            json["ticket"].as_str().unwrap().to_string()
        }
    };
    let ticket1 = issue_ticket(&http, &base_url).await;
    let ticket2 = issue_ticket(&http, &base_url).await;
    let ticket3 = issue_ticket(&http, &base_url).await;

    // 1. Storage failure during pairing leaves NO half-baked profile in profiles.toml.
    let failing_store = ProfileSessionStore::with_backend(
        client_home.path(),
        SessionStoreBackendMode::System,
        Arc::new(FailingSaveBackend),
    );
    let mut io = StubInteraction::interactive(
        vec![&format!("{base_url}/login#pair={ticket3}")],
        vec![true],
    );
    let storage_err = handle_profile_command_with(
        &client_cfg,
        false,
        ProfileCommands::Pair {
            name: "broken".into(),
            session_store: None,
        },
        &mut io,
        &resolver,
        Some(failing_store),
    )
    .await
    .unwrap_err();
    assert!(!storage_err.to_string().contains(&ticket3));
    assert!(
        !load_profiles_config_at(&profiles_config_path(client_home.path()))
            .unwrap()
            .profiles
            .contains_key("broken")
    );

    // 2. Pair profile `lab1` via hidden input.
    let mut io1 = StubInteraction::interactive(
        vec![&format!("{base_url}/login#pair={ticket1}")],
        vec![true],
    );
    handle_profile_command_with(
        &client_cfg,
        false,
        ProfileCommands::Pair {
            name: "lab1".into(),
            session_store: Some(SessionStoreArg::File),
        },
        &mut io1,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();

    // 3. Replaying ticket1 for another profile MUST fail and leave no profile behind.
    let mut replay_io = StubInteraction::interactive(
        vec![&format!("{base_url}/login#pair={ticket1}")],
        vec![true],
    );
    let replay_err = handle_profile_command_with(
        &client_cfg,
        false,
        ProfileCommands::Pair {
            name: "replay".into(),
            session_store: Some(SessionStoreArg::File),
        },
        &mut replay_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap_err();
    assert!(!replay_err.to_string().contains(&ticket1));
    assert!(
        !load_profiles_config_at(&profiles_config_path(client_home.path()))
            .unwrap()
            .profiles
            .contains_key("replay")
    );

    // 4. Pair second profile `lab2` on the EXACT same node (dual-profile isolation).
    let mut io2 = StubInteraction::interactive(
        vec![&format!("{base_url}/login#pair={ticket2}")],
        vec![true],
    );
    handle_profile_command_with(
        &client_cfg,
        false,
        ProfileCommands::Pair {
            name: "lab2".into(),
            session_store: Some(SessionStoreArg::File),
        },
        &mut io2,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();

    // 5. Verify profiles.toml has ZERO secrets.
    let profiles_toml = std::fs::read_to_string(profiles_config_path(client_home.path())).unwrap();
    assert!(!profiles_toml.contains(&ticket1));
    assert!(!profiles_toml.contains(&ticket2));
    assert!(!profiles_toml.contains("node-static-control-secret"));

    // 6. Both `lab1` and `lab2` pass `profile check` and `whoami` (cross-process session reuse).
    let mut check_io = StubInteraction::non_interactive();
    assert!(handle_profile_command_with(
        &client_cfg,
        true,
        ProfileCommands::Check {
            name: "lab1".into()
        },
        &mut check_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap());
    assert!(handle_profile_command_with(
        &client_cfg,
        true,
        ProfileCommands::Check {
            name: "lab2".into()
        },
        &mut check_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap());

    let origin = normalize_profile_origin(&base_url).unwrap();
    let doc = load_profiles_config_at(&profiles_config_path(client_home.path())).unwrap();
    let lab1_session = store
        .load_matching(&SessionLookupKey {
            profile: "lab1".into(),
            origin: origin.canonical.clone(),
            profile_instance_id: doc.profiles["lab1"].instance_id.clone(),
        })
        .unwrap()
        .unwrap();
    let whoami1 = fetch_remote_whoami(
        "lab1",
        &origin,
        false,
        &ProfileCredentialInput::Session(lab1_session),
        &resolver,
        TUI_REMOTE_NETWORK_POLICY,
        Some("agent_caller_trace"),
    )
    .await
    .unwrap();
    assert_eq!(whoami1.user_id, "control");
    assert_eq!(
        whoami1.caller_agent_id.as_deref(),
        Some("agent_caller_trace")
    );

    // 7. Logout `lab1`: remote revoke succeeds, local cleared, `lab1` fails check, `lab2` still passes!
    let logout_report = logout_remote_session(
        "lab1",
        &origin,
        &doc.profiles["lab1"].instance_id,
        false,
        &store,
        &resolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert_eq!(logout_report.remote_revoke.status, LogoutStepState::Ok);
    assert_eq!(logout_report.local_clear.status, LogoutStepState::Ok);

    assert!(!handle_profile_command_with(
        &client_cfg,
        true,
        ProfileCommands::Check {
            name: "lab1".into()
        },
        &mut check_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap());
    assert!(handle_profile_command_with(
        &client_cfg,
        true,
        ProfileCommands::Check {
            name: "lab2".into()
        },
        &mut check_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap());

    // 8. Token-mode profile `tok` queries real server identity via `whoami` and `logout` keeps token.
    let cred_path = credential_store_path(client_home.path());
    set_credential_profile_at(
        &cred_path,
        "node-tok",
        CredentialKind::BearerToken,
        "node-static-control-secret".into(),
    )
    .unwrap();
    handle_profile_command_with(
        &client_cfg,
        false,
        ProfileCommands::Add {
            name: "tok".into(),
            url: base_url.clone(),
            credential: Some("node-tok".into()),
        },
        &mut check_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    handle_whoami_command_with(
        &client_cfg,
        Some("tok"),
        true,
        &mut check_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    handle_logout_command_with(
        &client_cfg,
        Some("tok"),
        true,
        &mut check_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    assert!(load_credential_store_at(&cred_path)
        .unwrap()
        .unbound_profile("node-tok")
        .unwrap()
        .is_some());

    // 9. Missing credential profile fails check cleanly without leaking secret or passing.
    handle_profile_command_with(
        &client_cfg,
        false,
        ProfileCommands::Add {
            name: "missing-cred".into(),
            url: base_url.clone(),
            credential: Some("does-not-exist".into()),
        },
        &mut check_io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    let missing_report = check_remote_profile(
        "missing-cred",
        &origin,
        false,
        &resolve_profile_credential_input(
            client_home.path(),
            "missing-cred",
            &load_profiles_config_at(&profiles_config_path(client_home.path()))
                .unwrap()
                .profiles["missing-cred"],
            &store,
        ),
        &resolver,
        TUI_REMOTE_NETWORK_POLICY,
        None,
    )
    .await
    .unwrap();
    assert!(!missing_report.ok);
    assert_eq!(missing_report.auth.status, CheckState::Failed);

    server_task.abort();
}

#[tokio::test]
async fn dns_drift_to_public_blocks_second_request_without_sending_credentials() {
    #[derive(Default)]
    struct Hits(Mutex<Vec<Option<String>>>);

    let hits = Arc::new(Hits::default());
    let app = Router::new()
        .route(
            "/api/handshake",
            get(
                |State(h): State<Arc<Hits>>, headers: HeaderMap| async move {
                    h.0.lock().unwrap().push(
                        headers
                            .get(AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(ToOwned::to_owned),
                    );
                    Json(json!({
                        "ok": true,
                        "protocol": { "name": "holon-control", "version": 1 },
                        "auth": { "mode": "bearer", "required": true },
                        "capabilities": REQUIRED_REMOTE_CAPABILITIES,
                    }))
                },
            ),
        )
        .with_state(hits.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // First resolve -> loopback (allowed); second resolve -> drifted to public IP (must reject!).
    let drifting_resolver = Arc::new(MockDnsResolver::new(
        vec![vec![addr.ip()], vec!["93.184.216.34".parse().unwrap()]],
        addr.port(),
    ));
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_app_config(dir.path());
    let origin = normalize_profile_origin(&format!("http://lab.internal:{}", addr.port())).unwrap();
    let client = LocalClient::remote_profile(
        ConnectionConfig::from(&cfg),
        RemoteProfileClientConfig::with_default_network(
            "lab".into(),
            origin,
            true,
            RemoteProfileAuthConfig::StaticToken("drift-secret".into()),
            drifting_resolver,
        ),
    )
    .unwrap();

    // First call succeeds.
    client.handshake().await.unwrap();
    assert_eq!(hits.0.lock().unwrap().len(), 1);

    // Second call detects DNS drift to public IP and refuses BEFORE connecting or sending credentials.
    let err = client.handshake().await.unwrap_err();
    assert!(err.to_string().contains("public address"));
    assert_eq!(hits.0.lock().unwrap().len(), 1);

    server.abort();
}

#[tokio::test]
async fn local_profile_check_does_not_start_daemon_and_unknown_profile_errors_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_app_config(dir.path());
    let resolver = SystemHostResolver;
    let mut io = StubInteraction::non_interactive();

    // Unreachable local daemon returns `ok = false` without starting any daemon or creating a socket.
    let ok = handle_profile_command_with(
        &cfg,
        true,
        ProfileCommands::Check {
            name: "local".into(),
        },
        &mut io,
        &resolver,
        None,
    )
    .await
    .unwrap();
    assert!(!ok);
    assert!(!cfg.socket_path.exists());

    // Unknown profile fails cleanly across show, check, remove, whoami, and logout.
    for cmd in [
        ProfileCommands::Show {
            name: "ghost".into(),
        },
        ProfileCommands::Check {
            name: "ghost".into(),
        },
        ProfileCommands::Remove {
            name: "ghost".into(),
        },
    ] {
        let err = handle_profile_command_with(&cfg, false, cmd, &mut io, &resolver, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not found"));
    }
    assert!(
        handle_whoami_command_with(&cfg, Some("ghost"), false, &mut io, &resolver, None)
            .await
            .is_err()
    );
    assert!(
        handle_logout_command_with(&cfg, Some("ghost"), false, &mut io, &resolver, None)
            .await
            .is_err()
    );
}

#[test]
fn login_help_includes_examples_and_shared_session_permissions() {
    let mut cmd = Cli::command();
    let login = cmd
        .find_subcommand_mut("login")
        .expect("login subcommand should exist");
    let help = login.render_long_help().to_string();
    assert!(help.contains("login --device"));
    assert!(help.contains("Shared session permissions"));
    assert!(help.contains("--session-store"));
    assert!(help.contains("logout"));
}

#[derive(Clone)]
struct MockOidcNodeState {
    mode: String,
    native_oidc_loopback: Option<bool>,
    device_login: Option<bool>,
    expose_auth_method: bool,
    device_start_calls: Arc<Mutex<usize>>,
    device_cancel_calls: Arc<Mutex<usize>>,
    device_poll_sequence: Arc<Mutex<VecDeque<(StatusCode, serde_json::Value)>>>,
    fail_device_cancel: bool,
    override_verification_uri: Option<String>,
    issued_sessions: Arc<Mutex<std::collections::HashMap<String, (String, String)>>>,
    pending_cli_tickets: Arc<Mutex<std::collections::HashMap<String, (u16, String, String)>>>,
}

impl MockOidcNodeState {
    fn oidc_both() -> Self {
        Self {
            mode: "oidc".to_string(),
            native_oidc_loopback: Some(true),
            device_login: Some(true),
            expose_auth_method: true,
            device_start_calls: Arc::new(Mutex::new(0)),
            device_cancel_calls: Arc::new(Mutex::new(0)),
            device_poll_sequence: Arc::new(Mutex::new(VecDeque::new())),
            fail_device_cancel: false,
            override_verification_uri: None,
            issued_sessions: Arc::new(Mutex::new(std::collections::HashMap::new())),
            pending_cli_tickets: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }
}

async fn start_mock_oidc_node(state: MockOidcNodeState) -> (String, tokio::task::JoinHandle<()>) {
    use axum::routing::post;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let origin_for_router = origin.clone();

    let app = Router::new()
        .route(
            "/api/auth/method",
            get(|State((s, _)): State<(MockOidcNodeState, String)>| async move {
                if !s.expose_auth_method {
                    return (StatusCode::NOT_FOUND, Json(json!({"error": "not found"})));
                }
                let mut map = serde_json::Map::new();
                map.insert("mode".into(), json!(s.mode));
                if let Some(v) = s.native_oidc_loopback {
                    map.insert("native_oidc_loopback".into(), json!(v));
                }
                if let Some(v) = s.device_login {
                    map.insert("device_login".into(), json!(v));
                }
                (StatusCode::OK, Json(serde_json::Value::Object(map)))
            }),
        )
        .route(
            "/api/auth/session/exchange/native",
            post(
                |State((s, _)): State<(MockOidcNodeState, String)>,
                 Json(body): Json<serde_json::Value>| async move {
                    let ticket = body["credential"].as_str().unwrap_or("");
                    let verifier = body["native_verifier"].as_str().unwrap_or("");
                    let client = body["client"].as_str().unwrap_or("");
                    let port = body["callback_port"].as_u64().unwrap_or(0) as u16;
                    if client != "cli" || port == 0 || verifier.is_empty() {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": "missing cli exchange fields"})),
                        );
                    }
                    let expected = s.pending_cli_tickets.lock().unwrap().remove(ticket);
                    let Some((expected_port, expected_challenge, user_id)) = expected else {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "invalid or expired ticket"})),
                        );
                    };
                    let actual_challenge =
                        holon_runtime::client::oidc_login::pkce_s256_challenge(verifier);
                    if expected_port != port || expected_challenge != actual_challenge {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "callback port or PKCE verifier mismatch"})),
                        );
                    }
                    let cred = format!("holon-cli-sess-{user_id}-{port}");
                    s.issued_sessions
                        .lock()
                        .unwrap()
                        .insert(cred.clone(), (user_id.clone(), "oidc_native_cli".into()));
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "credential": cred,
                            "user_id": user_id,
                            "expires_at": "2030-01-01T00:00:00Z",
                        })),
                    )
                },
            ),
        )
        .route(
            "/api/auth/device/start",
            post(
                |State((s, origin)): State<(MockOidcNodeState, String)>| async move {
                    *s.device_start_calls.lock().unwrap() += 1;
                    let uri = s
                        .override_verification_uri
                        .clone()
                        .unwrap_or_else(|| format!("{origin}/device"));
                    (
                        StatusCode::OK,
                        Json(json!({
                            "verification_uri": uri,
                            "user_code": "WXYZ-2345",
                            "device_code": "d".repeat(64),
                            "expires_in": 120,
                            "interval": 1,
                        })),
                    )
                },
            ),
        )
        .route(
            "/api/auth/device/poll",
            post(
                |State((s, _)): State<(MockOidcNodeState, String)>,
                 Json(body): Json<serde_json::Value>| async move {
                    assert_eq!(body["device_code"].as_str(), Some("d".repeat(64).as_str()));
                    if let Some((status, payload)) = s.device_poll_sequence.lock().unwrap().pop_front() {
                        if status == StatusCode::OK && payload["ok"] == true {
                            if let (Some(cred), Some(uid)) = (
                                payload["credential"].as_str(),
                                payload["user_id"].as_str(),
                            ) {
                                s.issued_sessions
                                    .lock()
                                    .unwrap()
                                    .insert(cred.to_string(), (uid.to_string(), "oidc_device".into()));
                            }
                        }
                        return (status, Json(payload));
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"ok": false, "status": "pending", "interval": 1})),
                    )
                },
            ),
        )
        .route(
            "/api/auth/device/cancel",
            post(|State((s, _)): State<(MockOidcNodeState, String)>| async move {
                *s.device_cancel_calls.lock().unwrap() += 1;
                if s.fail_device_cancel {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": "server unavailable"})),
                    );
                }
                (StatusCode::OK, Json(json!({"ok": true, "cancelled": true})))
            }),
        )
        .route(
            "/api/handshake",
            get(|State((s, _)): State<(MockOidcNodeState, String)>, headers: HeaderMap| async move {
                let token = headers
                    .get(AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "));
                if token.is_some_and(|t| s.issued_sessions.lock().unwrap().contains_key(t)) {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "protocol": {"name": "holon-control", "version": 1},
                            "auth": {"mode": "oidc", "required": true},
                            "capabilities": REQUIRED_REMOTE_CAPABILITIES,
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"ok": false, "code": "auth_required", "message": "unauthorized"})),
                    )
                }
            }),
        )
        .route(
            "/api/auth/session/me",
            get(|State((s, _)): State<(MockOidcNodeState, String)>, headers: HeaderMap| async move {
                let token = headers
                    .get(AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "));
                if let Some((user_id, auth_method)) =
                    token.and_then(|t| s.issued_sessions.lock().unwrap().get(t).cloned())
                {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "user_id": user_id,
                            "display_name": "OIDC Test User",
                            "auth_method": auth_method,
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"ok": false, "code": "auth_required", "message": "unauthorized"})),
                    )
                }
            }),
        )
        .route(
            "/api/auth/session/logout",
            post(|State((s, _)): State<(MockOidcNodeState, String)>, headers: HeaderMap| async move {
                let token = headers
                    .get(AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "));
                if let Some(t) = token {
                    s.issued_sessions.lock().unwrap().remove(t);
                }
                StatusCode::NO_CONTENT
            }),
        )
        .with_state((state, origin_for_router));

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (origin, handle)
}

#[tokio::test]
async fn cli_native_loopback_login_and_device_login_end_to_end_and_capability_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_app_config(dir.path());
    let resolver = SystemHostResolver;
    let mut io = StubInteraction::non_interactive();
    let store = ProfileSessionStore::open(dir.path().to_path_buf(), SessionStoreBackendMode::File);

    let mock_state = MockOidcNodeState::oidc_both();
    let (origin, server) = start_mock_oidc_node(mock_state.clone()).await;

    // Add two profiles on the same node to verify isolation.
    for name in ["cloud", "cloud-b"] {
        handle_profile_command_with(
            &cfg,
            true,
            ProfileCommands::Add {
                name: name.into(),
                url: origin.clone(),
                credential: None,
            },
            &mut io,
            &resolver,
            Some(store.clone()),
        )
        .await
        .unwrap();
    }

    // 1. Default loopback login succeeds, rejects a bogus Host callback before accepting the real one,
    //    releases the loopback port on completion, and writes no secret to LoginReport.
    let pending_tickets = mock_state.pending_cli_tickets.clone();
    let bound_port = Arc::new(Mutex::new(0u16));
    let bound_port_hook = bound_port.clone();
    let report = handle_login_command_with(
        &cfg,
        Some("cloud"),
        false,
        Some(SessionStoreArg::File),
        &mut io,
        &resolver,
        Some(store.clone()),
        Duration::from_secs(10),
        None,
        std::future::pending::<()>(),
        move |start_url| {
            let parsed = url::Url::parse(start_url).unwrap();
            let params: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
            assert_eq!(params.get("client").map(String::as_str), Some("cli"));
            assert_eq!(params.get("code_challenge_method").map(String::as_str), Some("S256"));
            let port: u16 = params["callback_port"].parse().unwrap();
            *bound_port_hook.lock().unwrap() = port;
            let state_val = params["state"].clone();
            let challenge = params["code_challenge"].clone();
            let ticket = "cli-loopback-ticket-secret-12345".to_string();
            pending_tickets
                .lock()
                .unwrap()
                .insert(ticket.clone(), (port, challenge, "oidc-alice".into()));

            // Drive browser callback asynchronously: first send wrong-Host + wrong-state, then real callback.
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                // Forged Host header must be rejected with 400 and not terminate login.
                if let Ok(mut bad_stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
                    let req = format!(
                        "GET /oidc/callback?state={state_val}&ticket=forged&code_challenge_method=S256 HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"
                    );
                    let _ = bad_stream.write_all(req.as_bytes()).await;
                    let mut resp = vec![0u8; 256];
                    let n = bad_stream.read(&mut resp).await.unwrap_or(0);
                    assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 400"));
                }
                // Valid loopback callback completes login.
                let mut ok_stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                let req = format!(
                    "GET /oidc/callback?state={state_val}&ticket={ticket}&code_challenge_method=S256 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
                );
                ok_stream.write_all(req.as_bytes()).await.unwrap();
                let mut resp = vec![0u8; 256];
                let n = ok_stream.read(&mut resp).await.unwrap();
                assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 200"));
            });
            Ok(())
        },
        |_| panic!("loopback login must not invoke device prompt"),
    )
    .await
    .unwrap();
    assert_eq!(report.method, "native_oidc_loopback");
    assert_eq!(report.user_id, "oidc-alice");
    let report_json = serde_json::to_string(&report).unwrap();
    assert!(!report_json.contains("holon-cli-sess"));
    assert!(!report_json.contains("cli-loopback-ticket"));

    // Listener must be released immediately after login completes.
    let port_after = *bound_port.lock().unwrap();
    assert!(TcpListener::bind(("127.0.0.1", port_after)).await.is_ok());

    // Another invocation (`whoami`) reuses the saved session on `cloud`; `cloud-b` stays isolated.
    handle_whoami_command_with(
        &cfg,
        Some("cloud"),
        true,
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    assert!(handle_whoami_command_with(
        &cfg,
        Some("cloud-b"),
        true,
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .is_err());

    // 2. Cross-device login (`--device`) on `cloud-b` handles pending -> slow_down -> approved,
    //    never exposes device_code in prompt or report, and leaves `cloud` untouched!
    {
        let mut seq = mock_state.device_poll_sequence.lock().unwrap();
        seq.push_back((
            StatusCode::OK,
            json!({"ok": false, "status": "pending", "interval": 1}),
        ));
        seq.push_back((
            StatusCode::OK,
            json!({"ok": false, "status": "slow_down", "interval": 2}),
        ));
        seq.push_back((
            StatusCode::OK,
            json!({
                "ok": true,
                "credential": "holon-device-sess-bob",
                "user_id": "oidc-bob",
                "expires_at": "2030-01-01T00:00:00Z",
            }),
        ));
    }
    let prompted = Arc::new(Mutex::new(None));
    let prompted_hook = prompted.clone();
    let device_report = handle_login_command_with(
        &cfg,
        Some("cloud-b"),
        true,
        Some(SessionStoreArg::File),
        &mut io,
        &resolver,
        Some(store.clone()),
        Duration::from_secs(10),
        Some(Duration::from_millis(5)),
        std::future::pending::<()>(),
        |_| panic!("device login must not open browser"),
        move |prompt| {
            *prompted_hook.lock().unwrap() = Some(prompt.clone());
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(device_report.method, "device_login");
    assert_eq!(device_report.user_id, "oidc-bob");
    let shown = prompted.lock().unwrap().clone().unwrap();
    assert_eq!(shown.verification_uri, format!("{origin}/device"));
    assert_eq!(shown.user_code, "WXYZ-2345");
    assert!(!serde_json::to_string(&device_report)
        .unwrap()
        .contains("holon-device-sess-bob"));

    // Logging out `cloud` does not affect `cloud-b`!
    handle_logout_command_with(
        &cfg,
        Some("cloud"),
        true,
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    assert!(handle_whoami_command_with(
        &cfg,
        Some("cloud"),
        true,
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .is_err());
    handle_whoami_command_with(
        &cfg,
        Some("cloud-b"),
        true,
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();

    server.abort();
}

#[tokio::test]
async fn cli_login_enforces_capabilities_cancellation_storage_and_no_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_app_config(dir.path());
    let resolver = SystemHostResolver;
    let mut io = StubInteraction::non_interactive();
    let store = ProfileSessionStore::open(dir.path().to_path_buf(), SessionStoreBackendMode::File);

    // Loopback-only node: `--device` fails BEFORE calling `/api/auth/device/start`.
    let mut loopback_only = MockOidcNodeState::oidc_both();
    loopback_only.device_login = Some(false);
    let (origin_lo, srv_lo) = start_mock_oidc_node(loopback_only.clone()).await;
    handle_profile_command_with(
        &cfg,
        true,
        ProfileCommands::Add {
            name: "lo".into(),
            url: origin_lo,
            credential: None,
        },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    let err = handle_login_command_with(
        &cfg,
        Some("lo"),
        true,
        None,
        &mut io,
        &resolver,
        Some(store.clone()),
        Duration::from_secs(5),
        Some(Duration::from_millis(5)),
        std::future::pending::<()>(),
        |_| Ok(()),
        |_| panic!("must not prompt when device_login=false"),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("device_login=true"));
    assert_eq!(*loopback_only.device_start_calls.lock().unwrap(), 0);
    srv_lo.abort();

    // Device-only node: default loopback fails BEFORE opening browser.
    let mut device_only = MockOidcNodeState::oidc_both();
    device_only.native_oidc_loopback = Some(false);
    let (origin_do, srv_do) = start_mock_oidc_node(device_only.clone()).await;
    handle_profile_command_with(
        &cfg,
        true,
        ProfileCommands::Add {
            name: "do".into(),
            url: origin_do,
            credential: None,
        },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    let err = handle_login_command_with(
        &cfg,
        Some("do"),
        false,
        None,
        &mut io,
        &resolver,
        Some(store.clone()),
        Duration::from_secs(5),
        None,
        std::future::pending::<()>(),
        |_| panic!("must not open browser when native_oidc_loopback=false"),
        |_| Ok(()),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("native_oidc_loopback=true"));

    // Cancellation on device login when cancel endpoint fails must NOT claim revoked.
    let mut cancel_fail = MockOidcNodeState::oidc_both();
    cancel_fail.fail_device_cancel = true;
    let (origin_cf, srv_cf) = start_mock_oidc_node(cancel_fail.clone()).await;
    handle_profile_command_with(
        &cfg,
        true,
        ProfileCommands::Add {
            name: "cf".into(),
            url: origin_cf,
            credential: None,
        },
        &mut io,
        &resolver,
        Some(store.clone()),
    )
    .await
    .unwrap();
    let cancel_notify = Arc::new(tokio::sync::Notify::new());
    let cancel_trigger = cancel_notify.clone();
    let err = handle_login_command_with(
        &cfg,
        Some("cf"),
        true,
        None,
        &mut io,
        &resolver,
        Some(store.clone()),
        Duration::from_secs(5),
        Some(Duration::from_secs(10)),
        async move { cancel_notify.notified().await },
        |_| Ok(()),
        move |_| {
            cancel_trigger.notify_one();
            Ok(())
        },
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("expire automatically"));
    assert!(!msg.contains("request revoked"));
    assert_eq!(*cancel_fail.device_cancel_calls.lock().unwrap(), 1);
    srv_cf.abort();
    srv_do.abort();

    // Unavailable session storage fails BEFORE opening browser or starting device flow.
    struct UnavailableBackend;
    impl SessionSecretBackend for UnavailableBackend {
        fn backend_name(&self) -> &'static str {
            "system"
        }
        fn check_available(&self) -> Result<()> {
            Err(SessionStoreError::SystemBackendUnavailable("no keyring".into()).into())
        }
        fn load_raw(&self, _: &str) -> Result<Option<String>> {
            self.check_available().map(|_| None)
        }
        fn save_raw(&self, _: &str, _: &str) -> Result<()> {
            self.check_available()
        }
        fn delete_raw(&self, _: &str) -> Result<bool> {
            self.check_available().map(|_| false)
        }
    }
    let broken_store = ProfileSessionStore::with_backend(
        dir.path().to_path_buf(),
        SessionStoreBackendMode::System,
        Arc::new(UnavailableBackend),
    );
    let err = handle_login_command_with(
        &cfg,
        Some("lo"),
        false,
        None,
        &mut io,
        &resolver,
        Some(broken_store),
        Duration::from_secs(5),
        None,
        std::future::pending::<()>(),
        |_| panic!("must not open browser when session store is unavailable"),
        |_| Ok(()),
    )
    .await
    .unwrap_err();
    assert!(err
        .to_string()
        .contains("system secure session storage is unavailable"));
}
