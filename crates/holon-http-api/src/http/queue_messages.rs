//! Pending-queue management HTTP surface (issue #5859):
//! diagnostics, promote, inject, discard.

use super::*;

use holon_client::wire::{
    DiscardQueueMessageRequest, InjectQueueMessageRequest, QueueMessagesQuery,
};

use crate::runtime_db::queue_messages::QueueMessageActionError;

pub async fn list(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<QueueMessagesQuery>,
) -> AxumResponse {
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    if let Err(error) = query.cursor_offset() {
        return bad_request(error).into_response();
    }
    let host = state.host.clone();
    let agent_id = agent_id.clone();
    let outcome =
        tokio::task::spawn_blocking(move || host.runtime_db().queue_messages(&agent_id, &query))
            .await;
    match outcome {
        Ok(Ok(Some(page))) => Json(page).into_response(),
        Ok(Ok(None)) => not_found("agent not found").into_response(),
        Ok(Err(error)) => error_response(error).into_response(),
        Err(error) => error_response(error.into()).into_response(),
    }
}

pub async fn inspect(
    Path((agent_id, message_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> AxumResponse {
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let host = state.host.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        host.runtime_db()
            .inspect_queue_message(&agent_id, &message_id)
    })
    .await;
    match outcome {
        Ok(Ok(Some(inspection))) => Json(inspection).into_response(),
        Ok(Ok(None)) => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new(
                "message_not_found",
                "The message is not pending for this agent.",
            )
            .retryable(false),
        )
        .into_response(),
        Ok(Err(error)) => error_response(error).into_response(),
        Err(error) => error_response(error.into()).into_response(),
    }
}

pub async fn promote(
    Path((agent_id, message_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> AxumResponse {
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let host = state.host.clone();
    let agent_for_nudge = agent_id.clone();
    let now = chrono::Utc::now();
    let outcome = tokio::task::spawn_blocking(move || {
        host.runtime_db()
            .promote_queue_message(&agent_id, &message_id, now)
    })
    .await;
    match outcome {
        Ok(Ok(Ok(response))) => {
            nudge_scheduling(&state, &agent_for_nudge).await;
            Json(response).into_response()
        }
        Ok(Ok(Err(error))) => action_error(error).into_response(),
        Ok(Err(error)) => error_response(error).into_response(),
        Err(error) => error_response(error.into()).into_response(),
    }
}

pub async fn inject(
    Path((agent_id, message_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    ApiJson(request): ApiJson<InjectQueueMessageRequest>,
) -> AxumResponse {
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let host = state.host.clone();
    let agent_for_nudge = agent_id.clone();
    let expected = request.expected_turn_id.clone();
    let now = chrono::Utc::now();
    let outcome = tokio::task::spawn_blocking(move || {
        host.runtime_db()
            .inject_queue_message(&agent_id, &message_id, expected.as_deref(), now)
    })
    .await;
    match outcome {
        Ok(Ok(Ok(response))) => {
            nudge_scheduling(&state, &agent_for_nudge).await;
            Json(response).into_response()
        }
        Ok(Ok(Err(error))) => action_error(error).into_response(),
        Ok(Err(error)) => error_response(error).into_response(),
        Err(error) => error_response(error.into()).into_response(),
    }
}

pub async fn discard(
    Path((agent_id, message_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    ApiJson(request): ApiJson<DiscardQueueMessageRequest>,
) -> AxumResponse {
    if let Err(error) = authorize_control(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let host = state.host.clone();
    let reason = request.reason.clone();
    let confirm = request.confirm;
    let now = chrono::Utc::now();
    let outcome = tokio::task::spawn_blocking(move || {
        host.runtime_db()
            .discard_queue_message(&agent_id, &message_id, &reason, confirm, now)
    })
    .await;
    match outcome {
        Ok(Ok(Ok(response))) => Json(response).into_response(),
        Ok(Ok(Err(error))) => action_error(error).into_response(),
        Ok(Err(error)) => error_response(error).into_response(),
        Err(error) => error_response(error.into()).into_response(),
    }
}

/// Best-effort scheduler re-evaluation after promote/inject. Never fails the
/// request: the durable ordering change survives restarts.
async fn nudge_scheduling(state: &AppState, agent_id: &str) {
    if let Ok(runtime) = state.host.get_public_agent(agent_id).await {
        runtime.wake_for_post_commit_reconciliation();
    }
}

fn action_error(error: QueueMessageActionError) -> axum::response::Response {
    match error {
        QueueMessageActionError::NotFound => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new(
                "message_not_found",
                "The message is not pending for this agent.",
            )
            .retryable(false),
        )
        .into_response(),
        QueueMessageActionError::Rejected(rejection) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(rejection.code, rejection.message).retryable(false),
        )
        .into_response(),
    }
}
