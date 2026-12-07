use anyhow::{anyhow, bail, Result};
use holon::{
    cli::{ConfigConnectorCommands, ConnectorSessionScope},
    config::{
        credential_store_path, load_credential_store_at, load_persisted_config_at,
        normalize_credential_profile_id, validate_http_connector_credential_profile,
        McpAgentGrantConfigFile, McpConfigFile, McpEventGrantConfigFile, McpInstallationConfigFile,
        McpSessionScope, McpTransportConfigFile, PersistedConfigTransaction,
    },
    mcp::schema,
    types::ids::validate_agent_id_format,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) async fn handle(command: ConfigConnectorCommands) -> Result<()> {
    if super::cli_invocation_context()?.is_some() {
        bail!("holon config mcp is a local operator-only command");
    }
    let path = super::config_file_path();
    let home = path
        .parent()
        .ok_or_else(|| anyhow!("invalid config path"))?;
    let response = match command {
        ConfigConnectorCommands::List => {
            let mcp = load_persisted_config_at(&path)?.connectors;
            let installations: Vec<_> = mcp
                .installations
                .iter()
                .map(|(id, installation)| installation_summary(id, installation))
                .collect();
            json!({ "installations": installations })
        }
        ConfigConnectorCommands::Show {
            connector_id: installation_id,
        } => {
            let mcp = load_persisted_config_at(&path)?.connectors;
            let installation = get_installation(&mcp, &installation_id)?;
            let grants: Vec<_> = mcp
                .grants
                .iter()
                .filter(|grant| grant.connector_id == installation_id)
                .map(grant_summary)
                .collect();
            json!({
                "installation": installation_summary(&installation_id, installation),
                "grants": grants,
            })
        }
        ConfigConnectorCommands::Sync {
            connector_id: installation_id,
        } => {
            let mcp = load_persisted_config_at(&path)?.connectors;
            let chosen = match installation_id.as_deref() {
                Some(id) => {
                    let installation = get_installation(&mcp, id)?;
                    if !installation.enabled {
                        bail!("MCP installation '{id}' is disabled");
                    }
                    vec![(id, installation)]
                }
                None => mcp
                    .installations
                    .iter()
                    .filter(|(_, installation)| installation.enabled)
                    .map(|(id, installation)| (id.as_str(), installation))
                    .collect(),
            };
            let mut rows = Vec::new();
            for (id, installation) in chosen {
                let row = match schema::sync_installation(home, id, installation).await {
                    Ok(skipped) if !skipped.is_empty() => {
                        json!({ "installation_id": id, "synced": true, "skipped_operations": skipped })
                    }
                    Ok(_) => json!({ "installation_id": id, "synced": true }),
                    Err(error) => {
                        eprintln!("warning: MCP schema sync for {id:?} failed: {error}");
                        json!({ "installation_id": id, "synced": false })
                    }
                };
                rows.push(row);
            }
            json!({ "installations": rows })
        }
        command => {
            let addition = match &command {
                ConfigConnectorCommands::Add {
                    connector_id: installation_id,
                    ..
                } => Some(installation_id.clone()),
                _ => None,
            };
            let removal = match &command {
                ConfigConnectorCommands::Remove {
                    connector_id: installation_id,
                } => Some(installation_id.clone()),
                _ => None,
            };
            let transaction = PersistedConfigTransaction::begin(&path)?;
            let mut config = transaction.load()?;
            let response = edit(home, &mut config.connectors, command)?;
            config.connectors.validate()?;
            transaction.save(&config)?;
            if let Some(id) = removal {
                schema::remove_installation_cache(home, &id)?;
            }
            drop(transaction);
            if let Some((id, installation)) = addition
                .as_deref()
                .and_then(|id| {
                    config
                        .connectors
                        .installations
                        .get(id)
                        .map(|config| (id, config))
                })
                .filter(|(_, config)| config.enabled && config.transport.is_mcp())
            {
                if let Err(error) = schema::sync_installation(home, id, installation).await {
                    eprintln!(
                        "warning: MCP installation saved; schema sync for {id:?} failed: {error}"
                    );
                }
            }
            response
        }
    };
    super::print_json(&response)
}

fn edit(home: &Path, mcp: &mut McpConfigFile, command: ConfigConnectorCommands) -> Result<Value> {
    match command {
        ConfigConnectorCommands::Add {
            connector_id: installation_id,
            mcp_stdio,
            mcp_http,
            openapi,
            graphql,
            jsonrpc,
            schema_url,
            headers,
            disabled,
            description,
            args,
            env,
            credential,
            min_poll_interval_ms,
            connect_timeout_ms,
            request_timeout_ms,
            close_timeout_ms,
            idle_ttl_secs,
            session_scope,
            exclusive_keys,
        } => {
            super::mcp::validate_segment(&installation_id, "installation ID")?;
            let transport = match (mcp_stdio, mcp_http, openapi, graphql, jsonrpc) {
                (Some(program), None, None, None, None) => {
                    McpTransportConfigFile::Stdio { program, args }
                }
                (None, Some(url), None, None, None) => {
                    McpTransportConfigFile::StreamableHttp { url }
                }
                (None, None, Some(url), None, None) => McpTransportConfigFile::Openapi {
                    url,
                    schema_url,
                    headers: parse_pairs(&headers, "--header", str::to_owned)?,
                },
                (None, None, None, Some(url), None) => McpTransportConfigFile::Graphql { url },
                (None, None, None, None, Some(url)) => {
                    McpTransportConfigFile::Jsonrpc { url, schema_url }
                }
                _ => bail!("specify exactly one connector transport"),
            };
            let installation = McpInstallationConfigFile {
                enabled: !disabled
                    && mcp
                        .installations
                        .get(&installation_id)
                        .is_none_or(|old| old.enabled),
                description,
                transport,
                credential_profile: credential
                    .as_deref()
                    .map(normalize_credential_profile_id)
                    .transpose()?,
                env: parse_pairs(&env, "--env", |raw| raw.to_string())?,
                min_poll_interval_ms,
                connect_timeout_ms,
                request_timeout_ms,
                close_timeout_ms,
                idle_ttl_secs,
                session_scope: session_scope.map(|scope| match scope {
                    ConnectorSessionScope::PerAgent => McpSessionScope::PerAgent,
                    ConnectorSessionScope::Shared => McpSessionScope::Shared,
                }),
                exclusive_keys,
            };
            installation.validate(&installation_id)?;
            validate_credential_binding(home, &installation)?;
            let response = installation_summary(&installation_id, &installation);
            mcp.installations.insert(installation_id, installation);
            Ok(response)
        }
        ConfigConnectorCommands::Enable {
            connector_id: installation_id,
        } => set_enabled(mcp, &installation_id, true),
        ConfigConnectorCommands::Disable {
            connector_id: installation_id,
        } => set_enabled(mcp, &installation_id, false),
        ConfigConnectorCommands::Remove {
            connector_id: installation_id,
        } => {
            get_installation(mcp, &installation_id)?;
            mcp.installations.remove(&installation_id);
            let before = mcp.grants.len();
            mcp.grants
                .retain(|grant| grant.connector_id != installation_id);
            Ok(json!({
                "installation_id": installation_id,
                "removed": true,
                "removed_grants": before - mcp.grants.len(),
            }))
        }
        ConfigConnectorCommands::Grant {
            target,
            tools,
            events,
            allow_args,
            delivery,
        } => {
            let (agent_id, installation_id) = match (target.agent, target.connector, target.agent_id, target.installation_id) {
                (Some(agent), Some(id), None, None) | (None, None, Some(agent), Some(id)) => (agent, id),
                _ => bail!("specify --agent and --connector together, or use both legacy positional arguments"),
            };
            validate_agent_selector(&agent_id)?;
            if events.is_empty() && (!allow_args.is_empty() || !delivery.is_empty()) {
                bail!("--allow-arg and --delivery require --event");
            }
            let allowed_arguments = parse_pairs(&allow_args, "--allow-arg", |raw| {
                serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.into()))
            })?;
            let allowed_delivery: Vec<_> = delivery
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let grants: Vec<_> = events
                .into_iter()
                .map(|event_name| McpEventGrantConfigFile {
                    event_name,
                    allowed_arguments: allowed_arguments.clone(),
                    allowed_delivery: allowed_delivery.clone(),
                })
                .collect();
            validate_credential_binding(home, get_installation(mcp, &installation_id)?)?;
            mcp.upsert_grant(&agent_id, &installation_id, &tools, &grants)?;
            Ok(json!({ "agent_id": agent_id, "installation_id": installation_id, "granted": true }))
        }
        ConfigConnectorCommands::Revoke {
            target,
            tools,
            events,
        } => {
            let (agent_id, installation_id) = match (target.agent, target.connector, target.agent_id, target.installation_id) {
                (Some(agent), Some(id), None, None) | (None, None, Some(agent), Some(id)) => (agent, id),
                _ => bail!("specify --agent and --connector together, or use both legacy positional arguments"),
            };
            validate_agent_selector(&agent_id)?;
            mcp.revoke_grant(&agent_id, &installation_id, &tools, &events)?;
            Ok(json!({ "agent_id": agent_id, "installation_id": installation_id, "revoked": true }))
        }
        ConfigConnectorCommands::List
        | ConfigConnectorCommands::Show { .. }
        | ConfigConnectorCommands::Sync { .. } => unreachable!(),
    }
}

fn validate_credential_binding(
    home: &Path,
    installation: &McpInstallationConfigFile,
) -> Result<()> {
    if installation.transport.is_mcp() {
        return Ok(());
    }
    let Some(profile_id) = &installation.credential_profile else {
        return Ok(());
    };
    let store = load_credential_store_at(&credential_store_path(home)).map_err(|_| {
        anyhow!("cannot validate connector credentials; check the Holon credential store")
    })?;
    let profile = store.profiles.get(profile_id).ok_or_else(|| {
        anyhow!("connector credential profile is missing; configure it before installing or granting the connector")
    })?;
    validate_http_connector_credential_profile(profile)
}

fn get_installation<'a>(mcp: &'a McpConfigFile, id: &str) -> Result<&'a McpInstallationConfigFile> {
    super::mcp::validate_segment(id, "installation ID")?;
    mcp.installations
        .get(id)
        .ok_or_else(|| anyhow!("unknown MCP installation '{id}'"))
}

fn set_enabled(mcp: &mut McpConfigFile, id: &str, enabled: bool) -> Result<Value> {
    let old = get_installation(mcp, id)?;
    if enabled {
        old.validate(id)?;
    }
    let installation = mcp.installations.get_mut(id).unwrap();
    installation.enabled = enabled;
    Ok(installation_summary(id, installation))
}

fn installation_summary(id: &str, installation: &McpInstallationConfigFile) -> Value {
    json!({
        "installation_id": id,
        "enabled": installation.enabled,
        "description": installation.description,
        "transport": installation.transport.kind_str(),
        "credential_profile": installation.credential_profile,
        "env_keys": installation.env.keys().collect::<Vec<_>>(),
        "min_poll_interval_ms": installation.min_poll_interval_ms(),
        "connect_timeout_ms": installation.connect_timeout_ms(),
        "request_timeout_ms": installation.request_timeout_ms(),
        "close_timeout_ms": installation.close_timeout_ms(),
    })
}

fn grant_summary(grant: &McpAgentGrantConfigFile) -> Value {
    let events: Vec<_> = grant
        .events
        .iter()
        .map(|event| {
            json!({
                "event_name": event.event_name,
                "allowed_argument_keys": event.allowed_arguments.keys().collect::<Vec<_>>(),
                "allowed_delivery": event.allowed_delivery,
            })
        })
        .collect();
    json!({ "agent_id": grant.agent_id, "tools": grant.tools, "events": events })
}

fn validate_agent_selector(agent_id: &str) -> Result<()> {
    if agent_id != "*" {
        validate_agent_id_format(agent_id)?;
    }
    Ok(())
}

fn parse_pairs<T>(
    pairs: &[String],
    flag: &str,
    parse: impl Fn(&str) -> T,
) -> Result<BTreeMap<String, T>> {
    let mut values = BTreeMap::new();
    for pair in pairs {
        let Some((key, raw)) = pair.split_once('=') else {
            bail!("{flag} requires KEY=VALUE");
        };
        if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("{flag} has an invalid key");
        }
        if values.insert(key.into(), parse(raw)).is_some() {
            bail!("{flag} contains a duplicate key");
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use holon::config::{write_credential_profile_at, CredentialKind, CredentialProfileFile};

    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: ConfigConnectorCommands,
    }

    fn command(args: &[&str]) -> ConfigConnectorCommands {
        TestCli::try_parse_from(std::iter::once("connector").chain(args.iter().copied()))
            .expect("valid connector command")
            .command
    }

    #[test]
    fn openapi_add_rejects_reserved_static_header_names_without_echoing_values() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut config = McpConfigFile::default();
        let error = edit(
            home.path(),
            &mut config,
            command(&[
                "add",
                "service",
                "--openapi",
                "https://api.example.invalid",
                "--header",
                "hOsT=fixture-value",
            ]),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("hOsT"));
        assert!(error.contains("reserved"));
        assert!(!error.contains("fixture-value"));
        assert!(config.installations.is_empty());
        Ok(())
    }

    #[test]
    fn credential_header_templates_are_rejected_on_add_and_grant_for_non_mcp() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = credential_store_path(home.path());
        let mut profile =
            CredentialProfileFile::new(CredentialKind::BearerToken, "test-secret".into());
        for transport in ["--openapi", "--graphql", "--jsonrpc"] {
            let mut config = McpConfigFile::default();
            let add = [
                "add",
                "service",
                transport,
                "https://api.example.invalid",
                "--credential",
                "test",
            ];
            let grant = [
                "grant",
                "--agent",
                "agent-a",
                "--connector",
                "service",
                "--tool",
                "read",
            ];

            profile
                .headers
                .insert("x-test-header".into(), "test-template".into());
            write_credential_profile_at(&path, "test", profile.clone())?;
            let error = edit(home.path(), &mut config, command(&add))
                .unwrap_err()
                .to_string();
            assert!(error.contains("select a Bearer or Basic profile without headers"));
            for value in ["test-secret", "test-template", "x-test-header"] {
                assert!(!error.contains(value));
            }
            assert!(config.installations.is_empty());

            // An operator can add a valid profile, then rotate it before granting.
            let templates = std::mem::take(&mut profile.headers);
            write_credential_profile_at(&path, "test", profile.clone())?;
            edit(home.path(), &mut config, command(&add))?;
            profile.headers = templates;
            write_credential_profile_at(&path, "test", profile.clone())?;
            let error = edit(home.path(), &mut config, command(&grant))
                .unwrap_err()
                .to_string();
            assert!(error.contains("select a Bearer or Basic profile without headers"));
            for value in ["test-secret", "test-template", "x-test-header"] {
                assert!(!error.contains(value));
            }
            assert!(config.grants.is_empty());
        }

        let mut config = McpConfigFile::default();
        let add = [
            "add",
            "service",
            "--mcp-http",
            "https://api.example.invalid",
            "--credential",
            "test",
        ];
        let grant = [
            "grant",
            "--agent",
            "agent-a",
            "--connector",
            "service",
            "--tool",
            "read",
        ];
        edit(home.path(), &mut config, command(&add))?;
        edit(home.path(), &mut config, command(&grant))?;
        assert_eq!(config.grants.len(), 1);
        Ok(())
    }
}
