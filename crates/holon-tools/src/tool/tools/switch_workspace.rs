use super::BuiltinToolDefinition;
use crate::tool::spec::typed_spec;
use crate::types::ToolCapabilityFamily;
use anyhow::Result;
use holon_domain::execution_types::{WorkspaceAccessMode, WorkspaceUsageIntent};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

pub const NAME: &str = crate::tool::names::SWITCH_WORKSPACE;

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SwitchWorkspaceArgs {
    pub workspace_id: Option<String>,
    pub execution_root_id: Option<String>,
    pub path: Option<String>,
    pub cwd: Option<String>,
    /// Desired non-exclusive usage intent (`read` or `write`). Concurrent
    /// authorized writers share the same root and may interfere; use
    /// `CreateWorktree` when filesystem isolation is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<WorkspaceUsageIntent>,
    /// Exclusivity flag: `true` is rejected before mutation; `false`
    /// explicitly requests non-exclusive semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<bool>,
    /// Legacy compatibility field: `shared_read` remains read-only;
    /// `exclusive_write` is rejected before mutation with upgrade guidance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<WorkspaceAccessMode>,
}

pub fn definition() -> Result<BuiltinToolDefinition> {
    Ok(BuiltinToolDefinition {
        family: ToolCapabilityFamily::LocalEnvironment,
        spec: typed_spec::<SwitchWorkspaceArgs>(
            NAME,
            include_str!("../tool_descriptions/switch_workspace.md"),
        )?,
    })
}
