//! Timing and model attribution for provider attempt timelines.

use chrono::{DateTime, Utc};

use crate::{config::ModelRouteRef, provider::ProviderAttemptTimeline};

#[derive(Debug, Clone, Default)]
pub(super) struct ProviderAttemptModelState {
    pub(super) requested_model: Option<ModelRouteRef>,
    pub(super) active_model: Option<ModelRouteRef>,
    pub(super) fallback_active: bool,
}

pub(super) fn normalize_provider_attempt_timing(
    timeline: Option<ProviderAttemptTimeline>,
    started_at: DateTime<Utc>,
    completed_at: DateTime<Utc>,
    duration_ms: u64,
) -> Option<ProviderAttemptTimeline> {
    let mut timeline = timeline?;
    if timeline.attempts.len() != 1 {
        return Some(timeline);
    }

    for attempt in &mut timeline.attempts {
        if attempt.started_at.is_none() {
            attempt.started_at = Some(started_at);
        }
        if attempt.completed_at.is_none() {
            attempt.completed_at = Some(completed_at);
        }
        if attempt.duration_ms.is_none() {
            attempt.duration_ms = Some(duration_ms);
        }
    }
    Some(timeline)
}

pub(super) fn provider_attempt_model_state(
    timeline: Option<&ProviderAttemptTimeline>,
) -> ProviderAttemptModelState {
    let Some(timeline) = timeline else {
        return ProviderAttemptModelState::default();
    };
    let requested_model = (!timeline.requested_model_ref.is_empty())
        .then(|| ModelRouteRef::parse_compatible(&timeline.requested_model_ref).ok())
        .flatten();
    let active_model = timeline
        .active_model_ref
        .as_deref()
        .or(timeline.winning_model_ref.as_deref())
        .and_then(|model| ModelRouteRef::parse_compatible(model).ok());
    let fallback_active = requested_model
        .as_ref()
        .zip(active_model.as_ref())
        .is_some_and(|(requested, active)| requested != active);

    ProviderAttemptModelState {
        requested_model,
        active_model,
        fallback_active,
    }
}
