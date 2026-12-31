use anyhow::{anyhow, bail, Result};
use holon::{
    cli::{ConnectorCommands, ConnectorSessionCommands},
    client::{ConnectorCallBudget, ControlRequestError, LocalClient, LocalHttpError},
};
use serde_json::{json, Map, Value};
use std::io::{self, Read};
use url::Url;

pub(super) async fn handle(client: LocalClient, command: ConnectorCommands) -> Result<()> {
    let caller = super::control_caller()?;
    let client = client.with_caller_agent_id(caller.clone())?;

    let response: Value = match command {
        ConnectorCommands::Sessions {
            connector_id,
            agent,
        } => {
            validate_segment(&connector_id, "connector ID")?;
            let mut url = Url::parse("http://localhost")?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct connector sessions path"))?
                .extend(["control", "connectors", &connector_id, "sessions"]);
            if let Some(agent_id) = agent.as_deref() {
                validate_segment(agent_id, "agent ID")?;
                url.query_pairs_mut().append_pair("agent_id", agent_id);
            }
            let path = match url.query() {
                Some(query) => format!("{}?{query}", url.path()),
                None => url.path().to_string(),
            };
            client.get_control_json(&path).await?
        }
        ConnectorCommands::Session {
            command:
                ConnectorSessionCommands::Kill {
                    connector_id,
                    session_key,
                },
        } => {
            validate_segment(&connector_id, "connector ID")?;
            if session_key.trim().is_empty() {
                bail!("session_key must not be empty");
            }
            let mut url = Url::parse("http://localhost")?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct connector session kill path"))?
                .extend(["control", "connectors", &connector_id, "sessions", "kill"]);
            client
                .post_control_json(url.path(), &json!({ "session_key": session_key }))
                .await?
        }
        ConnectorCommands::RestartSessions { connector_id } => {
            validate_segment(&connector_id, "connector ID")?;
            let mut url = Url::parse("http://localhost")?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct connector sessions restart path"))?
                .extend([
                    "control",
                    "connectors",
                    &connector_id,
                    "sessions",
                    "restart",
                ]);
            client.post_control_json(url.path(), &json!({})).await?
        }
        ConnectorCommands::Call {
            connector_id,
            tool_name,
            args,
            args_json,
            args_stdin,
            timeout,
            agent,
        } => {
            validate_segment(&connector_id, "connector ID")?;
            if tool_name.trim().is_empty() {
                bail!("tool_name must not be empty");
            }
            let arguments = if args_stdin {
                read_stdin_arguments(io::stdin().lock())?
            } else {
                parse_key_value_and_json_args(&args, args_json.as_deref())?
            };
            // Establish one absolute deadline shared across default-agent lookup
            // and the tool-call POST so preparation cannot exceed `--timeout`.
            let budget = timeout.map(ConnectorCallBudget::start).transpose()?;
            let agent_id = if agent.is_none() && caller.is_none() && !client.is_remote() {
                let resolved = match budget {
                        Some(budget) => {
                            let Some(remaining) = budget.remaining() else {
                                return Err(ControlRequestError::not_sent(
                                    "/api",
                                    format!(
                                        "connector call timed out after {} before resolving default agent",
                                        budget.format_timeout()
                                    ),
                                )
                                .into());
                            };
                            tokio::time::timeout(remaining, client.configured_default_agent_id())
                                .await
                                .map_err(|_| {
                                    ControlRequestError::not_sent(
                                        "/api",
                                        format!(
                                            "connector call timed out after {} resolving default agent before sending connector call",
                                            budget.format_timeout()
                                        ),
                                    )
                                })?
                        }
                        None => client.configured_default_agent_id().await,
                    }
                    .map_err(|err| {
                        if err.downcast_ref::<LocalHttpError>().is_some()
                            || err.downcast_ref::<ControlRequestError>().is_some()
                        {
                            err
                        } else {
                            ControlRequestError::not_sent("/api", err.to_string()).into()
                        }
                    })?
                    .ok_or_else(|| anyhow!("no default agent configured; create an agent first"))?;
                holon::types::ids::validate_agent_id_format(&resolved)?;
                resolved
            } else {
                super::control_target(&client, agent.as_deref(), caller.as_deref()).await?
            };

            let mut url = Url::parse("http://localhost")?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct connector tool call path"))?
                .extend([
                    "control",
                    "agents",
                    &agent_id,
                    "connectors",
                    &connector_id,
                    "tools",
                    "call",
                ]);
            let body = if arguments.is_empty() && args_json.is_none() && !args_stdin {
                json!({ "tool_name": tool_name })
            } else {
                json!({ "tool_name": tool_name, "arguments": Value::Object(arguments) })
            };
            client
                .post_connector_call_json_with_budget(url.path(), &body, budget)
                .await?
        }
        command => {
            let explicit_agent = match &command {
                ConnectorCommands::List { agent } | ConnectorCommands::Tools { agent, .. } => {
                    agent.as_deref()
                }
                ConnectorCommands::Call { .. }
                | ConnectorCommands::Sessions { .. }
                | ConnectorCommands::Session { .. }
                | ConnectorCommands::RestartSessions { .. } => unreachable!(),
            };
            let agent_id =
                super::control_target(&client, explicit_agent, caller.as_deref()).await?;

            let mut url = Url::parse("http://localhost")?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct connector path"))?
                .extend(["control", "agents", &agent_id, "connectors"]);

            match command {
                ConnectorCommands::List { .. } => client.get_control_json(url.path()).await?,
                ConnectorCommands::Tools { connector_id, .. } => {
                    validate_segment(&connector_id, "connector ID")?;
                    url.path_segments_mut()
                        .map_err(|_| anyhow!("failed to construct connector tools path"))?
                        .extend([&connector_id, "tools"]);
                    client.get_control_json(url.path()).await?
                }
                ConnectorCommands::Call { .. }
                | ConnectorCommands::Sessions { .. }
                | ConnectorCommands::Session { .. }
                | ConnectorCommands::RestartSessions { .. } => unreachable!(),
            }
        }
    };
    super::print_json(&response)
}

fn read_stdin_arguments(reader: impl Read) -> Result<Map<String, Value>> {
    let value: Value = serde_json::from_reader(reader)
        .map_err(|err| anyhow!("invalid --args-stdin payload: {err}"))?;
    match value {
        Value::Object(arguments) => Ok(arguments),
        _ => bail!("--args-stdin must be a JSON object"),
    }
}

pub(super) fn validate_segment(value: &str, label: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 128
        || matches!(value, "." | "..")
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        bail!("invalid {label}");
    }
    Ok(())
}

pub(super) fn parse_key_value_and_json_args(
    args: &[String],
    args_json: Option<&str>,
) -> Result<Map<String, Value>> {
    let mut map = match args_json {
        Some(raw) => {
            let parsed: Value = serde_json::from_str(raw)
                .map_err(|err| anyhow!("invalid --args-json payload: {err}"))?;
            parsed
                .as_object()
                .cloned()
                .ok_or_else(|| anyhow!("--args-json must be a JSON object"))?
        }
        None => Map::new(),
    };
    for pair in args {
        let Some((key, raw_value)) = pair.split_once('=') else {
            bail!("invalid --arg '{pair}'; expected KEY=VALUE");
        };
        let key = key.trim();
        if key.is_empty() {
            bail!("--arg key must not be empty");
        }
        // Parse JSON literals (numbers, booleans, objects, arrays) if valid;
        // otherwise keep as plain string so `--arg repo=holon-run/holon` works naturally.
        let value = match serde_json::from_str::<Value>(raw_value) {
            Ok(parsed) if !matches!(parsed, Value::String(_)) => parsed,
            _ => Value::String(raw_value.to_string()),
        };
        map.insert(key.to_string(), value);
    }
    Ok(map)
}

#[cfg(test)]
mod tests;
