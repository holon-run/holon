use anyhow::{anyhow, bail, Result};
use holon::{
    cli::ConfigMcpCommands,
    config::{
        load_persisted_config_at, normalize_credential_profile_id, McpAgentGrantConfigFile,
        McpConfigFile, McpEventGrantConfigFile, McpInstallationConfigFile, McpTransportConfigFile,
        PersistedConfigTransaction,
    },
    types::ids::validate_agent_id_format,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn handle(command: ConfigMcpCommands) -> Result<()> {
    if super::cli_invocation_context()?.is_some() {
        bail!("holon config mcp is a local operator-only command");
    }
    let path = super::config_file_path();
    let response = match command {
        ConfigMcpCommands::List => {
            let mcp = load_persisted_config_at(&path)?.mcp;
            let installations: Vec<_> = mcp
                .installations
                .iter()
                .map(|(id, installation)| installation_summary(id, installation))
                .collect();
            json!({ "installations": installations })
        }
        ConfigMcpCommands::Show { installation_id } => {
            let mcp = load_persisted_config_at(&path)?.mcp;
            let installation = get_installation(&mcp, &installation_id)?;
            let grants: Vec<_> = mcp
                .grants
                .iter()
                .filter(|grant| grant.installation_id == installation_id)
                .map(grant_summary)
                .collect();
            json!({
                "installation": installation_summary(&installation_id, installation),
                "grants": grants,
            })
        }
        command => {
            let transaction = PersistedConfigTransaction::begin(&path)?;
            let mut config = transaction.load()?;
            let response = edit(&mut config.mcp, command)?;
            transaction.save(&config)?;
            response
        }
    };
    super::print_json(&response)
}

fn edit(mcp: &mut McpConfigFile, command: ConfigMcpCommands) -> Result<Value> {
    match command {
        ConfigMcpCommands::Add {
            installation_id,
            stdio,
            http,
            args,
            env,
            credential,
            min_poll_interval_ms,
            connect_timeout_ms,
            request_timeout_ms,
            close_timeout_ms,
        } => {
            super::mcp::validate_segment(&installation_id, "installation ID")?;
            let transport = match (stdio, http) {
                (Some(program), None) => McpTransportConfigFile::Stdio { program, args },
                (None, Some(url)) => McpTransportConfigFile::StreamableHttp { url },
                _ => bail!("specify exactly one of --stdio or --http"),
            };
            let installation = McpInstallationConfigFile {
                enabled: mcp
                    .installations
                    .get(&installation_id)
                    .is_none_or(|old| old.enabled),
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
                idle_ttl_secs: None,
                session_scope: None,
                exclusive_keys: Vec::new(),
            };
            installation.validate(&installation_id)?;
            let response = installation_summary(&installation_id, &installation);
            mcp.installations.insert(installation_id, installation);
            Ok(response)
        }
        ConfigMcpCommands::Enable { installation_id } => set_enabled(mcp, &installation_id, true),
        ConfigMcpCommands::Disable { installation_id } => set_enabled(mcp, &installation_id, false),
        ConfigMcpCommands::Remove { installation_id } => {
            get_installation(mcp, &installation_id)?;
            mcp.installations.remove(&installation_id);
            let before = mcp.grants.len();
            mcp.grants
                .retain(|grant| grant.installation_id != installation_id);
            Ok(json!({
                "installation_id": installation_id,
                "removed": true,
                "removed_grants": before - mcp.grants.len(),
            }))
        }
        ConfigMcpCommands::Grant {
            agent_id,
            installation_id,
            tools,
            events,
            allow_args,
            delivery,
        } => {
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
            mcp.upsert_grant(&agent_id, &installation_id, &tools, &grants)?;
            Ok(json!({ "agent_id": agent_id, "installation_id": installation_id, "granted": true }))
        }
        ConfigMcpCommands::Revoke {
            agent_id,
            installation_id,
            tools,
            events,
        } => {
            validate_agent_selector(&agent_id)?;
            mcp.revoke_grant(&agent_id, &installation_id, &tools, &events)?;
            Ok(json!({ "agent_id": agent_id, "installation_id": installation_id, "revoked": true }))
        }
        ConfigMcpCommands::List | ConfigMcpCommands::Show { .. } => unreachable!(),
    }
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
