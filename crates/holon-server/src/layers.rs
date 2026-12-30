use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Body,
    extract::MatchedPath,
    http::{header::ETAG, HeaderName, HeaderValue, Method, Request as AxumRequest, Response},
    middleware::{from_fn, map_response, Next},
    Router,
};
use holon_config::ApiCorsConfigFile;
use tower_http::{
    classify::ServerErrorsFailureClass,
    compression::CompressionLayer,
    cors::{AllowOrigin, CorsLayer},
    trace::TraceLayer,
};
use tracing::{error, info, warn, Span};

use crate::{
    error::{
        runtime_error_domain_str, scope_http_error_metadata, HttpErrorMetadataSlot,
        HttpRequestBodyRejection, HttpServerErrorMetadata,
    },
    response::{
        add_retry_after_to_service_unavailable, classify_slow_or_large_response,
        large_response_warn_bytes,
    },
};

mod in_flight;

use in_flight::InFlightLayer;

#[derive(Debug, Clone)]
struct HttpRequestCorrelation {
    request_id: String,
    method: Method,
    route: String,
}

const REQUEST_ID_HEADER: HeaderName = HeaderName::from_static("x-request-id");

async fn http_request_diagnostics_middleware(
    request: AxumRequest<Body>,
    next: Next,
) -> Response<Body> {
    let request_id = holon_domain::ids::runtime_id("req");
    let method = request.method().clone();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| matched.as_str().to_owned())
        .unwrap_or_else(|| "<unmatched>".to_owned());
    Span::current().record("request_id", request_id.as_str());

    let metadata_slot = Arc::new(Mutex::new(HttpErrorMetadataSlot::default()));
    let mut response = scope_http_error_metadata(metadata_slot.clone(), next.run(request)).await;

    if let Ok(header_value) = HeaderValue::from_str(&request_id) {
        response
            .headers_mut()
            .insert(REQUEST_ID_HEADER, header_value);
    }
    if response.status().is_server_error()
        && response
            .extensions()
            .get::<HttpServerErrorMetadata>()
            .is_none()
    {
        if let Some(metadata) = metadata_slot
            .lock()
            .ok()
            .and_then(|mut guard| guard.server_error.take())
        {
            response.extensions_mut().insert(metadata);
        }
    }
    // Only a 4xx picks up the static `extract_json` rejection label. A handler
    // that turned the rejection into a 2xx/5xx leaves it behind so unrelated
    // responses are never cross-labeled.
    if response.status().is_client_error()
        && response
            .extensions()
            .get::<HttpRequestBodyRejection>()
            .is_none()
    {
        if let Some(rejection) = metadata_slot
            .lock()
            .ok()
            .and_then(|mut guard| guard.request_body_rejection.take())
        {
            response.extensions_mut().insert(rejection);
        }
    }
    response.extensions_mut().insert(HttpRequestCorrelation {
        request_id,
        method,
        route,
    });
    response
}

pub fn apply_http_layers<S>(router: Router<S>, cors: &ApiCorsConfigFile) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router
        .layer(api_cors_layer(cors))
        .layer(CompressionLayer::new())
        .layer(map_response(add_retry_after_to_service_unavailable))
        .layer(from_fn(http_request_diagnostics_middleware))
        // In-flight accounting wraps the route but sits inside the trace layer,
        // so the request span is already entered when `call` accepts the
        // request and the response callbacks observe the returned unit.
        .layer(InFlightLayer::shared())
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &AxumRequest<axum::body::Body>| {
                    // Use only the static route template (never raw URI or query)
                    // so HTTP spans and 5xx ERROR records cannot leak path tokens
                    // or arbitrary URI parameters.
                    let route = request
                        .extensions()
                        .get::<MatchedPath>()
                        .map(MatchedPath::as_str)
                        .unwrap_or("<unmatched>");
                    // Metadata-only client attribution: a bounded user agent
                    // plus the observer principal recorded during
                    // authentication. Together they let journal records answer
                    // "which client polls which route" without process
                    // forensics; no request body is captured.
                    let user_agent = request
                        .headers()
                        .get(axum::http::header::USER_AGENT)
                        .and_then(|value| value.to_str().ok())
                        .map(|value| value.chars().take(120).collect::<String>());
                    let span = tracing::info_span!(
                        target: "holon::http",
                        "http_request",
                        request_id = tracing::field::Empty,
                        method = %request.method(),
                        route,
                        user_agent = tracing::field::Empty,
                        observer_principal = tracing::field::Empty,
                        status = tracing::field::Empty,
                        response_bytes = tracing::field::Empty,
                        elapsed_ms = tracing::field::Empty,
                        in_flight = tracing::field::Empty,
                    );
                    if let Some(user_agent) = user_agent {
                        span.record("user_agent", user_agent.as_str());
                    }
                    span
                })
                .on_response(
                    |response: &Response<axum::body::Body>,
                     elapsed: std::time::Duration,
                     span: &Span| {
                        // Response headers are ready: return the unit here and
                        // log the post-return value. Streamed bodies and
                        // upgrades no longer change the counter.
                        let in_flight = in_flight::current_http_in_flight_requests();
                        let response_bytes = response
                            .headers()
                            .get(axum::http::header::CONTENT_LENGTH)
                            .and_then(|value| value.to_str().ok())
                            .and_then(|value| value.parse::<usize>().ok());
                        let status = response.status();
                        let elapsed_ms = elapsed.as_millis() as u64;
                        span.record("status", status.as_u16());
                        span.record("elapsed_ms", elapsed_ms);
                        span.record("in_flight", in_flight);
                        if let Some(bytes) = response_bytes {
                            span.record("response_bytes", bytes);
                        }

                        if status.is_server_error() {
                            let correlation = response.extensions().get::<HttpRequestCorrelation>();
                            let request_id = correlation
                                .map(|c| c.request_id.as_str())
                                .unwrap_or("<missing>");
                            let method =
                                correlation.map(|c| c.method.as_str()).unwrap_or("UNKNOWN");
                            let route = correlation
                                .map(|c| c.route.as_str())
                                .unwrap_or("<unmatched>");
                            let fallback;
                            let metadata =
                                match response.extensions().get::<HttpServerErrorMetadata>() {
                                    Some(metadata) => metadata,
                                    None => {
                                        fallback =
                                            HttpServerErrorMetadata::fallback_for_status(status);
                                        &fallback
                                    }
                                };
                            error!(
                                target: "holon::http",
                                request_id,
                                method,
                                route,
                                status = status.as_u16(),
                                elapsed_ms,
                                response_bytes,
                                in_flight,
                                stage = %metadata.stage,
                                category = metadata.category,
                                domain = runtime_error_domain_str(metadata.domain),
                                reason_code = %metadata.reason_code,
                                retryable = metadata.retryable,
                                commit_state = metadata.commit_state.as_str(),
                                agent_id = metadata.agent_id.as_deref(),
                                identity_incarnation = metadata.identity_incarnation,
                                message_id = metadata.message_id.as_deref(),
                                delivery_id = metadata.delivery_id.as_deref(),
                                "HTTP 5xx response"
                            );
                        } else {
                            let route = response
                                .extensions()
                                .get::<HttpRequestCorrelation>()
                                .map(|c| c.route.as_str())
                                .unwrap_or("<unmatched>");
                            let rejection = response.extensions().get::<HttpRequestBodyRejection>();
                            if let Some(reason) =
                                classify_slow_or_large_response(route, elapsed, response_bytes)
                            {
                                match rejection {
                                    Some(rejection) => warn!(
                                        target: "holon::http",
                                        status = status.as_u16(),
                                        reason = reason.as_str(),
                                        elapsed_ms,
                                        response_bytes,
                                        large_threshold_bytes = large_response_warn_bytes(route),
                                        in_flight,
                                        stage = HttpRequestBodyRejection::STAGE,
                                        reason_code = rejection.reason_code,
                                        "slow or large HTTP response"
                                    ),
                                    None => warn!(
                                        target: "holon::http",
                                        status = status.as_u16(),
                                        reason = reason.as_str(),
                                        elapsed_ms,
                                        response_bytes,
                                        large_threshold_bytes = large_response_warn_bytes(route),
                                        in_flight,
                                        "slow or large HTTP response"
                                    ),
                                }
                            } else {
                                match rejection {
                                    Some(rejection) => info!(
                                        target: "holon::http",
                                        status = status.as_u16(),
                                        elapsed_ms,
                                        response_bytes,
                                        in_flight,
                                        stage = HttpRequestBodyRejection::STAGE,
                                        reason_code = rejection.reason_code,
                                        "HTTP response"
                                    ),
                                    None => info!(
                                        target: "holon::http",
                                        status = status.as_u16(),
                                        elapsed_ms,
                                        response_bytes,
                                        in_flight,
                                        "HTTP response"
                                    ),
                                }
                            }
                        }
                    },
                )
                .on_failure(
                    |failure: ServerErrorsFailureClass,
                     elapsed: std::time::Duration,
                     span: &Span| {
                        if matches!(failure, ServerErrorsFailureClass::Error(_)) {
                            let in_flight = in_flight::current_http_in_flight_requests();
                            span.record("elapsed_ms", elapsed.as_millis() as u64);
                            span.record("in_flight", in_flight);
                            warn!(
                                target: "holon::http",
                                %failure,
                                elapsed_ms = elapsed.as_millis() as u64,
                                in_flight,
                                "HTTP request failed before response"
                            );
                        }
                    },
                ),
        )
}

fn api_cors_layer(config: &ApiCorsConfigFile) -> CorsLayer {
    if !config.enabled() {
        return CorsLayer::new();
    }

    let methods = config
        .allowed_methods
        .iter()
        .filter_map(|method| method.parse::<Method>().ok())
        .collect::<Vec<_>>();
    let headers = config
        .allowed_headers
        .iter()
        .filter_map(|header| header.parse::<HeaderName>().ok())
        .collect::<Vec<_>>();

    let allow_origin = if config.allowed_origins.iter().any(|origin| origin == "*") {
        AllowOrigin::any()
    } else {
        let configured_origins = config
            .allowed_origins
            .iter()
            .filter_map(|origin| origin.parse::<HeaderValue>().ok())
            .collect::<Vec<_>>();
        AllowOrigin::predicate(move |origin, _| {
            is_default_localhost_cors_origin(origin) || configured_origins.contains(origin)
        })
    };

    let mut layer = CorsLayer::new()
        .allow_origin(allow_origin)
        // Conditional conversation revalidation reads the ETag header; without
        // exposing it, cross-origin clients silently degrade to full 200s.
        .expose_headers([
            ETAG,
            REQUEST_ID_HEADER,
            HeaderName::from_static("x-holon-agent-id"),
            HeaderName::from_static("x-holon-agent-incarnation"),
            HeaderName::from_static(holon_domain::runtime_event::EVENT_CONTRACT_VERSION_HEADER),
        ])
        .allow_methods(methods)
        .allow_headers(headers)
        .max_age(Duration::from_secs(config.max_age_seconds()));

    if config.allow_credentials() {
        layer = layer.allow_credentials(true);
    }

    layer
}

fn is_default_localhost_cors_origin(origin: &HeaderValue) -> bool {
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let Ok(origin) = url::Url::parse(origin) else {
        return false;
    };
    if !matches!(origin.scheme(), "http" | "https") {
        return false;
    }
    if origin.path() != "/" || origin.query().is_some() || origin.fragment().is_some() {
        return false;
    }
    match origin.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(addr)) => addr == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(addr)) => addr == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    }
}
#[cfg(test)]
fn redact_request_path(path: &str) -> String {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() == 5
        && parts[1] == "api"
        && parts[2] == "callbacks"
        && matches!(parts[3], "enqueue" | "wake")
    {
        return format!("/api/callbacks/{}/<redacted>", parts[3]);
    }
    if parts.len() == 5 && parts[1] == "api" && parts[2] == "inbox" && parts[3] == "webhooks" {
        return "/api/inbox/webhooks/<redacted>".to_string();
    }
    path.to_string()
}

#[cfg(test)]
mod tests;
