//! Host-proxied on-demand `MCP Tools` (`tools/list`, `tools/call`) execution.

use super::{
    credentials::build_connect_options, load_effective_mcp_config, McpHostError,
    McpInstallationListResult, McpToolCallOutcome, McpToolListResult, McpToolSummary,
};
use crate::host::RuntimeHost;
use serde_json::Value;
use uxc_mcp::McpClient;

pub(crate) fn list_installations(
    host: &RuntimeHost,
    agent_id: &str,
) -> Result<McpInstallationListResult, McpHostError> {
    let cfg = load_effective_mcp_config(host)?;
    Ok(McpInstallationListResult {
        agent_id: agent_id.to_string(),
        items: cfg.list_granted_installations(agent_id),
    })
}

pub(crate) async fn list_tools(
    host: &RuntimeHost,
    agent_id: &str,
    installation_id: &str,
) -> Result<McpToolListResult, McpHostError> {
    let cfg = load_effective_mcp_config(host)?;
    let (installation, filter) = cfg.resolve_tool_list_grant(agent_id, installation_id)?;
    let options = build_connect_options(
        &host.config().home_dir,
        installation_id,
        installation,
        host.inner.mcp_host.credential_lock.clone(),
    )
    .await?;

    let mut client = McpClient::connect(options).await?;
    let result = client.list_tools().await;
    let _ = client.close().await;
    let tools = result?;

    let filtered = tools
        .into_iter()
        .filter(|tool| match &filter {
            None => true,
            Some(allowed) => allowed.contains(&tool.name),
        })
        .map(|tool| McpToolSummary {
            name: tool.name,
            title: tool.title,
            description: tool.description,
            input_schema: tool.input_schema,
            output_schema: tool.output_schema,
        })
        .collect();

    Ok(McpToolListResult {
        installation_id: installation_id.to_string(),
        tools: filtered,
    })
}

pub(crate) async fn call_tool(
    host: &RuntimeHost,
    agent_id: &str,
    installation_id: &str,
    tool_name: &str,
    arguments: Option<Value>,
) -> Result<McpToolCallOutcome, McpHostError> {
    if tool_name.trim().is_empty() {
        return Err(McpHostError::InvalidArguments(
            "tool_name must not be empty".to_string(),
        ));
    }
    if let Some(ref args) = arguments {
        if !args.is_object() {
            return Err(McpHostError::InvalidArguments(
                "MCP tool arguments must be a JSON object".to_string(),
            ));
        }
    }

    let cfg = load_effective_mcp_config(host)?;
    let installation = cfg.resolve_tool_grant(agent_id, installation_id, tool_name)?;
    let options = build_connect_options(
        &host.config().home_dir,
        installation_id,
        installation,
        host.inner.mcp_host.credential_lock.clone(),
    )
    .await?;

    let mut client = McpClient::connect(options).await?;
    let result = client.call_tool(tool_name, arguments).await;
    let _ = client.close().await;
    let outcome = result?;

    Ok(McpToolCallOutcome {
        installation_id: installation_id.to_string(),
        tool_name: tool_name.to_string(),
        is_error: outcome.is_error,
        content: outcome.content,
        structured_content: outcome.structured_content,
        meta: outcome.meta,
    })
}
