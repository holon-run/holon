//! `holon config connector` command family.
//!
//! Connector configuration is daemon-only (#5140): every subcommand forwards
//! to the connector management control routes and never edits
//! `$HOLON_HOME/config.json` locally. When the daemon is unreachable the
//! command fails with a non-zero exit and no local side effects; there is no
//! offline deferred-write mode. The ambient caller declaration is audit
//! provenance only; control-plane admission is the only authority.

use anyhow::{bail, Result};
use holon::{
    cli::{ConfigConnectorCommands, ConnectorBindingTarget, ConnectorSessionScope},
    client::LocalClient,
    config::{
        AppConfig, ConnectorInstanceConfigFile, ConnectorTransportConfigFile,
        McpEventBindingConfigFile, McpSessionScope,
    },
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn handle(command: ConfigConnectorCommands) -> Result<()> {
    // Fail closed on a malformed ambient caller context before any request
    // leaves this process; the declaration itself never authorizes.
    let caller = super::cli_invocation_context()?.map(|context| context.caller_agent_id);
    let client = LocalClient::new(AppConfig::load()?)?.with_caller_agent_id(caller)?;
    let response = forward(&client, command).await?;
    super::print_json(&response)
}

async fn forward(client: &LocalClient, command: ConfigConnectorCommands) -> Result<Value> {
    match command {
        ConfigConnectorCommands::List => client.get_control_json("/control/connectors").await,
        ConfigConnectorCommands::Show { connector_id } => {
            super::mcp::validate_segment(&connector_id, "connector ID")?;
            client
                .get_control_json(&format!("/control/connectors/{connector_id}"))
                .await
        }
        ConfigConnectorCommands::Sync { connector_id } => {
            if let Some(id) = connector_id.as_deref() {
                super::mcp::validate_segment(id, "connector ID")?;
            }
            client
                .post_control_json(
                    "/control/connectors/sync",
                    &json!({ "connector_id": connector_id }),
                )
                .await
        }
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
            super::mcp::validate_segment(&installation_id, "connector ID")?;
            let transport = match (mcp_stdio, mcp_http, openapi, graphql, jsonrpc) {
                (Some(program), None, None, None, None) => {
                    ConnectorTransportConfigFile::Stdio { program, args }
                }
                (None, Some(url), None, None, None) => {
                    ConnectorTransportConfigFile::StreamableHttp { url }
                }
                (None, None, Some(url), None, None) => ConnectorTransportConfigFile::Openapi {
                    url,
                    schema_url,
                    headers: parse_pairs(&headers, "--header", str::to_owned)?,
                },
                (None, None, None, Some(url), None) => {
                    ConnectorTransportConfigFile::Graphql { url }
                }
                (None, None, None, None, Some(url)) => {
                    ConnectorTransportConfigFile::Jsonrpc { url, schema_url }
                }
                _ => bail!("specify exactly one connector transport"),
            };
            let installation = ConnectorInstanceConfigFile {
                // The daemon keeps a previously disabled definition disabled
                // on overwrite; `--disabled` always disables.
                enabled: !disabled,
                description,
                transport,
                credential_profile: credential,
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
            client
                .put_control_json(
                    &format!("/control/connectors/{installation_id}"),
                    &installation,
                )
                .await
        }
        ConfigConnectorCommands::Enable { connector_id } => {
            set_enabled(client, &connector_id, true).await
        }
        ConfigConnectorCommands::Disable { connector_id } => {
            set_enabled(client, &connector_id, false).await
        }
        ConfigConnectorCommands::Remove { connector_id } => {
            super::mcp::validate_segment(&connector_id, "connector ID")?;
            client
                .delete_control_json(&format!("/control/connectors/{connector_id}"), &json!({}))
                .await
        }
        ConfigConnectorCommands::Bind {
            target,
            tools,
            events,
            allow_args,
            delivery,
        } => {
            let (agent_id, connector_id) = binding_target(&target)?;
            let tools = if tools.is_empty() && events.is_empty() {
                vec!["*".to_owned()]
            } else {
                tools
            };
            let allowed_arguments = parse_pairs(&allow_args, "--allow-arg", |raw| {
                serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.into()))
            })?;
            let allowed_delivery: Vec<String> = delivery
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let event_bindings: Vec<_> = events
                .into_iter()
                .map(|event_name| McpEventBindingConfigFile {
                    event_name,
                    allowed_arguments: allowed_arguments.clone(),
                    allowed_delivery: allowed_delivery.clone(),
                })
                .collect();
            client
                .put_control_json(
                    &format!("/control/agents/{agent_id}/connectors/{connector_id}/binding"),
                    &json!({ "tools": tools, "events": event_bindings }),
                )
                .await
        }
        ConfigConnectorCommands::Unbind {
            target,
            tools,
            events,
        } => {
            let (agent_id, connector_id) = binding_target(&target)?;
            client
                .delete_control_json(
                    &format!("/control/agents/{agent_id}/connectors/{connector_id}/binding"),
                    &json!({ "tools": tools, "events": events }),
                )
                .await
        }
    }
}

async fn set_enabled(client: &LocalClient, connector_id: &str, enabled: bool) -> Result<Value> {
    super::mcp::validate_segment(connector_id, "connector ID")?;
    client
        .put_control_json(
            &format!("/control/connectors/{connector_id}/enabled"),
            &json!({ "enabled": enabled }),
        )
        .await
}

fn binding_target(target: &ConnectorBindingTarget) -> Result<(String, String)> {
    match (
        target.agent.as_deref(),
        target.connector.as_deref(),
        target.agent_id.as_deref(),
        target.installation_id.as_deref(),
    ) {
        (Some(agent), Some(id), None, None) | (None, None, Some(agent), Some(id)) => {
            Ok((agent.to_owned(), id.to_owned()))
        }
        _ => bail!(
            "specify --agent and --connector together, or use both legacy positional arguments"
        ),
    }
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
