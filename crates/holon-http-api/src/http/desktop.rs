//! Explicit host desktop integration. File identity uses the browsing resolver.
use super::*;
use holon_server::origin::desktop_origin_allowed;

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DesktopCapabilities {
    reveal_in_finder: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevealFileRequest {
    workspace_id: String,
    execution_root_id: String,
    path: String,
}

pub(crate) async fn capabilities(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<DesktopCapabilities>, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    Ok(Json(DesktopCapabilities {
        reveal_in_finder: state.desktop_integration,
    }))
}

pub(crate) async fn reveal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RevealFileRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let authenticated_remote = state.require_control_token
        || state.host.config().auth.mode == crate::authentication::AuthenticationMode::Oidc;
    if !state.desktop_integration || !desktop_origin_allowed(&headers, true, authenticated_remote) {
        return Err(forbidden(
            "desktop integration is unavailable for this connection",
        ));
    }
    let root = workspace_files::resolve_workspace_root(
        &state,
        &request.workspace_id,
        Some(&request.execution_root_id),
    )?;
    let path = workspace_files::resolve_and_validate_path(&root.filesystem_path, &request.path)?;
    let path = std::fs::canonicalize(path).map_err(|_| not_found("file is unavailable"))?;
    let canonical_root =
        std::fs::canonicalize(&root.filesystem_path).map_err(|err| error_response(err.into()))?;
    if !path.starts_with(canonical_root) {
        return Err(forbidden("path escapes workspace root"));
    }
    // Fixed executable and argument vector, never a shell or client-provided absolute path.
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("/usr/bin/open")
            .arg("-R")
            .arg(path)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| error_response(anyhow!("Finder did not respond")))?
    .map_err(|err| error_response(err.into()))?;
    if !result.status.success() {
        return Err(error_response(anyhow!("could not reveal file in Finder")));
    }
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests;
