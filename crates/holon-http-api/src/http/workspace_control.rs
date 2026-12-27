//! Control-plane workspace state, switch, and worktree management endpoints
//! (#5425).
//!
//! These routes expose the same runtime logic as the `GetWorkspaceState`,
//! `SwitchWorkspace`, `CreateWorktree`, and `RemoveWorktree` built-in tools
//! over the peer control plane. The built-in tools are not removed. Admission
//! follows the peer control-plane contract: transport authentication via
//! `authorize_control`, fail-closed validation of the declared caller header,
//! and business checks that are independent of the declared caller.

use super::{
    agent_access_error, authentication_error_response, authorize_control, bad_request,
    control::declared_control_caller, control_admission_context, current_boundary_metadata,
    error_response, normalize_optional_non_empty, ApiJson, AppState,
};
use axum::{
    extract::{rejection::QueryRejection, Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use holon_client::wire::{
    CreateWorktreeExistingPolicy, CreateWorktreeRequest, RemoveWorktreeBranchPolicy,
    RemoveWorktreeRequest, SwitchWorkspaceRequest,
};
use holon_domain::{
    CreateWorktreeResult, RemoveWorktreeResult, SwitchWorkspaceResult, WorkspaceStateOptions,
    WorkspaceStateResult,
};
use holon_runtime::runtime::{
    ExistingWorktreePolicy, RuntimeHandle, WorkspaceSwitchAccessRequest, WorkspaceSwitchTarget,
    WorktreeBranchPolicy,
};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

type HttpResult<T> = Result<T, (StatusCode, Json<Value>)>;

/// GET `/api/control/agents/{agent_id}/workspace/state`
///
/// Read the target agent's active workspace, execution root, cwd, attached
/// workspaces, registered worktrees, and occupancy. Contract parity with the
/// `GetWorkspaceState` built-in tool.
pub async fn workspace_state(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    query: Result<Query<WorkspaceStateOptions>, QueryRejection>,
) -> HttpResult<Json<WorkspaceStateResult>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let _ = declared_control_caller(&headers)?;
    let Query(options) = query.map_err(|err| bad_request(err.body_text()))?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    Ok(Json(
        runtime
            .workspace_state_with_options(options)
            .await
            .map_err(error_response)?,
    ))
}

/// POST `/api/control/agents/{agent_id}/workspace/switch`
///
/// Switch the target agent's active workspace projection. Request body is
/// aligned with `SwitchWorkspaceArgs`: exactly one of `workspace_id`,
/// `execution_root_id`, or `path`, with optional `cwd`, non-exclusive `intent`
/// (`read` or `write`), and `exclusive: false`. Explicit `exclusive: true` or
/// legacy `access_mode: "exclusive_write"` is rejected before any mutation.
pub async fn workspace_switch(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<SwitchWorkspaceRequest>,
) -> HttpResult<Json<SwitchWorkspaceResult>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let declared_caller = declared_control_caller(&headers)?;
    let access = WorkspaceSwitchAccessRequest {
        intent: request.intent,
        exclusive: request.exclusive,
        legacy_access_mode: request.access_mode,
    };
    access.validate_before_mutation().map_err(error_response)?;
    let workspace_id = normalize_optional_non_empty(request.workspace_id);
    let execution_root_id = normalize_optional_non_empty(request.execution_root_id);
    let path = normalize_optional_non_empty(request.path);
    let selector_count = usize::from(workspace_id.is_some())
        + usize::from(execution_root_id.is_some())
        + usize::from(path.is_some());
    if selector_count != 1 {
        return Err(bad_request(format!(
            "workspace switch requires exactly one selector of workspace_id, execution_root_id, or path; got {selector_count}"
        )));
    }
    let target = if let Some(workspace_id) = workspace_id {
        WorkspaceSwitchTarget::WorkspaceId(workspace_id)
    } else if let Some(execution_root_id) = execution_root_id {
        WorkspaceSwitchTarget::ExecutionRootId(execution_root_id)
    } else {
        let path = PathBuf::from(path.expect("selector count checked"));
        if !path.is_dir() {
            return Err(bad_request(format!(
                "workspace path is not an existing directory: {}",
                path.display()
            )));
        }
        WorkspaceSwitchTarget::Path(path)
    };
    let cwd = normalize_optional_non_empty(request.cwd).map(PathBuf::from);
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    // `operator_instruction` reflects the authenticated control-plane
    // principal, never the declared caller agent: admission and business
    // effects stay identical across no declaration, caller A, and caller B
    // (peer control-plane matrix). This matches the operator semantics of
    // `workspace/exit` with `confirm_agent_home_recovery`.
    let result = runtime
        .switch_workspace_with_access(target, cwd, access, true)
        .await
        .map_err(error_response)?;
    append_workspace_control_audit(
        &state,
        &runtime,
        "workspace_switch_requested",
        &agent_id,
        declared_caller,
        json!({
            "workspace_id": result.workspace_id,
            "execution_root_id": result.execution_root_id,
            "disposition": result.disposition,
            "intent": result.intent,
            "exclusive": result.exclusive,
            "effective_access": result.effective_access,
        }),
    )
    .await?;
    Ok(Json(result))
}

/// POST `/api/control/agents/{agent_id}/worktrees`
///
/// Create (or safely reuse) a managed worktree from an attached workspace.
/// Request body is aligned with `CreateWorktreeArgs`.
pub async fn worktree_create(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CreateWorktreeRequest>,
) -> HttpResult<Json<CreateWorktreeResult>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let declared_caller = declared_control_caller(&headers)?;
    let workspace_id = request.workspace_id.trim().to_string();
    let branch = request.branch.trim().to_string();
    let base_ref = request.base_ref.trim().to_string();
    if workspace_id.is_empty() || branch.is_empty() || base_ref.is_empty() {
        return Err(bad_request(
            "worktree create requires non-empty workspace_id, branch, and base_ref",
        ));
    }
    let path = normalize_optional_non_empty(request.path);
    if let Some(value) = &path {
        if value.starts_with('~') || !std::path::Path::new(value).is_absolute() {
            return Err(bad_request(
                "worktree create `path` must be an absolute filesystem path; `~`, environment variables, and relative paths are not resolved",
            ));
        }
    }
    let on_existing = match request
        .on_existing
        .unwrap_or(CreateWorktreeExistingPolicy::Reuse)
    {
        CreateWorktreeExistingPolicy::Reuse => ExistingWorktreePolicy::Reuse,
        CreateWorktreeExistingPolicy::Error => ExistingWorktreePolicy::Error,
    };
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let result = runtime
        .create_worktree_for_workspace(
            &workspace_id,
            &branch,
            &base_ref,
            normalize_optional_non_empty(request.label).as_deref(),
            request.activate,
            on_existing,
            path.as_deref(),
        )
        .await
        .map_err(error_response)?;
    append_workspace_control_audit(
        &state,
        &runtime,
        "worktree_create_requested",
        &agent_id,
        declared_caller,
        json!({
            "workspace_id": workspace_id,
            "branch": branch,
            "base_ref": base_ref,
            "disposition": result.disposition,
            "created": result.created,
            "reused": result.reused,
            "activated": result.activated,
        }),
    )
    .await?;
    Ok(Json(result))
}

/// POST `/api/control/agents/{agent_id}/worktrees/remove`
///
/// Remove a registered worktree. Request body is aligned with
/// `RemoveWorktreeArgs`: exactly one of `execution_root_id` or `path`. The
/// registered-worktree validation, occupancy, and unmerged-branch protection
/// of the shared removal path apply unchanged.
pub async fn worktree_remove(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RemoveWorktreeRequest>,
) -> HttpResult<Json<RemoveWorktreeResult>> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let declared_caller = declared_control_caller(&headers)?;
    let execution_root_id = normalize_optional_non_empty(request.execution_root_id);
    let path = normalize_optional_non_empty(request.path);
    let selector_count = usize::from(execution_root_id.is_some()) + usize::from(path.is_some());
    if selector_count != 1 {
        return Err(bad_request(format!(
            "worktree remove requires exactly one selector of execution_root_id or path; got {selector_count}"
        )));
    }
    let path = path
        .map(PathBuf::from)
        .map(|path| {
            if !path.is_dir() {
                return Err(bad_request(format!(
                    "worktree path is not an existing directory: {}",
                    path.display()
                )));
            }
            Ok(path)
        })
        .transpose()?;
    let branch_policy = match request
        .branch_policy
        .unwrap_or(RemoveWorktreeBranchPolicy::Keep)
    {
        RemoveWorktreeBranchPolicy::Keep => WorktreeBranchPolicy::Keep,
        RemoveWorktreeBranchPolicy::DeleteIfMerged => WorktreeBranchPolicy::DeleteIfMerged,
    };
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let result = runtime
        .remove_worktree(
            execution_root_id.as_deref(),
            path.as_deref(),
            normalize_optional_non_empty(request.return_to).as_deref(),
            branch_policy,
            normalize_optional_non_empty(request.merged_into).as_deref(),
        )
        .await
        .map_err(error_response)?;
    append_workspace_control_audit(
        &state,
        &runtime,
        "worktree_remove_requested",
        &agent_id,
        declared_caller,
        json!({
            "execution_root_id": result.execution_root_id,
            "disposition": result.disposition,
            "removed": result.removed,
            "branch_deleted": result.branch_deleted,
        }),
    )
    .await?;
    Ok(Json(result))
}

async fn append_workspace_control_audit(
    state: &AppState,
    runtime: &RuntimeHandle,
    kind: &str,
    agent_id: &str,
    declared_caller: Option<&str>,
    mut detail: Value,
) -> HttpResult<()> {
    let admission_context = control_admission_context(state);
    let boundary = current_boundary_metadata(runtime)
        .await
        .map_err(error_response)?;
    if let Some(detail_object) = detail.as_object_mut() {
        detail_object.insert("target_agent_id".into(), json!(agent_id));
        if let Some(caller) = declared_caller {
            detail_object.insert("declared_caller".into(), json!(caller));
        }
        detail_object.insert("admission_context".into(), json!(admission_context));
        detail_object.insert("boundary".into(), json!(boundary));
    }
    runtime
        .append_audit_event(kind, detail)
        .await
        .map_err(error_response)?;
    Ok(())
}
