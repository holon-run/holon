use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use holon_domain::{WorkspaceReconcileReport, WorkspaceReconcileRequest};
use serde_json::Value;

use super::{
    authentication_error_response, authorize_control, control_actor, error_response, ApiJson,
    AppState,
};

pub(super) async fn reconcile(
    Path(workspace_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<WorkspaceReconcileRequest>,
) -> Result<Json<WorkspaceReconcileReport>, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    super::control::declared_control_caller(&headers)?;
    let actor = control_actor(&headers, &state).map_err(authentication_error_response)?;
    state
        .host
        .reconcile_workspace_roots(workspace_id, request.apply, actor.principal_id())
        .await
        .map(Json)
        .map_err(error_response)
}
