use super::BuiltinToolDefinition;
use crate::tool::spec::typed_spec;
use crate::types::ToolCapabilityFamily;
use anyhow::Result;
use holon_domain::execution_types::WorkspaceUsageIntent;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

pub const NAME: &str = crate::tool::names::USE_WORKSPACE;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum UseWorkspaceModeArgs {
    Direct,
    Isolated,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UseWorkspaceArgs {
    pub path: Option<String>,
    pub workspace_id: Option<String>,
    pub mode: Option<UseWorkspaceModeArgs>,
    pub cwd: Option<String>,
    pub isolation_label: Option<String>,
    /// Optional non-exclusive usage intent (`read` or `write`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<WorkspaceUsageIntent>,
    /// Legacy `mode="isolated"` historically implied exclusive write
    /// guarantees; callers must explicitly pass `exclusive: false` to
    /// negotiate non-exclusive writes, or migrate to `CreateWorktree` /
    /// `SwitchWorkspace`. Passing `exclusive: true` is always rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<bool>,
}

pub fn definition() -> Result<BuiltinToolDefinition> {
    Ok(BuiltinToolDefinition {
        family: ToolCapabilityFamily::LocalEnvironment,
        spec: typed_spec::<UseWorkspaceArgs>(
            NAME,
            include_str!("../tool_descriptions/use_workspace.md"),
        )?,
    })
}

pub fn mode_arg_label(mode: UseWorkspaceModeArgs) -> &'static str {
    match mode {
        UseWorkspaceModeArgs::Direct => "direct",
        UseWorkspaceModeArgs::Isolated => "isolated",
    }
}
