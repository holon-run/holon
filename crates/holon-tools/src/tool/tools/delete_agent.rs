use super::BuiltinToolDefinition;
use crate::tool::spec::typed_spec;
use crate::types::ToolCapabilityFamily;
use anyhow::Result;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

pub const NAME: &str = crate::tool::names::DELETE_AGENT;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteAgentArgs {
    pub agent_id: String,
    /// Use identity.incarnation from GetAgent or a handoff manifest; prevents deleting a recreated agent.
    pub incarnation: u64,
    /// Run a read-only preflight check without writing, fencing, or waking the target.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct DeleteAgentResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion: Option<crate::types::AgentDeletionJob>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<holon_domain::DeletionResourceCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight: Option<holon_domain::AgentCleanupPreflight>,
}

pub fn definition() -> Result<BuiltinToolDefinition> {
    Ok(BuiltinToolDefinition {
        family: ToolCapabilityFamily::AgentCreation,
        spec: typed_spec::<DeleteAgentArgs>(
            NAME,
            include_str!("../tool_descriptions/delete_agent.md"),
        )?,
    })
}
