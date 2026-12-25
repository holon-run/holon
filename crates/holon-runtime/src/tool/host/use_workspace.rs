use super::serialize_success;
use crate::runtime::RuntimeHandle;
use crate::system::workspace_projection_kind_label;
use crate::system::WorkspaceProjectionKind;
use crate::system::WorkspaceUsageIntent;
use crate::tool::helpers::invalid_tool_input;
use crate::tool::helpers::normalize_optional_non_empty;
use crate::tool::helpers::parse_tool_args;
use crate::tool::helpers::validate_non_empty;
use crate::types::AuthorityClass;
use crate::types::UseWorkspaceResult;
use crate::types::AGENT_HOME_WORKSPACE_ID;
use crate::types::WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE;
use anyhow::Result;
use serde_json::json;
use serde_json::Value;
use std::path::PathBuf;

pub(crate) use holon_tools::builtins::use_workspace::*;

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    _agent_id: &str,
    _authority_class: &AuthorityClass,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    // Reject explicit legacy `access_mode: "exclusive_write"` before any state
    // mutation, while allowing legacy `access_mode: "shared_read"` read-only
    // calls to continue without exposing `access_mode` in the tool schema.
    let mut sanitized_input = input.clone();
    let mut legacy_shared_read = false;
    if let Some(obj) = sanitized_input.as_object_mut() {
        if let Some(raw_access_mode) = obj.remove("access_mode") {
            match raw_access_mode.as_str() {
                Some("exclusive_write") => {
                    return Err(invalid_tool_input(
                        NAME,
                        format!(
                            "UseWorkspace `access_mode=exclusive_write` is not supported: {WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE}"
                        ),
                        json!({
                            "field": "access_mode",
                            "access_mode": "exclusive_write",
                            "reason": "exclusivity_not_supported",
                        }),
                        WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE,
                    ));
                }
                Some("shared_read") => {
                    legacy_shared_read = true;
                }
                _ => {
                    return Err(invalid_tool_input(
                        NAME,
                        format!(
                            "UseWorkspace received unsupported legacy `access_mode`: {raw_access_mode}"
                        ),
                        json!({
                            "field": "access_mode",
                            "access_mode": raw_access_mode,
                            "reason": "invalid_access_mode",
                        }),
                        "migrate to SwitchWorkspace with `intent: \"read\" | \"write\"` and `exclusive: false`, or CreateWorktree for a separate worktree",
                    ));
                }
            }
        }
    }

    let args: UseWorkspaceArgs = parse_tool_args(NAME, &sanitized_input)?;
    if args.exclusive == Some(true) {
        return Err(invalid_tool_input(
            NAME,
            format!(
                "UseWorkspace `exclusive=true` is not supported: {WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE}"
            ),
            json!({
                "field": "exclusive",
                "exclusive": true,
                "reason": "exclusivity_not_supported",
            }),
            WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE,
        ));
    }

    let mode = args.mode.unwrap_or(UseWorkspaceModeArgs::Direct);
    if legacy_shared_read
        && (mode == UseWorkspaceModeArgs::Isolated
            || args.intent == Some(WorkspaceUsageIntent::Write))
    {
        return Err(invalid_tool_input(
            NAME,
            "UseWorkspace cannot combine legacy `shared_read` with isolated or write intent",
            json!({
                "field": "access_mode",
                "reason": "conflicting_workspace_intent",
            }),
            "use SwitchWorkspace with `intent: \"write\"` and `exclusive: false`, or keep read-only `shared_read` in direct mode",
        ));
    }
    if mode == UseWorkspaceModeArgs::Isolated && args.exclusive != Some(false) {
        return Err(invalid_tool_input(
            NAME,
            format!(
                "UseWorkspace `mode=isolated` historically implied exclusive write guarantees and cannot proceed without explicit non-exclusive negotiation (`exclusive: false`): {WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE}"
            ),
            json!({
                "field": "exclusive",
                "mode": "isolated",
                "reason": "non_exclusive_negotiation_required",
            }),
            "pass `\"exclusive\": false` to acknowledge non-exclusive writes on the legacy UseWorkspace entrypoint, or migrate to CreateWorktree / SwitchWorkspace",
        ));
    }

    let path = normalize_optional_non_empty(args.path);
    let workspace_id = normalize_optional_non_empty(args.workspace_id);
    if path.is_some() == workspace_id.is_some() {
        return Err(invalid_tool_input(
            NAME,
            "UseWorkspace requires exactly one of `path` or `workspace_id`",
            json!({
                "fields": ["path", "workspace_id"],
                "validation_error": "mutually exclusive workspace selector required",
            }),
            "call UseWorkspace with either {\"path\":\"/repo\"} or {\"workspace_id\":\"agent_home\"}, not both",
        ));
    }

    let projection_kind = match mode {
        UseWorkspaceModeArgs::Direct => WorkspaceProjectionKind::CanonicalRoot,
        UseWorkspaceModeArgs::Isolated => WorkspaceProjectionKind::GitWorktreeRoot,
    };
    let resolved_intent = if legacy_shared_read {
        WorkspaceUsageIntent::Read
    } else {
        args.intent.unwrap_or(match projection_kind {
            WorkspaceProjectionKind::CanonicalRoot => WorkspaceUsageIntent::Read,
            WorkspaceProjectionKind::GitWorktreeRoot => WorkspaceUsageIntent::Write,
        })
    };
    let access_mode = resolved_intent.to_persisted_access_mode();
    let cwd = normalize_optional_non_empty(args.cwd).map(PathBuf::from);
    let branch_name = match projection_kind {
        WorkspaceProjectionKind::CanonicalRoot => None,
        WorkspaceProjectionKind::GitWorktreeRoot => Some(
            normalize_optional_non_empty(args.isolation_label)
                .unwrap_or_else(|| "workspace".into()),
        ),
    };

    if let Some(workspace_id) = workspace_id {
        let workspace_id = validate_non_empty(workspace_id, NAME, "workspace_id")?;
        if workspace_id == AGENT_HOME_WORKSPACE_ID {
            if projection_kind != WorkspaceProjectionKind::CanonicalRoot {
                return Err(invalid_tool_input(
                    NAME,
                    "AgentHome can only be activated in direct mode",
                    json!({
                        "workspace_id": workspace_id,
                        "mode": mode_arg_label(mode),
                    }),
                    "call UseWorkspace with {\"workspace_id\":\"agent_home\"} and omit `mode`",
                ));
            }
            runtime.activate_agent_home(access_mode, cwd).await?;
        } else {
            let workspace = runtime
                .workspace_entry_for_use(&workspace_id)
                .await?
                .ok_or_else(|| {
                    invalid_tool_input(
                        NAME,
                        format!("workspace `{workspace_id}` was not found"),
                        json!({
                            "field": "workspace_id",
                            "workspace_id": workspace_id,
                            "validation_error": "workspace not found",
                        }),
                        "inspect the current agent state for attached workspace ids, or call UseWorkspace with a path",
                    )
                })?;
            runtime
                .enter_workspace(&workspace, projection_kind, access_mode, cwd, branch_name)
                .await?;
        }
    } else if let Some(path) = path {
        let path = validate_non_empty(path, NAME, "path")?;
        let path = PathBuf::from(&path);
        // Normalize and reject nonexistent paths before any state mutation.
        let normalized = crate::tool::helpers::normalize_path(&path)?;
        if !normalized.try_exists()? {
            return Err(invalid_tool_input(
                NAME,
                format!("path does not exist: {}", normalized.display()),
                json!({
                    "field": "path",
                    "path": normalized.display().to_string(),
                    "validation_error": "path does not exist",
                }),
                "call UseWorkspace with an existing directory path",
            ));
        }
        if !normalized.is_dir() {
            return Err(invalid_tool_input(
                NAME,
                format!("path is not a directory: {}", normalized.display()),
                json!({
                    "field": "path",
                    "path": normalized.display().to_string(),
                    "validation_error": "path is not a directory",
                }),
                "call UseWorkspace with an existing directory path",
            ));
        }
        if projection_kind == WorkspaceProjectionKind::CanonicalRoot {
            if let Some(existing_worktree) = runtime
                .attached_workspace_for_existing_git_worktree(&path)
                .await?
            {
                let default_cwd = crate::system::workspace::normalize_path(&path)?;
                runtime
                    .enter_existing_git_worktree(
                        &existing_worktree.workspace,
                        existing_worktree.worktree_root,
                        access_mode,
                        cwd.or(Some(default_cwd)),
                    )
                    .await?;
                let snapshot = runtime.execution_snapshot().await?;
                let state = runtime.agent_state().await?;
                let effective_access =
                    crate::runtime::workspace::resolve_effective_workspace_access(&state, None);
                let projection_kind_label = workspace_projection_kind_label(
                    snapshot
                        .projection_kind
                        .unwrap_or(WorkspaceProjectionKind::GitWorktreeRoot),
                );
                let isolation_label = existing_worktree
                    .suggested_isolation_label
                    .unwrap_or_else(|| "worktree".into());
                return serialize_success(
                    NAME,
                    &UseWorkspaceResult {
                        workspace_id: snapshot
                            .workspace_id
                            .unwrap_or_else(|| AGENT_HOME_WORKSPACE_ID.to_string()),
                        workspace_anchor: snapshot.workspace_anchor,
                        execution_root_id: snapshot.execution_root_id,
                        execution_root: snapshot.execution_root,
                        cwd: snapshot.cwd,
                        mode: mode_arg_label(mode).to_string(),
                        projection_kind: projection_kind_label.to_string(),
                        intent: Some(resolved_intent),
                        exclusive: Some(false),
                        effective_access: Some(effective_access),
                        summary_text: Some(format!(
                            "deprecated UseWorkspace compatibility path detected an existing git worktree for workspace {} (non-exclusive; concurrent writers can interfere); migrate to SwitchWorkspace with the returned execution_root_id. Legacy isolation hint: workspace_id={}, isolation_label={}.",
                            existing_worktree.workspace.workspace_id,
                            existing_worktree.workspace.workspace_id,
                            isolation_label
                        )),
                    },
                );
            }
        }
        let workspace = runtime.ensure_workspace_entry_for_path(path).await?;
        runtime.attach_workspace(&workspace).await?;
        runtime
            .enter_workspace(&workspace, projection_kind, access_mode, cwd, branch_name)
            .await?;
    }

    let snapshot = runtime.execution_snapshot().await?;
    let state = runtime.agent_state().await?;
    let effective_access =
        crate::runtime::workspace::resolve_effective_workspace_access(&state, None);
    let mode_label = mode_arg_label(mode);
    let projection_kind_label = workspace_projection_kind_label(projection_kind);
    serialize_success(
        NAME,
        &UseWorkspaceResult {
            workspace_id: snapshot
                .workspace_id
                .unwrap_or_else(|| AGENT_HOME_WORKSPACE_ID.to_string()),
            workspace_anchor: snapshot.workspace_anchor,
            execution_root_id: snapshot.execution_root_id,
            execution_root: snapshot.execution_root,
            cwd: snapshot.cwd,
            mode: mode_label.to_string(),
            projection_kind: projection_kind_label.to_string(),
            intent: Some(resolved_intent),
            exclusive: Some(false),
            effective_access: Some(effective_access),
            summary_text: Some(format!(
                "deprecated UseWorkspace compatibility path used {mode_label} mode and {projection_kind_label} projection (intent={}, exclusive=false; writes are non-exclusive and concurrent writers can interfere); migrate to AttachWorkspace/SwitchWorkspace/CreateWorktree",
                crate::system::workspace_usage_intent_label(resolved_intent),
            )),
        },
    )
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
