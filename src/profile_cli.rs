//! CLI handlers for connection profiles (`holon profile ...`), shared device pairing,
//! `whoami`, `logout`, and profile-aware TUI / conflict validation.

use std::{
    future::Future,
    io::{self, BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
    process::Command as ProcessCommand,
    sync::Arc,
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use holon_runtime::{
    client::{
        oidc_login::{run_cli_device_login, run_cli_native_loopback_login, DeviceLoginPrompt},
        profile_auth::{
            check_local_profile, check_remote_profile, discover_auth_method, fetch_remote_whoami,
            logout_remote_session, redeem_pairing_ticket_native,
            validate_credential_against_discovery, CheckState, LogoutReport, LogoutStepReport,
            LogoutStepState, ProfileCheckReport, ProfileCredentialInput, RemoteProfileAuthConfig,
            RemoteProfileClientConfig, WhoamiReport,
        },
        session_store::{
            ProfileSessionStore, SessionLookupKey, SessionStoreError, StoredProfileSession,
            SESSION_STORE_ENV_VAR,
        },
        transport_security::{
            enforce_lan_http_confirmation, evaluate_origin_transport, format_lan_http_warning,
            HostResolver, SystemHostResolver, TargetTransportKind, ValidatedTarget,
        },
        ConnectionConfig, LocalClient, TUI_REMOTE_NETWORK_POLICY,
    },
    config::{
        credential_store_path, load_credential_store_at, load_profiles_config_at,
        normalize_credential_profile_id, normalize_profile_name, normalize_profile_origin,
        parse_pairing_link, profiles_config_path, validate_mutable_profile_name, AppConfig,
        ConnectionProfileEntry, ProfilesConfigFile, ProfilesConfigTransaction,
        SessionStoreBackendMode, LOCAL_PROFILE_NAME,
    },
    types::AgentInvocationContext,
};
use serde::Serialize;

use crate::cli::{Commands, ProfileCommands, SessionStoreArg};

/// I/O abstraction for hidden pairing link entry and interactive confirmations.
/// Production uses TTY termios hidden input + stderr prompts; tests inject deterministic stubs.
pub trait ProfileInteraction {
    fn is_interactive(&self) -> bool;
    fn read_hidden_line(&mut self, prompt: &str) -> Result<String>;
    fn confirm(&mut self, prompt: &str) -> Result<bool>;
    fn warn(&mut self, message: &str);
}

/// Default terminal interaction implementation.
pub struct TerminalInteraction;

impl ProfileInteraction for TerminalInteraction {
    fn is_interactive(&self) -> bool {
        io::stdin().is_terminal()
    }

    fn read_hidden_line(&mut self, prompt: &str) -> Result<String> {
        if !io::stdin().is_terminal() {
            bail!(
                "pairing requires an interactive terminal for hidden link entry and confirmation; \
                 never pass pairing links in command arguments"
            );
        }
        eprint!("{prompt}");
        io::stderr().flush()?;
        let line = read_line_no_echo()?;
        eprintln!();
        Ok(line)
    }

    fn confirm(&mut self, prompt: &str) -> Result<bool> {
        if !io::stdin().is_terminal() {
            return Ok(false);
        }
        eprint!("{prompt}");
        io::stderr().flush()?;
        let mut line = String::new();
        let read = io::stdin()
            .lock()
            .read_line(&mut line)
            .context("failed to read confirmation response")?;
        if read == 0 {
            return Ok(false);
        }
        let trimmed = line.trim();
        Ok(trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes"))
    }

    fn warn(&mut self, message: &str) {
        eprintln!("{message}");
    }
}

#[cfg(unix)]
fn read_line_no_echo() -> Result<String> {
    use std::os::unix::io::AsRawFd;

    struct TermiosRestore {
        fd: libc::c_int,
        original: libc::termios,
    }

    impl Drop for TermiosRestore {
        fn drop(&mut self) {
            unsafe {
                libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
            }
        }
    }

    let stdin = io::stdin();
    let fd = stdin.as_raw_fd();
    let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
    if unsafe { libc::tcgetattr(fd, original.as_mut_ptr()) } != 0 {
        bail!("failed to read terminal attributes for hidden input");
    }
    let original = unsafe { original.assume_init() };
    let mut hidden = original;
    hidden.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &hidden) } != 0 {
        bail!("failed to disable terminal echo for hidden input");
    }
    let _restore = TermiosRestore { fd, original };

    let mut line = String::new();
    stdin
        .lock()
        .read_line(&mut line)
        .context("failed to read hidden input")?;
    Ok(line)
}

#[cfg(not(unix))]
fn read_line_no_echo() -> Result<String> {
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .context("failed to read input")?;
    Ok(line)
}

/// Validate `--profile` and TUI legacy-flag conflicts BEFORE reading any config, reading any
/// secret file/credential/session, acquiring any daemon lease, or opening any network connection.
pub fn validate_cli_profile_matrix(profile: Option<&str>, command: &Commands) -> Result<()> {
    let normalized_profile = profile.map(normalize_profile_name).transpose()?;

    match command {
        Commands::Profile { .. } => {
            if let Some(name) = normalized_profile {
                bail!(
                    "`--profile {name}` cannot be combined with `holon profile` management commands; \
                     pass the profile name directly to the subcommand"
                );
            }
            return Ok(());
        }
        Commands::Tui {
            connect,
            token,
            token_file,
            token_profile,
            ..
        } => {
            let token_sources = [
                token.is_some(),
                token_file.is_some(),
                token_profile.is_some(),
            ]
            .into_iter()
            .filter(|present| *present)
            .count();
            if let Some(name) = normalized_profile.as_deref() {
                if connect.is_some() || token_sources > 0 {
                    bail!(
                        "explicit `--profile {name}` cannot be combined with `--connect`, `--token`, `--token-file`, or `--token-profile`; \
                         use either `--profile NAME tui` or legacy `holon tui --connect <URL> --token|--token-file|--token-profile`"
                    );
                }
                return Ok(());
            }
            if connect.is_none() && token_sources > 0 {
                bail!(
                    "`--token`, `--token-file`, and `--token-profile` require `--connect <URL>`; \
                     or configure a named profile with `holon profile add` and run `holon --profile NAME tui`"
                );
            }
            if connect.is_some() {
                if token_sources == 0 {
                    bail!("remote TUI requires explicit --token, --token-file, or --token-profile");
                }
                if token_sources > 1 {
                    bail!(
                        "use exactly one of --token, --token-file, or --token-profile for remote TUI"
                    );
                }
            }
            return Ok(());
        }
        Commands::Login { .. } | Commands::Whoami | Commands::Logout => {
            return Ok(());
        }
        other => {
            if let Some(name) = normalized_profile.as_deref() {
                if name != LOCAL_PROFILE_NAME {
                    bail!(
                        "remote profile `{name}` is not supported for `holon {}` yet; \
                         per-command remote routing is tracked in #5820 \
                         (supported now: `login`, `whoami`, `logout`, `tui`, and `holon profile ...`)",
                        command_display_name(other)
                    );
                }
            }
        }
    }

    Ok(())
}

fn command_display_name(command: &Commands) -> &'static str {
    match command {
        Commands::Context => "context",
        Commands::Commands => "commands",
        Commands::Profile { .. } => "profile",
        Commands::Login { .. } => "login",
        Commands::Whoami => "whoami",
        Commands::Logout => "logout",
        Commands::Docs { .. } => "docs",
        Commands::Onboard => "onboard",
        Commands::Serve { .. } => "serve",
        Commands::Daemon { .. } => "daemon",
        Commands::Config { .. } => "config",
        Commands::Prompt { .. } => "prompt",
        Commands::Tail { .. } => "tail",
        Commands::Transcript { .. } => "transcript",
        Commands::Events { .. } => "events",
        Commands::Queue { .. } => "queue",
        Commands::Task { .. } => "task",
        Commands::WorkItem { .. } => "work-item",
        Commands::Memory { .. } => "memory",
        Commands::MemoryIndex { .. } => "memory-index",
        Commands::Timer { .. } => "timer",
        Commands::Control { .. } => "control",
        Commands::Agent { .. } => "agent",
        Commands::Inbox { .. } => "inbox",
        Commands::Connector { .. } => "connector",
        Commands::Skills { .. } => "skills",
        Commands::Template { .. } => "template",
        Commands::Run { .. } => "run",
        Commands::Solve { .. } => "solve",
        Commands::Workspace { .. } => "workspace",
        Commands::Tui { .. } => "tui",
        Commands::Debug { .. } => "debug",
        Commands::ModelsDev { .. } => "models-dev",
    }
}

/// Resolve valid ambient caller agent ID for tracing only (never used for authorization).
pub fn ambient_tracing_caller() -> Result<Option<String>> {
    Ok(AgentInvocationContext::from_env()
        .map_err(|error| anyhow!(error))?
        .map(|ctx| ctx.caller_agent_id))
}

/// Resolve the active session store mode from `profiles.toml` + optional explicit override.
pub fn resolve_session_store(
    home_dir: &Path,
    profiles: &ProfilesConfigFile,
    cli_override: Option<SessionStoreArg>,
) -> Result<ProfileSessionStore> {
    let env_override = std::env::var(SESSION_STORE_ENV_VAR).ok();
    let mode = match cli_override {
        Some(SessionStoreArg::System) => SessionStoreBackendMode::System,
        Some(SessionStoreArg::File) => SessionStoreBackendMode::File,
        None => ProfileSessionStore::resolve_mode(
            profiles.session_store.backend,
            env_override.as_deref(),
        )?,
    };
    Ok(ProfileSessionStore::open(home_dir.to_path_buf(), mode))
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileSummaryView {
    pub name: String,
    pub builtin: bool,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_found: Option<bool>,
    pub lan_http_confirmed: bool,
    pub session_status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileShowView {
    pub name: String,
    pub builtin: bool,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_found: Option<bool>,
    pub lan_http_confirmed: bool,
    pub session_store_backend: String,
    pub session_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_expires_at: Option<String>,
    pub shared_session_note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileMutationResult {
    pub ok: bool,
    pub action: String,
    pub profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lan_http_confirmed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_cleared: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_store_backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Top-level dispatcher for `holon profile <subcommand>`.
pub async fn handle_profile_command(
    config: &AppConfig,
    json_mode: bool,
    command: ProfileCommands,
) -> Result<bool> {
    let mut io = TerminalInteraction;
    let resolver = SystemHostResolver;
    handle_profile_command_with(config, json_mode, command, &mut io, &resolver, None).await
}

/// Testable core dispatcher for `holon profile <subcommand>`.
/// Returns `Ok(true)` for exit 0, `Ok(false)` when a diagnostic report (`profile check`) failed
/// and was already printed.
pub async fn handle_profile_command_with(
    config: &AppConfig,
    json_mode: bool,
    command: ProfileCommands,
    io: &mut dyn ProfileInteraction,
    resolver: &dyn HostResolver,
    custom_store: Option<ProfileSessionStore>,
) -> Result<bool> {
    let profiles_path = profiles_config_path(&config.home_dir);
    match command {
        ProfileCommands::Add {
            name,
            url,
            credential,
        } => {
            let name = validate_mutable_profile_name(&name)?;
            let origin = normalize_profile_origin(&url)?;
            let credential = credential
                .map(|value| normalize_credential_profile_id(&value))
                .transpose()?;

            let existing = load_profiles_config_at(&profiles_path)?;
            if existing.profiles.contains_key(&name) {
                bail!("profile `{name}` already exists; remove it first before re-adding");
            }

            let target = evaluate_origin_transport(&origin, resolver).await?;
            let lan_confirmed = confirm_lan_http_if_needed(&name, &target, false, io)?;

            let mut warning = None;
            if let Some(cred_name) = credential.as_deref() {
                if !credential_profile_exists(&config.home_dir, cred_name) {
                    let msg = format!(
                        "Note: credential profile `{cred_name}` is not currently in credentials.json; \
                         add it via `holon config credentials set {cred_name} --kind bearer_token --stdin` before connecting."
                    );
                    io.warn(&msg);
                    warning = Some(msg);
                }
            }

            let entry = ConnectionProfileEntry::new(&origin, credential.clone(), lan_confirmed)?;
            let tx = ProfilesConfigTransaction::begin(&profiles_path)?;
            let mut doc = tx.load()?;
            if doc.profiles.contains_key(&name) {
                bail!("profile `{name}` already exists; remove it first before re-adding");
            }
            doc.profiles.insert(name.clone(), entry);
            tx.save(&doc)?;

            let result = ProfileMutationResult {
                ok: true,
                action: "add".into(),
                profile: name.clone(),
                target: Some(origin.canonical.clone()),
                credential,
                lan_http_confirmed: Some(lan_confirmed),
                session_cleared: None,
                session_store_backend: None,
                user_id: None,
                warning,
            };
            if json_mode {
                print_json_value(&serde_json::to_value(result)?)?;
            } else {
                println!("Added profile `{name}` -> {}", origin.canonical);
                if let Some(cred) = result.credential.as_deref() {
                    println!("  credential reference: {cred}");
                }
                if lan_confirmed {
                    println!("  plaintext LAN HTTP confirmed for this profile and address");
                }
            }
            Ok(true)
        }
        ProfileCommands::List => {
            let doc = load_profiles_config_at(&profiles_path)?;
            let store = match custom_store {
                Some(store) => store,
                None => resolve_session_store(&config.home_dir, &doc, None)?,
            };
            let mut items = vec![ProfileSummaryView {
                name: LOCAL_PROFILE_NAME.to_string(),
                builtin: true,
                target: local_target_summary(config),
                credential: None,
                credential_found: None,
                lan_http_confirmed: false,
                session_status: "local_trust".into(),
            }];
            for (name, entry) in &doc.profiles {
                let cred_found = entry
                    .credential
                    .as_deref()
                    .map(|cred| credential_profile_exists(&config.home_dir, cred));
                let session_status = inspect_session_status_offline(&store, name, entry);
                items.push(ProfileSummaryView {
                    name: name.clone(),
                    builtin: false,
                    target: entry.url.clone(),
                    credential: entry.credential.clone(),
                    credential_found: cred_found,
                    lan_http_confirmed: entry.is_lan_http_confirmed_for_current_url(),
                    session_status,
                });
            }
            if json_mode {
                print_json_value(&serde_json::json!({
                    "session_store_backend": store.mode().as_str(),
                    "profiles": items,
                }))?;
            } else {
                for item in &items {
                    let mut tags = Vec::new();
                    if item.builtin {
                        tags.push("builtin".to_string());
                    }
                    if let Some(cred) = item.credential.as_deref() {
                        let suffix = if item.credential_found == Some(true) {
                            ""
                        } else {
                            " (missing)"
                        };
                        tags.push(format!("credential={cred}{suffix}"));
                    } else if !item.builtin {
                        tags.push(format!("session={}", item.session_status));
                    }
                    if item.lan_http_confirmed {
                        tags.push("lan-http-confirmed".to_string());
                    }
                    let tag_str = if tags.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", tags.join(", "))
                    };
                    println!("{}\t{}{}", item.name, item.target, tag_str);
                }
            }
            Ok(true)
        }
        ProfileCommands::Show { name } => {
            let name = normalize_profile_name(&name)?;
            let doc = load_profiles_config_at(&profiles_path)?;
            let store = match custom_store {
                Some(store) => store,
                None => resolve_session_store(&config.home_dir, &doc, None)?,
            };
            let shared_note = "Same-user operators and agents with access to the session store share login for this profile; secrets are never copied into env vars, AgentHome, or workspace.".to_string();
            let view = if name == LOCAL_PROFILE_NAME {
                ProfileShowView {
                    name: LOCAL_PROFILE_NAME.to_string(),
                    builtin: true,
                    target: local_target_summary(config),
                    socket_path: Some(config.socket_path.display().to_string()),
                    http_addr: Some(config.http_addr.clone()),
                    credential: None,
                    credential_found: None,
                    lan_http_confirmed: false,
                    session_store_backend: store.mode().as_str().to_string(),
                    session_status: "local_trust".into(),
                    session_user_id: None,
                    session_auth_method: None,
                    session_expires_at: None,
                    shared_session_note: shared_note,
                }
            } else {
                let entry = doc
                    .profiles
                    .get(&name)
                    .ok_or_else(|| anyhow!("profile `{name}` was not found"))?;
                let cred_found = entry
                    .credential
                    .as_deref()
                    .map(|cred| credential_profile_exists(&config.home_dir, cred));
                let (session_status, session_meta) =
                    inspect_session_detail_offline(&store, &name, entry);
                ProfileShowView {
                    name: name.clone(),
                    builtin: false,
                    target: entry.url.clone(),
                    socket_path: None,
                    http_addr: None,
                    credential: entry.credential.clone(),
                    credential_found: cred_found,
                    lan_http_confirmed: entry.is_lan_http_confirmed_for_current_url(),
                    session_store_backend: store.mode().as_str().to_string(),
                    session_status,
                    session_user_id: session_meta.as_ref().map(|s| s.user_id.clone()),
                    session_auth_method: session_meta.as_ref().map(|s| s.auth_method.clone()),
                    session_expires_at: session_meta
                        .as_ref()
                        .and_then(|s| s.expires_at.map(|ts| ts.to_rfc3339())),
                    shared_session_note: shared_note,
                }
            };
            if json_mode {
                print_json_value(&serde_json::to_value(view)?)?;
            } else {
                println!(
                    "Profile: {}{}",
                    view.name,
                    if view.builtin { " (built-in)" } else { "" }
                );
                println!("  target: {}", view.target);
                if let Some(socket) = view.socket_path.as_deref() {
                    println!("  socket: {socket}");
                }
                if let Some(http_addr) = view.http_addr.as_deref() {
                    println!("  http: {http_addr}");
                }
                if let Some(cred) = view.credential.as_deref() {
                    println!(
                        "  credential: {} ({})",
                        cred,
                        if view.credential_found == Some(true) {
                            "present in credentials.json"
                        } else {
                            "missing from credentials.json"
                        }
                    );
                }
                if !view.builtin {
                    println!(
                        "  lan_http_confirmed: {}",
                        if view.lan_http_confirmed { "yes" } else { "no" }
                    );
                    println!("  session_store: {}", view.session_store_backend);
                    println!("  session: {}", view.session_status);
                    if let Some(uid) = view.session_user_id.as_deref() {
                        println!("  session_user: {uid}");
                    }
                    if let Some(method) = view.session_auth_method.as_deref() {
                        println!("  session_auth_method: {method}");
                    }
                    if let Some(exp) = view.session_expires_at.as_deref() {
                        println!("  session_expires_at: {exp}");
                    }
                }
                println!("  sharing: {}", view.shared_session_note);
            }
            Ok(true)
        }
        ProfileCommands::Remove { name } => {
            let name = validate_mutable_profile_name(&name)?;
            let tx = ProfilesConfigTransaction::begin(&profiles_path)?;
            let mut doc = tx.load()?;
            let entry = doc
                .profiles
                .remove(&name)
                .ok_or_else(|| anyhow!("profile `{name}` was not found"))?;
            let store = match custom_store {
                Some(store) => store,
                None => resolve_session_store(&config.home_dir, &doc, None)?,
            };

            let mut warning = None;
            let session_cleared = match store.delete(&name, &entry.url) {
                Ok(removed) => removed,
                Err(error) => {
                    if entry.credential.is_some()
                        && error.downcast_ref::<SessionStoreError>().is_some()
                    {
                        // Token-only profiles have no keyring session; removing metadata should not fail
                        // merely because no system keyring is available.
                        false
                    } else {
                        let msg = format!(
                            "Warning: failed to clear stored session for `{name}` ({error}); profile metadata was still removed"
                        );
                        io.warn(&msg);
                        warning = Some(msg);
                        false
                    }
                }
            };

            tx.save(&doc)?;

            let result = ProfileMutationResult {
                ok: true,
                action: "remove".into(),
                profile: name.clone(),
                target: Some(entry.url.clone()),
                credential: entry.credential.clone(),
                lan_http_confirmed: None,
                session_cleared: Some(session_cleared),
                session_store_backend: Some(store.mode().as_str().to_string()),
                user_id: None,
                warning,
            };
            if json_mode {
                print_json_value(&serde_json::to_value(result)?)?;
            } else {
                println!("Removed profile `{name}` ({})", entry.url);
                if session_cleared {
                    println!("  cleared local Holon Session for `{name}`");
                }
                if let Some(cred) = entry.credential.as_deref() {
                    println!("  preserved shared credential `{cred}` in credentials.json");
                }
            }
            Ok(true)
        }
        ProfileCommands::Check { name } => {
            let name = normalize_profile_name(&name)?;
            let caller = ambient_tracing_caller()?;
            let report = if name == LOCAL_PROFILE_NAME {
                let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller)?;
                check_local_profile(&client).await
            } else {
                let mut doc = load_profiles_config_at(&profiles_path)?;
                let entry = doc
                    .profiles
                    .get(&name)
                    .cloned()
                    .ok_or_else(|| anyhow!("profile `{name}` was not found"))?;
                let origin = entry.normalized_origin()?;
                let target = evaluate_origin_transport(&origin, resolver).await?;
                let lan_confirmed = ensure_lan_http_confirmed_and_persist(
                    &profiles_path,
                    &name,
                    &mut doc,
                    &entry,
                    &target,
                    io,
                )?;
                let store = match custom_store {
                    Some(store) => store,
                    None => resolve_session_store(&config.home_dir, &doc, None)?,
                };
                let cred_input =
                    resolve_profile_credential_input(&config.home_dir, &name, &entry, &store);
                check_remote_profile(
                    &name,
                    &origin,
                    lan_confirmed,
                    &cred_input,
                    resolver,
                    TUI_REMOTE_NETWORK_POLICY,
                    caller.as_deref(),
                )
                .await?
            };
            if json_mode {
                print_json_value(&serde_json::to_value(&report)?)?;
            } else {
                print_profile_check_report(&report);
            }
            Ok(report.ok)
        }
        ProfileCommands::Pair {
            name,
            session_store,
        } => {
            let name = validate_mutable_profile_name(&name)?;
            let caller = ambient_tracing_caller()?;

            // 1. Fail early if profile already exists (never overwrite an existing profile!).
            let existing = load_profiles_config_at(&profiles_path)?;
            if existing.profiles.contains_key(&name) {
                bail!("profile `{name}` already exists; remove it first or choose another name");
            }

            // 2. Verify session storage availability BEFORE redeeming the single-use ticket.
            let store = match custom_store {
                Some(store) => store,
                None => resolve_session_store(&config.home_dir, &existing, session_store)?,
            };
            store.check_available()?;

            // 3. Read hidden pairing link (never appears in argv, history, logs, or errors).
            let raw_link = io.read_hidden_line("Paste pairing link (input hidden): ")?;
            let parsed = parse_pairing_link(&raw_link)?;

            // 4. Evaluate transport security (reject public/mixed HTTP before confirmation).
            let target = evaluate_origin_transport(&parsed.origin, resolver).await?;

            // 5. Confirm normalized target and (if LAN HTTP) plaintext risks explicitly.
            let lan_confirmed = match target.kind {
                TargetTransportKind::LanHttp => {
                    confirm_lan_http_if_needed(&name, &target, false, io)?
                }
                TargetTransportKind::Https | TargetTransportKind::LoopbackHttp => {
                    if !io.is_interactive() {
                        bail!(
                            "pairing to {} requires interactive confirmation",
                            parsed.origin
                        );
                    }
                    let confirmed = io.confirm(&format!(
                        "Pair new profile `{name}` with {}? [y/N]: ",
                        parsed.origin
                    ))?;
                    if !confirmed {
                        bail!("pairing cancelled by user");
                    }
                    false
                }
            };

            // 6. Redeem one-time ticket via `POST /api/auth/pairing/redeem/native`.
            let redeemed = redeem_pairing_ticket_native(
                &parsed.origin,
                &parsed.ticket,
                lan_confirmed,
                resolver,
                TUI_REMOTE_NETWORK_POLICY,
                caller.as_deref(),
            )
            .await?;

            // 7. Create profile entry with fresh instance_id, save session FIRST, then commit
            // profiles.toml atomically (rolling back the session if profiles.toml fails!).
            let entry = ConnectionProfileEntry::new(&parsed.origin, None, lan_confirmed)?;
            let stored_session = StoredProfileSession {
                profile: name.clone(),
                origin: parsed.origin.canonical.clone(),
                profile_instance_id: entry.instance_id.clone(),
                credential: redeemed.credential,
                user_id: redeemed.user_id.clone(),
                display_name: None,
                auth_method: "pairing_ticket".to_string(),
                created_at: Utc::now(),
                expires_at: redeemed.expires_at,
            };
            store.save(&stored_session)?;

            let save_profile_result = (|| -> Result<()> {
                let tx = ProfilesConfigTransaction::begin(&profiles_path)?;
                let mut doc = tx.load()?;
                if doc.profiles.contains_key(&name) {
                    bail!(
                        "profile `{name}` was created concurrently; aborting without overwriting"
                    );
                }
                if let Some(SessionStoreArg::File) = session_store {
                    doc.session_store.backend = SessionStoreBackendMode::File;
                } else if let Some(SessionStoreArg::System) = session_store {
                    doc.session_store.backend = SessionStoreBackendMode::System;
                }
                doc.profiles.insert(name.clone(), entry);
                tx.save(&doc)?;
                Ok(())
            })();

            if let Err(error) = save_profile_result {
                let _ = store.delete(&name, &parsed.origin.canonical);
                return Err(error);
            }

            let result = ProfileMutationResult {
                ok: true,
                action: "pair".into(),
                profile: name.clone(),
                target: Some(parsed.origin.canonical.clone()),
                credential: None,
                lan_http_confirmed: Some(lan_confirmed),
                session_cleared: None,
                session_store_backend: Some(store.mode().as_str().to_string()),
                user_id: Some(redeemed.user_id.clone()),
                warning: None,
            };
            if json_mode {
                print_json_value(&serde_json::to_value(result)?)?;
            } else {
                println!("Paired profile `{name}` -> {}", parsed.origin.canonical);
                println!("  user: {}", redeemed.user_id);
                println!("  session_store: {}", store.mode().as_str());
                println!(
                    "  next: run `holon profile check {name}`, `holon --profile {name} whoami`, or `holon --profile {name} tui`"
                );
            }
            Ok(true)
        }
    }
}

const DEFAULT_LOOPBACK_LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// Secret-free summary returned by `holon --profile <NAME> login [--device]`.
#[derive(Debug, Clone, Serialize)]
pub struct LoginReport {
    pub ok: bool,
    pub profile: String,
    pub target: String,
    pub method: &'static str,
    pub user_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub auth_method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<chrono::DateTime<Utc>>,
    pub session_store_backend: String,
}

fn open_browser_best_effort(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = ProcessCommand::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = ProcessCommand::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = ProcessCommand::new("xdg-open");
        c.arg(url);
        c
    };

    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

fn default_device_client_label() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("HOST").ok())
        .filter(|value| !value.trim().is_empty());
    match host {
        Some(host) => format!("holon CLI ({})", host.trim()),
        None => "holon CLI".to_string(),
    }
}

/// Top-level handler for `holon --profile <NAME> login [--device]`.
pub async fn handle_login_command(
    config: &AppConfig,
    profile: Option<&str>,
    device: bool,
    session_store: Option<SessionStoreArg>,
    json_mode: bool,
) -> Result<()> {
    let mut io = TerminalInteraction;
    let resolver = SystemHostResolver;
    let cancel = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let report = handle_login_command_with(
        config,
        profile,
        device,
        session_store,
        &mut io,
        &resolver,
        None,
        DEFAULT_LOOPBACK_LOGIN_TIMEOUT,
        None,
        cancel,
        |start_url| {
            let opened = open_browser_best_effort(start_url);
            if opened {
                eprintln!(
                    "Opened your browser to complete OIDC login. If it did not open, visit:\n  {start_url}"
                );
            } else {
                eprintln!(
                    "Open the following URL in your browser to complete OIDC login:\n  {start_url}"
                );
            }
            eprintln!("Waiting for loopback callback (press Ctrl-C to cancel)...");
            Ok(())
        },
        |prompt| {
            eprintln!("To authorize this CLI, open the verification URL in another browser signed in with OIDC:");
            eprintln!("  Verification URL: {}", prompt.verification_uri);
            eprintln!("  User code:        {}", prompt.user_code);
            eprintln!("  Expires in:       {}s", prompt.expires_in);
            eprintln!("Waiting for explicit confirmation in the browser (press Ctrl-C to cancel)...");
            Ok(())
        },
    )
    .await?;

    if json_mode {
        print_json_value(&serde_json::to_value(&report)?)?;
    } else {
        println!("Logged in to `{}` ({})", report.profile, report.target);
        println!("  method: {}", report.method);
        println!("  user_id: {}", report.user_id);
        if let Some(name) = report.display_name.as_deref() {
            println!("  display_name: {name}");
        }
        println!("  auth_method: {}", report.auth_method);
        if let Some(expires_at) = report.expires_at {
            println!("  expires_at: {expires_at}");
        }
        println!("  session_store: {}", report.session_store_backend);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_login_command_with<C, FL, FD>(
    config: &AppConfig,
    profile: Option<&str>,
    device: bool,
    session_store: Option<SessionStoreArg>,
    io: &mut dyn ProfileInteraction,
    resolver: &dyn HostResolver,
    custom_store: Option<ProfileSessionStore>,
    loopback_timeout: Duration,
    device_poll_interval_override: Option<Duration>,
    cancel: C,
    on_start_url: FL,
    on_device_prompt: FD,
) -> Result<LoginReport>
where
    C: Future<Output = ()>,
    FL: FnMut(&str) -> Result<()>,
    FD: FnMut(&DeviceLoginPrompt) -> Result<()>,
{
    let profile_name = match profile {
        Some(raw) => normalize_profile_name(raw)?,
        None => LOCAL_PROFILE_NAME.to_string(),
    };
    if profile_name == LOCAL_PROFILE_NAME {
        bail!(
            "built-in `local` uses local daemon trust; \
             specify a named remote OIDC profile with `holon --profile <NAME> login`"
        );
    }

    let caller = ambient_tracing_caller()?;
    let profiles_path = profiles_config_path(&config.home_dir);
    let mut doc = load_profiles_config_at(&profiles_path)?;
    let entry = doc
        .profiles
        .get(&profile_name)
        .cloned()
        .ok_or_else(|| anyhow!("profile `{profile_name}` was not found"))?;
    if let Some(cred) = entry.credential.as_deref() {
        bail!(
            "profile `{profile_name}` uses static token credential `{cred}`; \
             `login` is for OIDC session profiles and will not modify or replace static credentials"
        );
    }

    let origin = entry.normalized_origin()?;
    let target = evaluate_origin_transport(&origin, resolver).await?;
    let lan_confirmed = ensure_lan_http_confirmed_and_persist(
        &profiles_path,
        &profile_name,
        &mut doc,
        &entry,
        &target,
        io,
    )?;

    // Check session storage availability BEFORE opening a browser or creating a device transaction.
    let store = match custom_store {
        Some(store) => store,
        None => resolve_session_store(&config.home_dir, &doc, session_store)?,
    };
    store.check_available()?;

    let completed = if device {
        let client_label = default_device_client_label();
        run_cli_device_login(
            &origin,
            lan_confirmed,
            Some(&client_label),
            resolver,
            TUI_REMOTE_NETWORK_POLICY,
            caller.as_deref(),
            device_poll_interval_override,
            cancel,
            on_device_prompt,
        )
        .await?
    } else {
        run_cli_native_loopback_login(
            &origin,
            lan_confirmed,
            resolver,
            TUI_REMOTE_NETWORK_POLICY,
            caller.as_deref(),
            loopback_timeout,
            cancel,
            on_start_url,
        )
        .await?
    };

    // Re-read the profile entry before saving so a concurrent profile edit/remove/recreate
    // never binds the new session to a stale profile instance or origin.
    let current_doc = load_profiles_config_at(&profiles_path)?;
    let current_entry = current_doc.profiles.get(&profile_name).ok_or_else(|| {
        anyhow!("profile `{profile_name}` was removed while login was in progress")
    })?;
    if current_entry.instance_id != entry.instance_id
        || current_entry.normalized_origin()?.canonical != origin.canonical
    {
        bail!(
            "profile `{profile_name}` changed while login was in progress; \
             refusing to store session under a mismatched target or instance"
        );
    }

    let stored_session = StoredProfileSession {
        profile: profile_name.clone(),
        origin: origin.canonical.clone(),
        profile_instance_id: entry.instance_id.clone(),
        credential: completed.session.credential,
        user_id: completed.session.user_id.clone(),
        display_name: completed.display_name.clone(),
        auth_method: completed.auth_method.clone(),
        created_at: Utc::now(),
        expires_at: completed.session.expires_at,
    };
    store.save(&stored_session)?;

    if let Some(requested_backend) = session_store {
        let tx = ProfilesConfigTransaction::begin(&profiles_path)?;
        let mut latest = tx.load()?;
        latest.session_store.backend = match requested_backend {
            SessionStoreArg::File => SessionStoreBackendMode::File,
            SessionStoreArg::System => SessionStoreBackendMode::System,
        };
        tx.save(&latest)?;
    }

    Ok(LoginReport {
        ok: true,
        profile: profile_name,
        target: origin.canonical,
        method: if device {
            "device_login"
        } else {
            "native_oidc_loopback"
        },
        user_id: completed.session.user_id,
        display_name: completed.display_name,
        auth_method: completed.auth_method,
        expires_at: completed.session.expires_at,
        session_store_backend: store.mode().as_str().to_string(),
    })
}

/// Top-level handler for `holon [--profile NAME] whoami`.
pub async fn handle_whoami_command(
    config: &AppConfig,
    profile: Option<&str>,
    json_mode: bool,
) -> Result<()> {
    let mut io = TerminalInteraction;
    let resolver = SystemHostResolver;
    handle_whoami_command_with(config, profile, json_mode, &mut io, &resolver, None).await
}

pub async fn handle_whoami_command_with(
    config: &AppConfig,
    profile: Option<&str>,
    json_mode: bool,
    io: &mut dyn ProfileInteraction,
    resolver: &dyn HostResolver,
    custom_store: Option<ProfileSessionStore>,
) -> Result<()> {
    let profile_name = match profile {
        Some(raw) => normalize_profile_name(raw)?,
        None => LOCAL_PROFILE_NAME.to_string(),
    };
    let caller = ambient_tracing_caller()?;

    let report = if profile_name == LOCAL_PROFILE_NAME {
        let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller.clone())?;
        let me = client.current_user().await?;
        WhoamiReport {
            ok: me.ok,
            profile: LOCAL_PROFILE_NAME.to_string(),
            target: local_target_summary(config),
            user_id: me.user_id,
            display_name: me.display_name,
            auth_method: me.auth_method,
            credential_source: "local".to_string(),
            caller_agent_id: caller,
        }
    } else {
        let profiles_path = profiles_config_path(&config.home_dir);
        let mut doc = load_profiles_config_at(&profiles_path)?;
        let entry = doc
            .profiles
            .get(&profile_name)
            .cloned()
            .ok_or_else(|| anyhow!("profile `{profile_name}` was not found"))?;
        let origin = entry.normalized_origin()?;
        let target = evaluate_origin_transport(&origin, resolver).await?;
        let lan_confirmed = ensure_lan_http_confirmed_and_persist(
            &profiles_path,
            &profile_name,
            &mut doc,
            &entry,
            &target,
            io,
        )?;
        let store = match custom_store {
            Some(store) => store,
            None => resolve_session_store(&config.home_dir, &doc, None)?,
        };
        let cred_input =
            resolve_profile_credential_input(&config.home_dir, &profile_name, &entry, &store);
        fetch_remote_whoami(
            &profile_name,
            &origin,
            lan_confirmed,
            &cred_input,
            resolver,
            TUI_REMOTE_NETWORK_POLICY,
            caller.as_deref(),
        )
        .await?
    };

    if json_mode {
        print_json_value(&serde_json::to_value(report)?)?;
    } else {
        println!("Profile: {} ({})", report.profile, report.target);
        println!("  user_id: {}", report.user_id);
        if let Some(name) = report.display_name.as_deref() {
            println!("  display_name: {name}");
        }
        println!("  auth_method: {}", report.auth_method);
        println!("  credential_source: {}", report.credential_source);
        if let Some(caller) = report.caller_agent_id.as_deref() {
            println!("  caller_agent_id (tracing only): {caller}");
        }
    }
    Ok(())
}

/// Top-level handler for `holon [--profile NAME] logout`.
pub async fn handle_logout_command(
    config: &AppConfig,
    profile: Option<&str>,
    json_mode: bool,
) -> Result<()> {
    let mut io = TerminalInteraction;
    let resolver = SystemHostResolver;
    handle_logout_command_with(config, profile, json_mode, &mut io, &resolver, None).await
}

pub async fn handle_logout_command_with(
    config: &AppConfig,
    profile: Option<&str>,
    json_mode: bool,
    io: &mut dyn ProfileInteraction,
    resolver: &dyn HostResolver,
    custom_store: Option<ProfileSessionStore>,
) -> Result<()> {
    let profile_name = match profile {
        Some(raw) => normalize_profile_name(raw)?,
        None => LOCAL_PROFILE_NAME.to_string(),
    };
    let caller = ambient_tracing_caller()?;

    let report = if profile_name == LOCAL_PROFILE_NAME {
        LogoutReport {
            ok: true,
            profile: LOCAL_PROFILE_NAME.to_string(),
            target: local_target_summary(config),
            remote_revoke: LogoutStepReport {
                status: LogoutStepState::Skipped,
                detail: "built-in `local` uses local daemon trust, not a revocable remote session"
                    .into(),
            },
            local_clear: LogoutStepReport {
                status: LogoutStepState::AlreadyAbsent,
                detail: "no remote profile session stored for `local`".into(),
            },
            warning: None,
        }
    } else {
        let profiles_path = profiles_config_path(&config.home_dir);
        let doc = load_profiles_config_at(&profiles_path)?;
        let entry = doc
            .profiles
            .get(&profile_name)
            .cloned()
            .ok_or_else(|| anyhow!("profile `{profile_name}` was not found"))?;
        let origin = entry.normalized_origin()?;

        // Token mode: logout NEVER modifies or deletes static tokens in credentials.json.
        if let Some(cred) = entry.credential.as_deref() {
            LogoutReport {
                ok: true,
                profile: profile_name.clone(),
                target: origin.canonical.clone(),
                remote_revoke: LogoutStepReport {
                    status: LogoutStepState::Skipped,
                    detail: format!(
                        "profile `{profile_name}` uses static token credential `{cred}`; `logout` does not revoke or modify static tokens"
                    ),
                },
                local_clear: LogoutStepReport {
                    status: LogoutStepState::Skipped,
                    detail: format!(
                        "preserved static credential `{cred}` in credentials.json"
                    ),
                },
                warning: None,
            }
        } else {
            let store = match custom_store {
                Some(store) => store,
                None => resolve_session_store(&config.home_dir, &doc, None)?,
            };
            logout_remote_session(
                &profile_name,
                &origin,
                &entry.instance_id,
                entry.is_lan_http_confirmed_for_current_url(),
                &store,
                resolver,
                TUI_REMOTE_NETWORK_POLICY,
                caller.as_deref(),
            )
            .await?
        }
    };

    if let Some(warning) = report.warning.as_deref() {
        io.warn(&format!("Warning: {warning}"));
    }

    if json_mode {
        print_json_value(&serde_json::to_value(report)?)?;
    } else {
        println!("Logout `{}` ({})", report.profile, report.target);
        println!(
            "  remote_revoke: {:?} — {}",
            report.remote_revoke.status, report.remote_revoke.detail
        );
        println!(
            "  local_clear: {:?} — {}",
            report.local_clear.status, report.local_clear.detail
        );
    }
    Ok(())
}

/// Resolve a `LocalClient` for `holon --profile NAME tui` (when `NAME != local`).
/// Enforces transport security, auth discovery, credential/session policy, and performs handshake.
pub async fn build_remote_profile_client(
    config: &AppConfig,
    profile_name: &str,
) -> Result<LocalClient> {
    let mut io = TerminalInteraction;
    let resolver = Arc::new(SystemHostResolver);
    build_remote_profile_client_with(config, profile_name, &mut io, resolver, None).await
}

pub async fn build_remote_profile_client_with(
    config: &AppConfig,
    profile_name: &str,
    io: &mut dyn ProfileInteraction,
    resolver: Arc<dyn HostResolver>,
    custom_store: Option<ProfileSessionStore>,
) -> Result<LocalClient> {
    let profile_name = validate_mutable_profile_name(profile_name)?;
    let profiles_path = profiles_config_path(&config.home_dir);
    let mut doc = load_profiles_config_at(&profiles_path)?;
    let entry = doc
        .profiles
        .get(&profile_name)
        .cloned()
        .ok_or_else(|| anyhow!("profile `{profile_name}` was not found"))?;
    let origin = entry.normalized_origin()?;
    let target = evaluate_origin_transport(&origin, resolver.as_ref()).await?;
    let lan_confirmed = ensure_lan_http_confirmed_and_persist(
        &profiles_path,
        &profile_name,
        &mut doc,
        &entry,
        &target,
        io,
    )?;
    let store = match custom_store {
        Some(store) => store,
        None => resolve_session_store(&config.home_dir, &doc, None)?,
    };
    let cred_input =
        resolve_profile_credential_input(&config.home_dir, &profile_name, &entry, &store);
    let caller = ambient_tracing_caller()?;

    // Enforce auth discovery BEFORE sending any credential to the remote server.
    let discovery =
        discover_auth_method(&target, TUI_REMOTE_NETWORK_POLICY, caller.as_deref()).await?;
    validate_credential_against_discovery(&discovery, &cred_input, &origin)?;

    let auth = match cred_input {
        ProfileCredentialInput::None => RemoteProfileAuthConfig::Anonymous,
        ProfileCredentialInput::StaticToken { token, .. } => {
            RemoteProfileAuthConfig::StaticToken(token)
        }
        ProfileCredentialInput::Session(session) => RemoteProfileAuthConfig::Session {
            home_dir: config.home_dir.clone(),
            mode: store.mode(),
            store: Some(store),
            key: SessionLookupKey {
                profile: profile_name.clone(),
                origin: origin.canonical.clone(),
                profile_instance_id: entry.instance_id.clone(),
            },
            credential: session.credential,
        },
        ProfileCredentialInput::MissingCredential(reason)
        | ProfileCredentialInput::SessionStoreError(reason) => bail!("{reason}"),
    };

    let client = LocalClient::remote_profile(
        ConnectionConfig::from(config),
        RemoteProfileClientConfig::with_default_network(
            profile_name,
            origin,
            lan_confirmed,
            auth,
            resolver,
        ),
    )?
    .with_caller_agent_id(caller)?;
    client.handshake().await?;
    Ok(client)
}

/// Validate legacy direct `holon tui --connect <URL>` transport security and LAN HTTP confirmation.
pub async fn build_legacy_remote_tui_client(
    config: &AppConfig,
    connect: &str,
    token: String,
) -> Result<LocalClient> {
    let mut io = TerminalInteraction;
    let resolver = Arc::new(SystemHostResolver);
    build_legacy_remote_tui_client_with(config, connect, token, &mut io, resolver).await
}

pub async fn build_legacy_remote_tui_client_with(
    config: &AppConfig,
    connect: &str,
    token: String,
    io: &mut dyn ProfileInteraction,
    resolver: Arc<dyn HostResolver>,
) -> Result<LocalClient> {
    let origin = normalize_profile_origin(connect).context("invalid remote connect URL")?;
    let target = evaluate_origin_transport(&origin, resolver.as_ref()).await?;
    let lan_confirmed = confirm_lan_http_if_needed("direct-connect", &target, false, io)?;
    let caller = ambient_tracing_caller()?;
    let client = LocalClient::remote_with_policy(
        ConnectionConfig::from(config),
        origin.canonical,
        token,
        lan_confirmed,
        resolver,
    )?
    .with_caller_agent_id(caller)?;
    client.handshake().await?;
    Ok(client)
}

fn resolve_profile_credential_input(
    home_dir: &Path,
    profile_name: &str,
    entry: &ConnectionProfileEntry,
    store: &ProfileSessionStore,
) -> ProfileCredentialInput {
    if let Some(cred_name) = entry.credential.as_deref() {
        let store_path = credential_store_path(home_dir);
        let cred_store = match load_credential_store_at(&store_path) {
            Ok(store) => store,
            Err(error) => {
                return ProfileCredentialInput::MissingCredential(format!(
                    "failed to read credentials.json for profile `{profile_name}`: {error}"
                ));
            }
        };
        let profile = match cred_store.unbound_profile(cred_name) {
            Ok(Some(entry)) => entry,
            Ok(None) => {
                return ProfileCredentialInput::MissingCredential(format!(
                    "credential profile `{cred_name}` referenced by profile `{profile_name}` was not found in credentials.json"
                ));
            }
            Err(error) => {
                return ProfileCredentialInput::MissingCredential(format!(
                    "credential profile `{cred_name}` cannot be used for profile `{profile_name}`: {error}"
                ));
            }
        };
        let token = profile.material.trim().to_string();
        if token.is_empty() {
            return ProfileCredentialInput::MissingCredential(format!(
                "credential profile `{cred_name}` has empty token material"
            ));
        }
        return ProfileCredentialInput::StaticToken {
            credential_profile: cred_name.to_string(),
            token,
        };
    }

    let lookup = SessionLookupKey {
        profile: profile_name.to_string(),
        origin: entry.url.clone(),
        profile_instance_id: entry.instance_id.clone(),
    };
    match store.load_matching(&lookup) {
        Ok(Some(session)) => ProfileCredentialInput::Session(session),
        Ok(None) => ProfileCredentialInput::None,
        Err(error) => ProfileCredentialInput::SessionStoreError(error.to_string()),
    }
}

fn confirm_lan_http_if_needed(
    profile_name: &str,
    target: &ValidatedTarget,
    already_confirmed: bool,
    io: &mut dyn ProfileInteraction,
) -> Result<bool> {
    if target.kind != TargetTransportKind::LanHttp {
        return Ok(false);
    }
    if already_confirmed {
        return Ok(true);
    }
    io.warn(&format_lan_http_warning(&target.origin, &target.resolved));
    if !io.is_interactive() {
        enforce_lan_http_confirmation(target, false)?;
    }
    let accepted = io.confirm(&format!(
        "Allow plaintext LAN HTTP for profile `{profile_name}` at {}? [y/N]: ",
        target.origin
    ))?;
    if !accepted {
        bail!(
            "refused plaintext LAN HTTP for profile `{profile_name}` at {} (not confirmed)",
            target.origin
        );
    }
    Ok(true)
}

fn ensure_lan_http_confirmed_and_persist(
    profiles_path: &PathBuf,
    profile_name: &str,
    doc: &mut ProfilesConfigFile,
    entry: &ConnectionProfileEntry,
    target: &ValidatedTarget,
    io: &mut dyn ProfileInteraction,
) -> Result<bool> {
    if target.kind != TargetTransportKind::LanHttp {
        return Ok(false);
    }
    if entry.is_lan_http_confirmed_for_current_url() {
        return Ok(true);
    }
    let confirmed = confirm_lan_http_if_needed(profile_name, target, false, io)?;
    if confirmed {
        let tx = ProfilesConfigTransaction::begin(profiles_path)?;
        let mut latest = tx.load()?;
        if let Some(record) = latest.profiles.get_mut(profile_name) {
            if record.url == entry.url {
                record.confirm_lan_http_for_current_url();
                tx.save(&latest)?;
                *doc = latest;
            }
        }
    }
    Ok(confirmed)
}

fn credential_profile_exists(home_dir: &Path, credential_name: &str) -> bool {
    let path = credential_store_path(home_dir);
    load_credential_store_at(&path).is_ok_and(|store| {
        store
            .unbound_profile(credential_name)
            .ok()
            .flatten()
            .is_some_and(|entry| !entry.material.trim().is_empty())
    })
}

fn inspect_session_status_offline(
    store: &ProfileSessionStore,
    profile_name: &str,
    entry: &ConnectionProfileEntry,
) -> String {
    inspect_session_detail_offline(store, profile_name, entry).0
}

fn inspect_session_detail_offline(
    store: &ProfileSessionStore,
    profile_name: &str,
    entry: &ConnectionProfileEntry,
) -> (String, Option<StoredProfileSession>) {
    if entry.credential.is_some() {
        return ("not_used_static_token".into(), None);
    }
    let lookup = SessionLookupKey {
        profile: profile_name.to_string(),
        origin: entry.url.clone(),
        profile_instance_id: entry.instance_id.clone(),
    };
    match store.load_matching(&lookup) {
        Ok(Some(session)) => ("present".into(), Some(session)),
        Ok(None) => ("none".into(), None),
        Err(error) if error.downcast_ref::<SessionStoreError>().is_some() => {
            ("store_unavailable".into(), None)
        }
        Err(_) => ("error".into(), None),
    }
}

fn local_target_summary(config: &AppConfig) -> String {
    format!(
        "local (socket: {}, http: {})",
        config.socket_path.display(),
        config.http_addr
    )
}

fn print_profile_check_report(report: &ProfileCheckReport) {
    println!(
        "Profile check `{}` ({}): {}",
        report.profile,
        report.target,
        if report.ok { "OK" } else { "FAILED" }
    );
    println!(
        "  connectivity: {:?} — {}",
        report.connectivity.status, report.connectivity.detail
    );
    println!(
        "  auth_discovery: {:?} — {}",
        report.auth_discovery.state, report.auth_discovery.detail
    );
    println!(
        "  auth: {:?} (source={}) — {}",
        report.auth.status, report.auth.credential_source, report.auth.detail
    );
    if let Some(user_id) = report.auth.user_id.as_deref() {
        println!("    user_id: {user_id}");
    }
    if let Some(auth_method) = report.auth.auth_method.as_deref() {
        println!("    auth_method: {auth_method}");
    }
    println!(
        "  capabilities: {:?} — {}",
        report.capabilities.status, report.capabilities.detail
    );
    if report.connectivity.status == CheckState::Ok
        && report.auth.status == CheckState::Ok
        && !report.capabilities.missing_required.is_empty()
    {
        println!(
            "    missing_required: {}",
            report.capabilities.missing_required.join(", ")
        );
    }
}

fn print_json_value(value: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[cfg(test)]
mod tests;
