use super::BuiltinToolDefinition;
use crate::tool::spec::typed_spec;
use crate::types::AgentModelRequest;
use crate::types::ToolCapabilityFamily;
use anyhow::Result;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use serde_json::Value;

pub const NAME: &str = crate::tool::names::CREATE_AGENT;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAgentArgs {
    pub agent_id: String,
    pub name: Option<String>,
    pub initial_message: Option<String>,
    pub template: Option<String>,
    pub model: Option<AgentModelRequest>,
    #[serde(default)]
    pub execution_driver: Option<AgentExecutionDriverInput>,
}

/// Shared by independent agents and supervised children.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentExecutionDriverInput {
    pub kind: String,
    #[serde(default)]
    pub harness_profile: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

pub fn definition() -> Result<BuiltinToolDefinition> {
    Ok(BuiltinToolDefinition {
        family: ToolCapabilityFamily::AgentCreation,
        spec: typed_spec::<CreateAgentArgs>(
            NAME,
            include_str!("../tool_descriptions/create_agent.md"),
        )?,
    })
}

pub fn reject_legacy_agent_creation_input(input: &Value) -> Result<()> {
    let Some(object) = input.as_object() else {
        return Ok(());
    };
    let Some(field) = [
        "kind",
        "visibility",
        "ownership",
        "profile_preset",
        "preset",
    ]
    .into_iter()
    .find(|field| object.contains_key(*field)) else {
        return Ok(());
    };
    Err(anyhow::Error::from(
        crate::tool::ToolError::new(
            "legacy_agent_creation_input",
            format!("CreateAgent no longer accepts the legacy `{field}` field"),
        )
        .with_details(json!({
            "tool_name": NAME,
            "field": field,
        }))
        .with_recovery_hint(
            "use CreateAgent for an independent identity or InvokeAgent with target.kind=new_subagent for supervised delegation",
        ),
    ))
}

#[cfg(test)]
mod tests;
