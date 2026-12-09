use anyhow::{anyhow, bail, Result};
use holon::{
    cli::ConnectorCommands, client::LocalClient, config::AppConfig,
    types::ids::validate_agent_id_format,
};
use serde_json::{json, Map, Value};
use std::io::{self, Read};
use url::Url;

pub(super) async fn handle(config: AppConfig, command: ConnectorCommands) -> Result<()> {
    let caller = super::inbox::caller_agent_id()?;
    let client = LocalClient::new(config)?.with_caller_agent_id(caller.clone())?;
    let explicit_agent = match &command {
        ConnectorCommands::List { agent }
        | ConnectorCommands::Tools { agent, .. }
        | ConnectorCommands::Call { agent, .. } => agent.as_deref(),
    };
    let agent_id = match explicit_agent.or(caller.as_deref()) {
        Some(agent) => agent.to_owned(),
        None => client
            .configured_default_agent_id()
            .await?
            .ok_or_else(|| anyhow!("no default agent configured; create an agent first"))?,
    };
    validate_agent_id_format(&agent_id)?;

    let mut url = Url::parse("http://localhost")?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("failed to construct connector path"))?
        .extend(["control", "agents", &agent_id, "mcp"]);

    let response: Value = match command {
        ConnectorCommands::List { .. } => {
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct connector list path"))?
                .push("installations");
            client.get_control_json(url.path()).await?
        }
        ConnectorCommands::Tools { connector_id, .. } => {
            validate_segment(&connector_id, "connector ID")?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct connector tools path"))?
                .extend(["connectors", &connector_id, "tools"]);
            client.get_control_json(url.path()).await?
        }
        ConnectorCommands::Call {
            connector_id,
            tool_name,
            args,
            args_json,
            args_stdin,
            ..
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
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct connector tool call path"))?
                .extend(["connectors", &connector_id, "tools", "call"]);
            let body = if arguments.is_empty() && args_json.is_none() && !args_stdin {
                json!({ "tool_name": tool_name })
            } else {
                json!({ "tool_name": tool_name, "arguments": Value::Object(arguments) })
            };
            client.post_control_json(url.path(), &body).await?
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
mod tests {
    use super::*;

    #[test]
    fn stdin_preserves_literal_multiline_and_nested_arguments() {
        let input = br#"{"text":"quote: \"\n$VAR","nested":{"items":[1,true]}}"#;
        let arguments = read_stdin_arguments(input.as_slice()).unwrap();
        assert_eq!(arguments["text"], "quote: \"\n$VAR");
        assert_eq!(arguments["nested"], json!({ "items": [1, true] }));
        assert!(read_stdin_arguments(b"{}".as_slice()).unwrap().is_empty());
        for invalid in [b"[]".as_slice(), b"null", b"", b"{}{}"] {
            assert!(read_stdin_arguments(invalid).is_err());
        }
    }
}
