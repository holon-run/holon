use anyhow::{anyhow, bail, Context, Result};
use holon::{
    cli::ConfigCredentialCommands,
    config::{
        list_credential_profiles_at, remove_credential_profile_at, set_credential_profile_at,
        write_credential_profile_at, CredentialKind, CredentialProfileFile,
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
            remove_credential_profile_at(&path, &profile)?
        }
    };
    super::print_json(&json!({ "applied_via": "offline_store", "credential": status }))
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
    if input.fields.keys().any(|key| {
        key.is_empty()
            || key.chars().any(|c| c.is_control() || c.is_whitespace())
            || key.contains(['{', '}'])
    }) {
        bail!("invalid credential field name");
    }
    let mut normalized_headers = BTreeMap::new();
    for (name, value) in input.headers {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| anyhow!("invalid credential header name"))?;
        reqwest::header::HeaderValue::from_str(&value)
            .map_err(|_| anyhow!("invalid credential header template"))?;
        if normalized_headers
            .insert(name.as_str().to_string(), value)
            .is_some()
        {
            bail!("duplicate credential header name");
        }
    }
    Ok(CredentialProfileFile {
        kind,
        material,
        username: input.username,
        password: input.password,
        fields: input.fields,
        headers: normalized_headers,
        oauth: None,
    })
}
