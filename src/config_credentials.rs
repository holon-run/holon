use anyhow::{anyhow, bail, Context, Result};
use holon::{
    cli::ConfigCredentialCommands,
    client::{
        local_config::LocalConfigClient,
        wire::{RuntimeConfigReloadState, SetRuntimeCredentialRequest},
        ConnectionConfig,
    },
    config::{
        credential_store_path, list_credential_profiles_at, normalize_credential_profile_fields,
        remove_credential_profile_at, write_credential_profile_at, CredentialKind,
        CredentialProfileFile,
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
            home_dir: home,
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
            headers,
        } => {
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
                }
            };
            let entry = build_profile(kind, input)?;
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
            "fields" | "headers" | "material" | "username" | "password"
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

fn build_profile(kind: CredentialKind, mut input: ProfileInput) -> Result<CredentialProfileFile> {
    let mut material = input.material.take().unwrap_or_default();
    super::trim_trailing_newlines(&mut material);
    let profile = normalize_credential_profile_fields(CredentialProfileFile {
        kind,
        material,
        username: input.username,
        password: input.password,
        fields: input.fields,
        headers: input.headers,
        oauth: None,
    })?;
    if !profile.is_configured() {
        bail!("credential profile must have non-empty material or fields");
    }
    Ok(profile)
}
