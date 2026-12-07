use anyhow::{anyhow, bail, Context, Result};
use holon::{
    cli::ConfigCredentialCommands,
    client::{local_config::LocalConfigClient, wire::SetRuntimeCredentialRequest},
    config::{
        list_credential_profiles_at, normalize_credential_profile_fields,
        remove_credential_profile_at, set_credential_profile_at, write_credential_profile_at,
        CredentialKind, CredentialProfileFile,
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

pub(super) async fn handle(command: ConfigCredentialCommands) -> Result<()> {
    if super::cli_invocation_context()?.is_some() {
        bail!("holon config credentials is a local operator-only command");
    }
    let path = super::credentials_file_path();
    let status = match command {
        ConfigCredentialCommands::Oauth { command } => return oauth::handle(&path, command).await,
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
            if let Some(client) = local_credential_client().await? {
                let response = client
                    .set_runtime_credential(
                        &profile,
                        &SetRuntimeCredentialRequest {
                            kind: kind.as_str().into(),
                            material: entry.material,
                            username: entry.username,
                            password: entry.password,
                            fields: entry.fields,
                            headers: entry.headers,
                        },
                    )
                    .await?;
                return super::print_json(&json!({
                    "applied_via": "daemon_api",
                    "credential": response.profile,
                    "reload_generation": response.reload_generation,
                }));
            }
            write_credential_profile_at(&path, &profile, entry)?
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
            set_credential_profile_at(&path, &profile, CredentialKind::BearerToken, token)?
        }
        ConfigCredentialCommands::List => {
            return super::print_json(&serde_json::to_value(list_credential_profiles_at(&path)?)?);
        }
        ConfigCredentialCommands::Remove { profile } => {
            if let Some(client) = local_credential_client().await? {
                let response = client.remove_runtime_credential(&profile).await?;
                return super::print_json(&json!({
                    "applied_via": "daemon_api",
                    "credential": response.profile,
                    "reload_generation": response.reload_generation,
                }));
            }
            remove_credential_profile_at(&path, &profile)?
        }
    };
    super::print_json(&json!({ "applied_via": "offline_store", "credential": status }))
}

async fn local_credential_client() -> Result<Option<LocalConfigClient>> {
    let Some((client, daemon)) = super::local_runtime_config().await? else {
        return Ok(None);
    };
    if daemon.config_file_path != super::config_file_path() {
        bail!("local daemon configuration path does not match the selected credential store");
    }
    Ok(Some(client))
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
    normalize_credential_profile_fields(CredentialProfileFile {
        kind,
        material,
        username: input.username,
        password: input.password,
        fields: input.fields,
        headers: input.headers,
        oauth: None,
    })
}
