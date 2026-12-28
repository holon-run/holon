use anyhow::{anyhow, bail, Context, Result};
use holon::{
    cli::ConfigCredentialCommands,
    client::{
        local_config::LocalConfigClient,
        wire::{RuntimeConfigReloadState, SetRuntimeCredentialRequest},
        ConnectionConfig, LocalClient,
    },
    config::{
        credential_store_path, http_auth_templates, list_credential_profiles_at,
        normalize_credential_profile_fields, normalize_credential_profile_id,
        remove_credential_profile_at, validate_bound_profile, write_credential_profile_at,
        CredentialKind, CredentialProfileFile, HttpConnectorAuth, HttpCredentialBinding,
    },
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{IsTerminal, Write},
    process::Stdio,
};

mod oauth;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ProfileInput {
    material: Option<String>,
    username: Option<String>,
    password: Option<String>,
    fields: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    http_binding: Option<HttpCredentialBinding>,
}

pub(super) async fn handle(
    remote_client: Option<LocalClient>,
    offline: bool,
    command: ConfigCredentialCommands,
) -> Result<()> {
    let caller = super::control_caller()?;
    if let Some(remote_client) = remote_client {
        if offline {
            bail!("--offline is not supported with a remote `--profile`");
        }
        return handle_remote(
            remote_client.with_caller_agent_id(caller.clone())?,
            caller,
            command,
        )
        .await;
    }
    let home = super::credential_home()?;
    let path = credential_store_path(&home);
    if let ConfigCredentialCommands::Oauth { command } = command {
        if offline {
            bail!("--offline is not supported for OAuth");
        }
        return oauth::handle(&path, caller.as_deref(), command).await;
    }
    let _lease;
    let client = if offline {
        _lease = super::credential_maintenance_lease().context(
            "offline credentials require exclusive ownership; stop the local daemon first",
        )?;
        None
    } else {
        // AppConfig loads credentials, which are exclusively the daemon's concern here.
        let http = std::env::var_os("HOLON_HTTP_ADDR");
        let config = ConnectionConfig {
            socket_path: std::env::var_os("HOLON_SOCKET_PATH")
                .map(Into::into)
                .unwrap_or_else(|| home.join("run/holon.sock")),
            http_addr: "127.0.0.1:7878".into(),
            control_token: std::env::var("HOLON_CONTROL_TOKEN").ok(),
            default_agent_id: String::new(),
            home_dir: home.clone(),
        };
        Some(LocalConfigClient::credentials(config, std::env::var_os("HOLON_HOME").is_some(), http.as_deref(), caller.clone()).await
            .context("credentials require the local daemon; start it or explicitly use --offline with the daemon stopped")?)
    };
    let (profile, entry) = match command {
        ConfigCredentialCommands::Oauth { .. } => unreachable!(),
        ConfigCredentialCommands::Set {
            profile,
            kind,
            stdin,
            material,
            username,
            password,
            fields,
            fields_json_stdin,
            package,
            confirm_binding,
            headers,
        } => {
            let profile = normalize_credential_profile_id(&profile)?;
            let kind = CredentialKind::parse(&kind)?;

            let package = if let Some(spec) = package {
                if !offline || !fields_json_stdin || std::io::stdin().is_terminal() {
                    bail!("package binding requires local --offline mode and piped --fields-json-stdin");
                }
                let (id, version) = spec
                    .split_once('@')
                    .context("--package expects ID@VERSION")?;
                let package = holon::mcp::packages::load_package(
                    &home,
                    holon::config::ConnectorPackageSource::Official,
                    id,
                    version,
                )?;
                if !package.lock.is_openapi() {
                    bail!("--package requires an OpenAPI package with basic or headers authentication");
                }
                holon::mcp::packages::load_package_document(&package).await?;
                Some(package.lock)
            } else {
                None
            };
            let input = if fields_json_stdin {
                read_profile_json(std::io::stdin().lock())?
            } else {
                let material = if stdin {
                    if std::io::stdin().is_terminal() {
                        eprint!("Enter credential material and press Enter: ");
                        std::io::stderr().flush()?;
                    }
                    let mut value = String::new();
                    std::io::stdin()
                        .read_line(&mut value)
                        .context("could not read credential material")?;
                    Some(value)
                } else {
                    material
                };
                ProfileInput {
                    material,
                    username,
                    password,
                    fields: key_value_pairs(fields, "--field")?,
                    headers: key_value_pairs(headers, "--header")?,
                    http_binding: None,
                }
            };
            let entry = match package {
                Some(lock) => build_package_profile(kind, input, &lock)?,
                None => build_profile(kind, input)?,
            };
            if let Some(binding) = &entry.http_binding {
                if !offline || !fields_json_stdin || std::io::stdin().is_terminal() {
                    bail!(
                        "HTTP binding requires local --offline mode and piped --fields-json-stdin"
                    );
                }
                let url = validate_binding(binding)?;
                if confirm_binding {
                    tracing::debug!(
                        ?caller,
                        %profile,
                        target = %url,
                        confirm_binding = true,
                        "HTTP credential binding confirmed non-interactively"
                    );
                } else {
                    confirm_binding_interactive(&profile, binding, kind)?;
                }
            }
            (profile, Some(entry))
        }
        ConfigCredentialCommands::Import {
            profile,
            from,
            hostname,
        } => {
            if from != "gh" {
                bail!("unsupported credential import source");
            }
            if hostname.is_empty()
                || !hostname
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                || hostname.starts_with(['-', '.'])
            {
                bail!("invalid GitHub hostname");
            }
            let output = tokio::process::Command::new("gh")
                .args(["auth", "token", "--hostname", &hostname])
                .stdin(Stdio::null())
                .output()
                .await
                .context("could not run GitHub CLI")?;
            if !output.status.success() {
                bail!(
                    "GitHub CLI token import failed; verify authentication for the requested host"
                );
            }
            let mut token = String::from_utf8(output.stdout)
                .map_err(|_| anyhow!("GitHub CLI returned invalid token output"))?;
            super::trim_trailing_newlines(&mut token);
            if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
                bail!("GitHub CLI returned invalid token output");
            }
            (
                profile,
                Some(build_profile(
                    CredentialKind::BearerToken,
                    ProfileInput {
                        material: Some(token),
                        ..Default::default()
                    },
                )?),
            )
        }
        ConfigCredentialCommands::List => {
            let profiles = match client {
                Some(client) => client.list_runtime_credentials().await?,
                None => list_credential_profiles_at(&path)?,
            };
            tracing::debug!(
                ?caller,
                offline,
                count = profiles.len(),
                "credential profiles listed"
            );
            return super::print_json(&serde_json::to_value(profiles)?);
        }
        ConfigCredentialCommands::Remove { profile } => (profile, None),
    };
    let operation = if entry.is_some() { "put" } else { "delete" };
    tracing::debug!(?caller, offline, operation, %profile, "credential mutation");
    let Some(client) = client else {
        let status = match entry {
            Some(entry) => write_credential_profile_at(&path, &profile, entry)?,
            None => remove_credential_profile_at(&path, &profile)?,
        };
        return super::print_json(&json!({"applied_via":"offline_store", "credential":status}));
    };
    let response = match entry {
        Some(entry) => {
            client
                .set_runtime_credential(
                    &profile,
                    &SetRuntimeCredentialRequest {
                        kind: entry.kind.as_str().into(),
                        material: entry.material,
                        username: entry.username,
                        password: entry.password,
                        fields: entry.fields,
                        headers: entry.headers,
                    },
                )
                .await?
        }
        None => client.remove_runtime_credential(&profile).await?,
    };
    let generation = response.reload_generation;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let reload = client.credential_runtime().await.context("credential committed; reload outcome unknown")?.reload;
            if reload.completed_generation >= generation {return Ok::<_,anyhow::Error>(());}
            if reload.state == RuntimeConfigReloadState::Failed && reload.requested_generation >= generation {
                bail!("credential committed but not applied: runtime reload failed (generation {generation})");
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }).await.context("credential committed; reload still pending")??;
    super::print_json(
        &json!({"applied_via":"daemon_api", "credential":response.profile,"reload_generation":generation}),
    )
}

async fn handle_remote(
    client: LocalClient,
    caller: Option<String>,
    command: ConfigCredentialCommands,
) -> Result<()> {
    let (profile, entry) = match command {
        ConfigCredentialCommands::Oauth { .. } => {
            bail!("OAuth credential management is local-only and not supported with a remote `--profile`")
        }
        ConfigCredentialCommands::Import { .. } => {
            bail!("`config credentials import` reads local `gh` credentials and is not supported with a remote `--profile`")
        }
        ConfigCredentialCommands::List => {
            let profiles = client.list_runtime_credentials().await?;
            tracing::debug!(
                ?caller,
                remote = true,
                count = profiles.len(),
                "remote credential profiles listed"
            );
            return super::print_json(&serde_json::to_value(profiles)?);
        }
        ConfigCredentialCommands::Remove { profile } => (profile, None),
        ConfigCredentialCommands::Set {
            profile,
            kind,
            stdin,
            material,
            username,
            password,
            fields,
            fields_json_stdin,
            package,
            confirm_binding: _,
            headers,
        } => {
            if package.is_some() {
                bail!("`--package` credential binding requires local `--offline` mode");
            }
            let profile = normalize_credential_profile_id(&profile)?;
            let kind = CredentialKind::parse(&kind)?;
            let input = if fields_json_stdin {
                read_profile_json(std::io::stdin().lock())?
            } else {
                let material = if stdin {
                    if std::io::stdin().is_terminal() {
                        eprint!("Enter credential material and press Enter: ");
                        std::io::stderr().flush()?;
                    }
                    let mut value = String::new();
                    std::io::stdin()
                        .read_line(&mut value)
                        .context("could not read credential material")?;
                    Some(value)
                } else {
                    material
                };
                ProfileInput {
                    material,
                    username,
                    password,
                    fields: key_value_pairs(fields, "--field")?,
                    headers: key_value_pairs(headers, "--header")?,
                    http_binding: None,
                }
            };
            let entry = build_profile(kind, input)?;
            if entry.http_binding.is_some() {
                bail!("HTTP binding requires local `--offline` mode and is not supported remotely");
            }
            (profile, Some(entry))
        }
    };

    let operation = if entry.is_some() { "put" } else { "delete" };
    tracing::debug!(?caller, remote = true, operation, %profile, "remote credential mutation");
    let response = match entry {
        Some(entry) => {
            client
                .set_runtime_credential(
                    &profile,
                    &SetRuntimeCredentialRequest {
                        kind: entry.kind.as_str().into(),
                        material: entry.material,
                        username: entry.username,
                        password: entry.password,
                        fields: entry.fields,
                        headers: entry.headers,
                    },
                )
                .await?
        }
        None => client.remove_runtime_credential(&profile).await?,
    };
    let generation = response.reload_generation;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let reload = client
                .runtime_config()
                .await
                .context("credential committed; reload outcome unknown")?
                .reload;
            if reload.completed_generation >= generation {
                return Ok::<_, anyhow::Error>(());
            }
            if reload.state == RuntimeConfigReloadState::Failed
                && reload.requested_generation >= generation
            {
                bail!(
                    "credential committed but not applied: runtime reload failed (generation {generation})"
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .context("credential committed; reload still pending")??;
    super::print_json(
        &json!({"applied_via":"daemon_api", "credential":response.profile, "reload_generation":generation}),
    )
}

fn read_profile_json(reader: impl std::io::Read) -> Result<ProfileInput> {
    let mut error =
        || anyhow!("--fields-json-stdin expects a JSON object with string credential values");
    let value: Value = serde_json::from_reader(reader).map_err(|_| error())?;
    let object = value.as_object().ok_or_else(&mut error)?;
    if object.keys().any(|key| {
        matches!(
            key.as_str(),
            "fields" | "headers" | "material" | "username" | "password" | "http_binding"
        )
    }) {
        serde_json::from_value(value).map_err(|_| error())
    } else {
        let fields = serde_json::from_value(value).map_err(|_| error())?;
        Ok(ProfileInput {
            fields,
            ..Default::default()
        })
    }
}

fn key_value_pairs(values: Vec<String>, flag: &str) -> Result<BTreeMap<String, String>> {
    let mut items = BTreeMap::new();
    for pair in values {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| anyhow!("{flag} requires NAME=VALUE"))?;
        if items.insert(key.to_string(), value.to_string()).is_some() {
            bail!("{flag} contains a duplicate name");
        }
    }
    Ok(items)
}

fn build_package_profile(
    kind: CredentialKind,
    input: ProfileInput,
    lock: &holon::mcp::packages::PackageLock,
) -> Result<CredentialProfileFile> {
    if input.http_binding.is_some() || !input.headers.is_empty() || input.material.is_some() {
        bail!("provide only the credential values requested by the package");
    }
    let binding = lock.credential_binding()?;
    if !matches!(
        binding.auth,
        HttpConnectorAuth::Basic {} | HttpConnectorAuth::Headers { .. }
    ) {
        bail!("--package requires a basic or headers declaration");
    }
    validate_binding(&binding)?;
    let profile = build_profile(kind, input)?;
    lock.validate_credential(Some(&profile))?;
    let display = lock.http_auth().context("missing HTTP declaration")?;
    eprintln!("{} ({})", display.target, display.auth_type);
    for header in display.headers {
        eprintln!("{}: {}", header.name, header.template);
    }
    Ok(profile)
}

fn build_profile(kind: CredentialKind, mut input: ProfileInput) -> Result<CredentialProfileFile> {
    if let Some(binding) = &input.http_binding {
        if !input.headers.is_empty() {
            bail!("provide only the confirmed HTTP mapping, not additional headers");
        }
        input.headers = http_auth_templates(&binding.auth)?;
    }
    let mut material = input.material.take().unwrap_or_default();
    super::trim_trailing_newlines(&mut material);
    let profile = normalize_credential_profile_fields(CredentialProfileFile {
        kind,
        material,
        username: input.username,
        password: input.password,
        fields: input.fields,
        headers: input.headers,
        http_binding: input.http_binding,
        oauth: None,
    })?;
    if let Some(binding) = &profile.http_binding {
        validate_binding(binding)?;
        validate_bound_profile(&profile, binding)?;
    }
    if !profile.is_configured() {
        bail!("credential profile must have non-empty material or fields");
    }
    Ok(profile)
}

fn validate_binding(binding: &HttpCredentialBinding) -> Result<url::Url> {
    let url =
        url::Url::parse(&binding.target).map_err(|_| anyhow!("invalid HTTP binding target"))?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !binding.target.bytes().all(|c| c.is_ascii_graphic())
    {
        bail!("invalid HTTP binding target");
    }
    if matches!(binding.auth, HttpConnectorAuth::None {}) {
        bail!("anonymous auth does not use a credential profile");
    }
    Ok(url)
}

fn no_tty_binding_error(profile: &str, url: &url::Url, kind: CredentialKind) -> anyhow::Error {
    anyhow!(
        "HTTP binding requires a controlling terminal to confirm profile {profile:?} for {url}; \
         verify the profile, target, and field mapping, then retry non-interactively with: \
         holon config credentials --offline set {profile} --kind {} --fields-json-stdin --confirm-binding",
        kind.as_str()
    )
}

// Keep interactive confirmation on a separate channel from piped secret input.
fn confirm_binding_interactive(
    profile: &str,
    binding: &HttpCredentialBinding,
    kind: CredentialKind,
) -> Result<()> {
    let url = validate_binding(binding)?;
    let tty = if cfg!(windows) { "CONIN$" } else { "/dev/tty" };
    let output_path = if cfg!(windows) { "CONOUT$" } else { tty };
    let input = std::fs::File::open(tty).map_err(|_| no_tty_binding_error(profile, &url, kind))?;
    let terminal = std::fs::OpenOptions::new()
        .write(true)
        .open(output_path)
        .map_err(|_| no_tty_binding_error(profile, &url, kind))?;
    if !input.is_terminal() || !terminal.is_terminal() {
        return Err(no_tty_binding_error(profile, &url, kind));
    }
    prompt_binding(profile, binding, std::io::BufReader::new(input), terminal)
}

fn prompt_binding(
    profile: &str,
    binding: &HttpCredentialBinding,
    mut input: impl std::io::BufRead,
    mut output: impl Write,
) -> Result<()> {
    let url = validate_binding(binding)?;
    writeln!(
        output,
        "Bind credential profile {profile:?} to {:?} ({url})?",
        binding.target
    )?;
    match &binding.auth {
        HttpConnectorAuth::Basic {} => writeln!(output, "Authorization: Basic")?,
        HttpConnectorAuth::Bearer {} => writeln!(output, "Authorization: Bearer")?,
        HttpConnectorAuth::OAuth {} => {
            writeln!(output, "Authorization: Bearer (OAuth access token)")?
        }
        HttpConnectorAuth::Headers { headers, .. } => {
            for h in headers {
                writeln!(output, "{}: {}", h.name, h.template)?;
            }
        }
        HttpConnectorAuth::None {} => unreachable!("validate_binding rejects anonymous auth"),
    }
    write!(output, "Type yes to confirm this target and mapping: ")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    if answer.trim() != "yes" {
        bail!("HTTP credential binding cancelled");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
