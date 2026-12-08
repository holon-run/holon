use super::{
    bootstrap_guard_middleware, control, from_fn_with_state, get, origin_guard_middleware, post,
    session_auth_middleware, AppState, Arc, Router,
};

/// Management-only router when the durable queue cannot safely start.
///
/// It remounts existing management endpoints with the same guards, without
/// adding to the public route inventory or mounting business routes.
pub fn startup_queue_degraded_router(state: AppState) -> Router {
    let shared = Arc::new(state.clone());
    let api = Router::new()
        .route(
            "/control/runtime/readiness",
            get(control::runtime_readiness),
        )
        .route("/control/runtime/status", get(control::startup_status))
        .route("/control/runtime/config", get(control::runtime_config))
        .route("/control/runtime/shutdown", post(control::runtime_shutdown))
        .fallback(control::startup_queue_route_unavailable)
        .layer(from_fn_with_state(shared.clone(), session_auth_middleware))
        .layer(from_fn_with_state(
            shared.clone(),
            bootstrap_guard_middleware,
        ))
        .layer(from_fn_with_state(shared, origin_guard_middleware));
    holon_server::apply_http_layers(
        Router::new()
            .route("/health", get(control::health))
            .nest("/api", api)
            .fallback(control::startup_queue_route_unavailable),
        &state.host.config().api_cors,
    )
    .with_state(Arc::new(state))
}
