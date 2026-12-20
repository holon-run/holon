use super::*;
use holon_server::web::{accepts_spa_html, login_page_response, normalize_web_asset_path};

pub async fn web_or_not_found_handler(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> AxumResponse {
    if matches!(method, Method::GET | Method::HEAD) {
        let head_only = method == Method::HEAD;
        let request_path = uri.path().trim_start_matches('/');
        if normalize_web_asset_path(request_path)
            .is_some_and(|path| matches!(path.split('/').next(), Some("api" | "apps")))
        {
            return not_found("Not Found").into_response();
        }
        if request_path == "login" {
            if let Some(response) =
                web_asset_response(&state, "index.html", &headers, head_only).await
            {
                return response;
            }
            return login_page_response(head_only);
        }
        if !request_path.is_empty() {
            if let Some(response) =
                web_asset_response(&state, request_path, &headers, head_only).await
            {
                return response;
            }
        }
        if accepts_spa_html(request_path, &headers) {
            if state.host.config().auth.mode == crate::authentication::AuthenticationMode::Oidc {
                match super::authenticate_session(&headers, &state) {
                    Ok(_) => {}
                    Err(AuthenticationError::Rejected(_)) => {
                        return (
                            StatusCode::FOUND,
                            [(LOCATION, HeaderValue::from_static("/login"))],
                        )
                            .into_response();
                    }
                    Err(error @ AuthenticationError::Infrastructure(_)) => {
                        return authentication_error_response(error).into_response();
                    }
                }
            }
            if request_path.is_empty() && state.host.bootstrap_mode_active() {
                return (
                    StatusCode::FOUND,
                    [(LOCATION, HeaderValue::from_static("/settings"))],
                )
                    .into_response();
            }
            if let Some(response) =
                web_asset_response(&state, "index.html", &headers, head_only).await
            {
                return response;
            }
        }
    }
    not_found("Not Found").into_response()
}

pub(crate) async fn web_asset_response(
    state: &AppState,
    request_path: &str,
    headers: &HeaderMap,
    head_only: bool,
) -> Option<AxumResponse> {
    holon_server::web::web_asset_response(
        state.web_dist.as_deref().map(PathBuf::as_path),
        request_path,
        headers,
        head_only,
    )
    .await
}

#[cfg(test)]
mod tests;
