use super::*;
use crate::types::{ChildAgentWorkspaceMode, TaskRecoverySpec};
#[test]
fn legacy_contract_is_borrowed_and_does_not_grant_invocation_spawn() {
    let invocation = TaskRecoverySpec::AgentInvocation {
        summary: "same".into(),
        prompt: "same".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        target_agent_id: None,
        created_new_subagent: true,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: AgentLifecycleDisposition::DeleteOnTerminal,
    };
    assert!(!accepted_child_spawn_command(
        Some(&invocation),
        "same",
        &AuthorityClass::OperatorInstruction,
        false,
        AgentLifecycleDisposition::DeleteOnTerminal
    ));
    assert!(!accepted_child_spawn_command(
        None,
        "same",
        &AuthorityClass::OperatorInstruction,
        false,
        AgentLifecycleDisposition::DeleteOnTerminal
    ));
}
