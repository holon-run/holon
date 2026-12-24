use std::{env, time::Duration};

use holon_domain::model_values::{
    built_in_provider_timeouts, ProviderTimeoutsConfig, MAX_PROVIDER_TIMEOUT_SECS,
};

use crate::config::ProviderRuntimeConfig;

pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_TEXT_HEADERS_TIMEOUT_SECS: u64 = 90;
pub const DEFAULT_BODY_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 300_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HttpTimeoutEnv {
    pub http_secs: Option<u64>,
    pub body_secs: Option<u64>,
    pub idle_ms: Option<u64>,
}

impl HttpTimeoutEnv {
    pub fn from_process_env() -> Self {
        Self::from_lookup(|name| env::var(name).ok())
    }

    pub fn from_lookup<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        Self {
            http_secs: parse_env_positive_secs(lookup("HOLON_PROVIDER_HTTP_TIMEOUT_SECS")),
            body_secs: parse_env_positive_secs(lookup("HOLON_PROVIDER_RESPONSE_BODY_TIMEOUT_SECS")),
            idle_ms: parse_env_positive_ms(lookup("HOLON_PROVIDER_STREAM_IDLE_TIMEOUT_MS")),
        }
    }
}

fn parse_env_positive_secs(raw: Option<String>) -> Option<u64> {
    raw.and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0 && *value <= MAX_PROVIDER_TIMEOUT_SECS)
}

fn parse_env_positive_ms(raw: Option<String>) -> Option<u64> {
    raw.and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HttpTimeouts {
    pub connect: Duration,
    pub request: Duration,
    pub text_headers: Duration,
    pub body: Duration,
    pub idle: Duration,
    pub total: Option<Duration>,
}

impl HttpTimeouts {
    #[cfg(test)]
    pub(crate) fn from_values(http: Option<u64>, body: Option<u64>, idle: Option<u64>) -> Self {
        Self::resolve_route(
            &ProviderTimeoutsConfig::EMPTY,
            HttpTimeoutEnv {
                http_secs: http,
                body_secs: body,
                idle_ms: idle,
            },
        )
    }

    /// Resolve effective timeouts per field with precedence:
    /// environment > endpoint > provider > built-in > global default.
    pub fn resolve(
        built_in: Option<ProviderTimeoutsConfig>,
        provider: Option<ProviderTimeoutsConfig>,
        endpoint: Option<ProviderTimeoutsConfig>,
        env: HttpTimeoutEnv,
    ) -> Self {
        let route = built_in
            .unwrap_or_default()
            .merged(&provider.unwrap_or_default())
            .merged(&endpoint.unwrap_or_default());
        Self::resolve_route(&route, env)
    }

    /// Resolve effective timeouts per field from an already-merged route
    /// override (`endpoint > provider > built-in`) plus environment overrides.
    pub fn resolve_route(route: &ProviderTimeoutsConfig, env: HttpTimeoutEnv) -> Self {
        let valid_secs = |value: Option<u64>| {
            value.filter(|value| *value > 0 && *value <= MAX_PROVIDER_TIMEOUT_SECS)
        };
        let valid_ms = |value: Option<u64>| value.filter(|value| *value > 0);
        let http = valid_secs(env.http_secs);
        let body_env = valid_secs(env.body_secs);
        let idle_env = valid_ms(env.idle_ms);

        Self {
            connect: Duration::from_secs(
                valid_secs(route.connect_secs).unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS),
            ),
            request: Duration::from_secs(
                http.or_else(|| valid_secs(route.request_secs))
                    .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS),
            ),
            text_headers: Duration::from_secs(
                http.or_else(|| valid_secs(route.text_headers_secs))
                    .unwrap_or(DEFAULT_TEXT_HEADERS_TIMEOUT_SECS),
            ),
            body: Duration::from_secs(
                body_env
                    .or(http)
                    .or_else(|| valid_secs(route.body_secs))
                    .unwrap_or(DEFAULT_BODY_TIMEOUT_SECS),
            ),
            idle: Duration::from_millis(
                idle_env
                    .or_else(|| valid_ms(route.idle_ms))
                    .unwrap_or(DEFAULT_STREAM_IDLE_TIMEOUT_MS),
            ),
            total: http
                .or_else(|| valid_secs(route.total_secs))
                .map(Duration::from_secs),
        }
    }

    /// Effective total cap for `RequestDeadline::FullRequest`: the smaller of
    /// `request` and any explicit `total` cap.
    pub fn full_request_total(&self) -> Duration {
        match self.total {
            Some(total) => self.request.min(total),
            None => self.request,
        }
    }
}

/// Merge built-in route timeout defaults with explicit route overrides carried
/// on `ProviderRuntimeConfig`.
pub fn effective_route_timeouts(provider_config: &ProviderRuntimeConfig) -> ProviderTimeoutsConfig {
    let built_in = built_in_provider_timeouts(
        provider_config.route_provider.as_str(),
        provider_config.route_endpoint.as_str(),
    )
    .unwrap_or_default();
    built_in.merged(&provider_config.timeouts)
}

pub fn resolve_http_timeouts(route: &ProviderTimeoutsConfig) -> HttpTimeouts {
    #[cfg(any(test, feature = "runtime-tests"))]
    if let Ok(timeouts) = HTTP_TIMEOUTS_OVERRIDE.try_with(|timeouts| *timeouts) {
        return timeouts;
    }
    #[cfg(any(test, feature = "runtime-tests"))]
    if let Ok(env) = HTTP_TIMEOUT_ENV_OVERRIDE.try_with(|env| *env) {
        return HttpTimeouts::resolve_route(route, env);
    }
    HttpTimeouts::resolve_route(route, HttpTimeoutEnv::from_process_env())
}

#[cfg(any(test, feature = "runtime-tests"))]
pub(super) fn http_timeouts() -> HttpTimeouts {
    resolve_http_timeouts(&ProviderTimeoutsConfig::EMPTY)
}

pub(super) fn oauth_legacy_total_timeout() -> Option<Duration> {
    #[cfg(any(test, feature = "runtime-tests"))]
    if let Ok(timeouts) = HTTP_TIMEOUTS_OVERRIDE.try_with(|timeouts| *timeouts) {
        return timeouts.total;
    }
    #[cfg(any(test, feature = "runtime-tests"))]
    if let Ok(env) = HTTP_TIMEOUT_ENV_OVERRIDE.try_with(|env| *env) {
        return env
            .http_secs
            .filter(|value| *value > 0 && *value <= MAX_PROVIDER_TIMEOUT_SECS)
            .map(Duration::from_secs);
    }
    HttpTimeoutEnv::from_process_env()
        .http_secs
        .map(Duration::from_secs)
}

#[cfg(any(test, feature = "runtime-tests"))]
tokio::task_local! {
    pub static HTTP_TIMEOUTS_OVERRIDE: HttpTimeouts;
    pub static HTTP_TIMEOUT_ENV_OVERRIDE: HttpTimeoutEnv;
}

#[cfg(test)]
mod tests;
