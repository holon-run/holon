use anyhow::{anyhow, bail, Context, Result};
use holon::{
    cli::ConfigCredentialCommands,
    client::{
        local_config::LocalConfigClient,
        wire::{RuntimeConfigReloadState, SetRuntimeCredentialRequest},
        ConnectionConfig,
    },
    config::{
        credential_store_path, http_auth_templates, list_credential_profiles_at,
        normalize_credential_profile_fields, remove_credential_profile_at, validate_bound_profile,
        write_credential_profile_at, CredentialKind, CredentialProfileFile, HttpConnectorAuth,
        HttpCredentialBinding,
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

pub(super) async fn handle(offline: bool, command: ConfigCredentialCommands) -> Result<()> {
    let caller = super::control_caller()?;
    let home = super::credential_home()?;
    let path = credential_store_path(&home);
    if let ConfigCredentialCommands::Oauth { command } = command {
        if offline {
            bail!("--offline is not supported for OAuth");
        }
        if caller.is_some() {
            bail!("holon config credentials oauth is a local operator-only command");
        }
        return oauth::handle(&path, command).await;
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
            headers,
        } => {
            let kind = CredentialKind::parse(&kind)?;
            let package = if let Some(spec) = package {
                if !offline
                    || caller.is_some()
                    || !fields_json_stdin
                    || std::io::stdin().is_terminal()
                {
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
                if !offline || caller.is_some() || std::io::stdin().is_terminal() {
                    bail!(
                        "HTTP binding requires local --offline mode and piped --fields-json-stdin"
                    );
                }
                confirm_binding(&profile, binding)?;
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
    mut input: ProfileInput,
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
    input.http_binding = Some(binding);
    let profile = build_profile(kind, input)?;
    lock.validate_credential(Some(&profile))?;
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
        validate_bound_profile(&profile, binding)?;
    }
    if !profile.is_configured() {
        bail!("credential profile must have non-empty material or fields");
    }
    Ok(profile)
}

// Keep the host decision on a separate channel from the secret input.
fn confirm_binding(profile: &str, binding: &HttpCredentialBinding) -> Result<()> {
    let tty = if cfg!(windows) { "CONIN$" } else { "/dev/tty" };
    let input = std::fs::File::open(tty).context("HTTP binding requires a controlling terminal")?;
    let output = if cfg!(windows) { "CONOUT$" } else { tty };
    let terminal = std::fs::OpenOptions::new().write(true).open(output)?;
    if !input.is_terminal() || !terminal.is_terminal() {
        bail!("HTTP binding requires a controlling terminal");
    }
    prompt_binding(profile, binding, std::io::BufReader::new(input), terminal)
}

fn prompt_binding(
    profile: &str,
    binding: &HttpCredentialBinding,
    mut input: impl std::io::BufRead,
    mut output: impl Write,
) -> Result<()> {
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
    writeln!(
        output,
        "Bind credential profile {profile:?} to {:?} ({url})?",
        binding.target
    )?;
    match &binding.auth {
        HttpConnectorAuth::Basic {} => writeln!(output, "Authorization: Basic")?,
        HttpConnectorAuth::Bearer {} => writeln!(output, "Authorization: Bearer")?,
        HttpConnectorAuth::Headers { headers, .. } => {
            for h in headers {
                writeln!(output, "{}: {}", h.name, h.template)?;
            }
        }
        HttpConnectorAuth::None {} => bail!("anonymous auth does not use a credential profile"),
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
mod tests {
    use super::*;

    #[test]
    fn package_values_use_only_the_installed_mapping_and_require_confirmation() -> Result<()> {
        let lock = serde_json::from_value(json!({
            "schema":1,"id":"example","version":"1.0.0","source":"official",
            "origin":"https://catalog.example.test","name":"Example","summary":"Example",
            "protocol":"openapi3","base_url":"https://api.example.test/v1",
            "auth_type":"headers","auth":{"type":"headers",
                "fields":[{"name":"clientId","sensitive":true},{"name":"clientSecret","sensitive":true}],
                "headers":[{"name":"X-Client-Id","template":"{{clientId}}"},
                    {"name":"X-Client-Secret","template":"{{clientSecret}}"}]},
            "files":[],"capabilities":[],"installed_at":"2026-01-01T00:00:00Z"
        }))?;
        let build = |payload: Value| {
            build_package_profile(
                CredentialKind::ApiKey,
                read_profile_json(payload.to_string().as_bytes())?,
                &lock,
            )
        };
        let values = json!({"fields":{"clientId":"fixture-id","clientSecret":"fixture-private"}});
        let entry = build(values.clone())?;
        let binding = entry.http_binding.as_ref().unwrap();
        let mut output = vec![];
        assert!(prompt_binding("test", binding, &b"no\n"[..], &mut output).is_err());
        prompt_binding("test", binding, &b"yes\n"[..], &mut output)?;
        let output = String::from_utf8(output)?;
        for expected in [
            "https://api.example.test/v1",
            "X-Client-Id",
            "X-Client-Secret",
        ] {
            assert!(output.contains(expected));
        }
        assert!(!output.contains("fixture-"));
        let mut override_mapping = values;
        override_mapping["http_binding"] = serde_json::to_value(binding)?;
        for invalid in [
            override_mapping,
            json!({"fields":{"clientId":"fixture-private"}}),
        ] {
            let error = build(invalid).err().unwrap();
            assert!(!format!("{error:#}").contains("fixture-"));
        }
        Ok(())
    }

    #[test]
    fn http_confirmation_uses_only_validated_metadata() -> Result<()> {
        let payload = json!({
            "fields":{"appKey":"fixture-private"},
            "http_binding":{"target":"https://api.example.test/v1","auth":{
                "type":"headers","fields":[{"name":"appKey","sensitive":true}],
                "headers":[{"name":"X-App-Key","template":"{{appKey}}"}]
            }}
        })
        .to_string();
        let entry = build_profile(
            CredentialKind::ApiKey,
            read_profile_json(payload.as_bytes())?,
        )?;
        assert_eq!(entry.headers["x-app-key"], "{{appKey}}");
        let binding = entry.http_binding.unwrap();
        for answer in ["no", "yes"] {
            let mut output = vec![];
            let result = prompt_binding("fixture", &binding, answer.as_bytes(), &mut output);
            assert_eq!(result.is_ok(), answer == "yes");
            let prompt = String::from_utf8(output)?;
            assert!(prompt.contains("https://api.example.test/v1"));
            assert!(prompt.contains("X-App-Key: {{appKey}}"));
            assert!(!prompt.contains("fixture-private"));
        }
        let changed = payload.replace("{{appKey}}", "{{refresh_token}}");
        assert!(build_profile(
            CredentialKind::ApiKey,
            read_profile_json(changed.as_bytes())?
        )
        .is_err());
        Ok(())
    }
}
