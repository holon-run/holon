use crate::runtime_error::{
    collect_runtime_error_source_chain, describe_runtime_error, RuntimeErrorDomain,
};
use anyhow::Error as AnyhowError;
pub use holon_domain::ToolError;
use serde_json::json;

/// Expected lifecycle refusals. Project only static diagnostics, including
/// in the source chain collected by `tool_error_from_anyhow`.
pub(crate) enum LifecycleRejection {
    RuntimeExecutionOrWake,
    UnregisteredHomeArtifact,
    CheckoutIdentityMismatch,
    MergedIntoRequired,
    ReturnToRequired,
    WorktreeOccupied,
    WorktreeLocked,
    WorktreeHasStash,
    WorktreeGenerationMismatch,
    AgentDeleted,
}

impl LifecycleRejection {
    pub(crate) fn into_error(self) -> AnyhowError {
        use RuntimeErrorDomain::{Conflict, NotFound, Validation};

        let (domain, kind, reason, message) = match self {
            Self::RuntimeExecutionOrWake => (
                Conflict,
                "agent_cleanup_blocked",
                "runtime_execution_or_wake",
                "agent_cleanup_blocked: runtime_execution_or_wake",
            ),
            Self::UnregisteredHomeArtifact => (
                Conflict,
                "agent_cleanup_blocked",
                "unregistered_home_artifact",
                "agent cleanup blocked: agent home contains an unregistered artifact",
            ),
            Self::CheckoutIdentityMismatch => (
                Conflict,
                "worktree_removal_blocked",
                "checkout_identity_mismatch",
                "registered worktree checkout identity does not match live git state; preserve it and ask the operator to reconcile or use holon agent delete <deleted-holder> --resolve quarantine-worktree --execution-root-id <id>",
            ),
            Self::MergedIntoRequired => (
                Validation,
                "worktree_removal_precondition_required",
                "merged_into_required",
                "`merged_into` is required by branch policy",
            ),
            Self::ReturnToRequired => (
                Validation,
                "worktree_removal_precondition_required",
                "return_to_required",
                "active worktree requires `return_to`",
            ),
            Self::WorktreeOccupied => (
                Conflict,
                "worktree_removal_blocked",
                "worktree_occupied",
                "worktree has active occupancy outside the current projection; if the holder is deleted, ask the operator to use holon agent delete <deleted-holder> --resolve quarantine-worktree --execution-root-id <id>",
            ),
            Self::WorktreeLocked => (
                Conflict,
                "worktree_removal_blocked",
                "worktree_locked",
                "worktree is locked",
            ),
            Self::WorktreeHasStash => (
                Conflict,
                "worktree_removal_blocked",
                "worktree_has_stash",
                "worktree repository has git stash entries; clear or apply stashes before removing the worktree",
            ),
            Self::WorktreeGenerationMismatch => (
                Conflict,
                "worktree_removal_blocked",
                "worktree_generation_mismatch",
                "registered worktree generation does not match live git state",
            ),
            Self::AgentDeleted => (
                NotFound,
                "agent_deleted",
                "agent_deleted",
                "agent was deleted",
            ),
        };
        let mut tool_error = ToolError::new(kind, message).with_domain(domain);
        if kind == "agent_cleanup_blocked" {
            tool_error = tool_error
                .with_details(json!({
                    "category": "active_blocker",
                    "reason": reason,
                    "blocker": reason,
                    "unmet_conditions": [reason],
                }))
                .with_recovery_hint(
                    "resolve or wait for the active blocker to clear, then recheck ListSubagents(include_cleanup=true) before retrying DeleteAgent",
                );
        } else {
            tool_error = tool_error.with_details(json!({"reason": reason}));
        }
        tool_error.into()
    }
}

pub fn tool_error_from_anyhow(error: &AnyhowError) -> ToolError {
    if let Some(mut tool_error) = error
        .downcast_ref::<ToolError>()
        .or_else(|| {
            error
                .chain()
                .find_map(|cause| cause.downcast_ref::<ToolError>())
        })
        .cloned()
    {
        if tool_error.source_chain.is_empty() {
            tool_error.source_chain = collect_runtime_error_source_chain(error);
        }
        return tool_error;
    }

    let descriptor = describe_runtime_error(error);
    let details = (!descriptor.safe_context.is_empty()).then(|| json!(descriptor.safe_context));
    let kind =
        if descriptor.domain == RuntimeErrorDomain::Unknown && descriptor.code == "runtime_error" {
            "tool_execution_failed".to_string()
        } else {
            descriptor.code
        };
    ToolError {
        kind,
        message: descriptor.operator_message,
        domain: Some(descriptor.domain),
        details,
        recovery_hint: descriptor.recovery_hint,
        retryable: descriptor.retryable,
        source_chain: descriptor.source_chain,
    }
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
