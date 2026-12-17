use super::serialize_success;
use crate::runtime::RuntimeHandle;
use crate::runtime_error::{is_retryable_storage_busy, RuntimeErrorDomain};
use crate::tool::error::{LifecycleRejection, ToolError};
use crate::tool::helpers::parse_tool_args;
use anyhow::Result;
use serde_json::{json, Value};

pub(crate) use holon_tools::builtins::delete_agent::*;

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    let args: DeleteAgentArgs = parse_tool_args(NAME, input)?;
    if args.dry_run {
        let preflight = runtime
            .preflight_agent_cleanup(&args.agent_id, args.incarnation)
            .await
            .map_err(map_delete_agent_error)?;
        return serialize_success(
            NAME,
            &DeleteAgentResult {
                deletion: None,
                resources: None,
                preflight: Some(preflight),
            },
        );
    }
    let job = runtime
        .delete_supervised_child(&args.agent_id, args.incarnation)
        .await
        .map_err(map_delete_agent_error)?;
    let resources = runtime
        .runtime_db()
        .deletion_resource_counts(&job.deletion_id)?;
    serialize_success(
        NAME,
        &DeleteAgentResult {
            deletion: Some(job),
            resources,
            preflight: None,
        },
    )
}

#[cfg(test)]
pub(crate) fn map_delete_agent_error_for_test(error: anyhow::Error) -> anyhow::Error {
    map_delete_agent_error(error)
}

fn map_delete_agent_error(error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<ToolError>().is_some()
        || error.chain().any(|cause| cause.is::<ToolError>())
    {
        return error;
    }
    if error.is::<crate::deletion::UnregisteredHomeArtifact>() {
        return LifecycleRejection::UnregisteredHomeArtifact.into_error();
    }
    if is_retryable_storage_busy(&error) {
        return error.context(
            ToolError::new(
                "runtime_db_busy",
                "runtime storage is temporarily busy while checking agent cleanup",
            )
            .with_domain(RuntimeErrorDomain::Storage)
            .with_retryable(true)
            .with_details(json!({
                "category": "transient_unavailable",
                "reason": "runtime_db_busy",
            }))
            .with_recovery_hint(
                "runtime storage is temporarily busy; wait briefly and retry DeleteAgent or recheck ListSubagents",
            ),
        );
    }
    let text = format!("{error:#}");
    if let Some(rest) = text.split("agent_cleanup_blocked:").nth(1) {
        let detail = rest.trim();
        let blocker = detail
            .split(|c: char| c == ':' || c.is_whitespace())
            .find(|segment| !segment.is_empty())
            .unwrap_or("cleanup_blocked");
        return error.context(
            ToolError::new("agent_cleanup_blocked", format!("agent_cleanup_blocked: {detail}"))
                .with_domain(RuntimeErrorDomain::Conflict)
                .with_details(json!({
                    "category": "active_blocker",
                    "blocker": blocker,
                    "unmet_conditions": [blocker],
                }))
                .with_recovery_hint(
                    "resolve the active execution, workspace/worktree, or artifact blocker, then recheck ListSubagents(include_cleanup=true) before retrying DeleteAgent",
                ),
        );
    }
    if text.contains("agent_cleanup_target_forbidden") {
        return error.context(
            ToolError::new(
                "agent_cleanup_target_forbidden",
                "agent_cleanup_target_forbidden: caller cannot delete itself or the default agent",
            )
            .with_domain(RuntimeErrorDomain::Policy)
            .with_details(json!({
                "category": "not_applicable",
                "unmet_conditions": ["target_forbidden"],
            }))
            .with_recovery_hint(
                "explicit safe cleanup applies only to private ephemeral supervision-attached child agents (never self or the default agent)",
            ),
        );
    }
    error
}
