//! Provider availability never owns the input, task result, or business wait.

use std::sync::{Arc, Mutex};

use anyhow::{anyhow, ensure, Context, Result};
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};

use crate::{
    config::{ModelRouteCapability, ModelRouteRef},
    domain::execution_protocol::{ExecutionAttempt, ExecutionProtocolState},
    provider::{
        build_candidate, classify_provider_error, provider_error_is_http_context_length_exceeded,
        provider_transport_diagnostics, ProviderDispatchGuard, ProviderFailureKind,
        ProviderThrottleKind, ProviderTurnResponse,
    },
    runtime_db::provider_admission::{
        legacy_quota_scope, quota_scopes, ProviderAdmissionLease, ProviderAdmissionScope,
        ProviderCooldownCause, ProviderCooldownPolicy, ProviderDispatchPause, ProviderQueueParking,
        ProviderRecoveryAdmissionPreview, ProviderRecoveryBinding, ProviderRecoveryBudgetKind,
        ProviderRecoveryBudgetState, ProviderRecoveryDispatch, ProviderRecoveryDispatchAdmission,
        ProviderRecoveryDispatchDenial, ProviderRecoveryEpisode, ProviderRecoveryRequestOutcome,
        TransientParking,
    },
    runtime_db::RuntimeDb,
    types::{
        AdmissionContext, AgentState, AgentStatus, AuditEvent, AuthorityClass, BriefRecord,
        MessageEnvelope, MessageKind, MessageOrigin,
    },
};

use super::{resident_input_evidence::CapturedInputEvidence, RuntimeHandle, RuntimeInner};

// A lease permits controlled takeover after a crashed owner, not exactly-once
// external IO and not a new wall-clock timeout for a streaming model request.
const PROBE_LEASE: Duration = Duration::minutes(10);

fn is_pre_output_context_rejection(error: &anyhow::Error) -> bool {
    use holon_provider::provider::{
        provider_error_normalized_token_usage, provider_error_token_usage,
    };

    provider_error_is_http_context_length_exceeded(error)
        && classify_provider_error(error).kind == ProviderFailureKind::ContractError
        && provider_transport_diagnostics(error).is_some_and(|diagnostics| {
            diagnostics.stage == "response_status"
                && matches!(diagnostics.status, Some(400 | 413))
                && diagnostics.response_stream_started == Some(false)
        })
        && provider_error_token_usage(error).is_none_or(|usage| usage.output_tokens == 0)
        && provider_error_normalized_token_usage(error).is_none_or(|usage| {
            usage.output_tokens == 0 && usage.reasoning_tokens.unwrap_or(0) == 0
        })
}

mod local_failure;
pub(super) use local_failure::local_dispatch_failure_settlement;

#[derive(Debug, Clone)]
struct Candidate {
    model: ModelRouteRef,
    scopes: Vec<ProviderAdmissionScope>,
    quota: Option<ProviderAdmissionScope>,
    rate_limit: ProviderAdmissionScope,
    connection: ProviderAdmissionScope,
    request: ProviderAdmissionScope,
    payment: ProviderAdmissionScope,
    contract: ProviderAdmissionScope,
}

struct Chain {
    fingerprint: String,
    candidates: Vec<Candidate>,
}

pub(super) enum ProviderTurnGate {
    Bypass,
    Granted(Arc<ProviderTurnAdmission>),
    /// The park event belongs to the original writer, so it is returned
    /// instead of appended outside the qualified Audit transaction.
    Parked(Option<AuditEvent>),
}

enum ProviderCandidateSelection {
    Granted(Arc<ProviderTurnAdmission>),
    Exhausted,
    Cooling {
        not_before: DateTime<Utc>,
        untried: bool,
        source: Option<TransientParking>,
    },
}

pub(super) enum CoolingContinuation {
    Reselect(ModelRouteRef),
    RetrySame,
    Interject,
}

enum CoolingReplanOutcome {
    Reselect(ModelRouteRef),
    Wait(DateTime<Utc>, Option<TransientParking>),
}

#[derive(Debug, thiserror::Error)]
#[error("provider admission deferred before dispatch: {0}")]
struct DispatchDeferred(LocalDispatchDenial, Option<Box<ProviderDispatchPause>>);

fn dispatch_denial(error: &anyhow::Error) -> Option<&DispatchDeferred> {
    // Anyhow typed context carries the latest denial but is not a source node.
    error.downcast_ref::<DispatchDeferred>().or_else(|| {
        error
            .chain()
            .find_map(|source| source.downcast_ref::<DispatchDeferred>())
    })
}

pub(super) fn dispatch_pause(error: &anyhow::Error) -> Option<&ProviderDispatchPause> {
    if !crate::provider::is_dispatch_guard_rejected(error) {
        return None;
    }
    dispatch_denial(error)?.1.as_deref()
}

/// User-facing summary for a confirmed local dispatch admission rejection.
///
/// Returns `None` unless the error already carries the
/// `provider_dispatch_rejected` descriptor, so provider IO failures keep their
/// real failure text. The summary avoids internal message-kind and transport
/// jargon; the descriptor, audit events, and source chain stay untouched.
pub(super) fn local_dispatch_rejection_user_summary(error: &anyhow::Error) -> Option<String> {
    let descriptor = crate::runtime_error::describe_runtime_error(error);
    if descriptor.code != "provider_dispatch_rejected" {
        return None;
    }
    let denial = dispatch_denial(error).map(|deferred| deferred.0);
    if matches!(
        denial,
        Some(LocalDispatchDenial::Dispatch(
            ProviderRecoveryDispatchDenial::StaleExecution(
                crate::runtime_db::provider_admission::ProviderDispatchRejection::WorkItemRevisionMismatch
                | crate::runtime_db::provider_admission::ProviderDispatchRejection::WorkItemRevisionDrift
            )
        ))
    ) {
        return Some(
            "The input was received, but this model send was blocked by a local source revision fault. \
             The WorkItem re-enters the queue automatically from a fresh snapshot; \
             persistent faults pause it until the blocker is cleared."
                .into(),
        );
    }
    if is_scope_already_attempted(denial) {
        return Some(scope_already_attempted_summary(&descriptor));
    }
    let base = match denial {
        Some(LocalDispatchDenial::CooldownUnsafe) => return Some(
            "Provider cooldown exceeds the remaining turn budget. Automatic replay is unsafe. Review prior requests and tool effects before retrying.".into()
        ),
        Some(LocalDispatchDenial::CooldownPersistenceFailed) => return Some(
            "Provider recovery could not be saved. Check retained input and storage before retrying manually.".into()
        ),
        Some(LocalDispatchDenial::CooldownRecheckScheduled) => return Some(
            "Provider cooldown outlived the in-process wait. A recheck was parked; the queue resumes automatically at the cooled deadline without replaying completed tool results.".into()
        ),
        Some(LocalDispatchDenial::ScopeCooling { .. }) => {
            "The model channel is cooling down. This send was blocked."
        }
        Some(LocalDispatchDenial::UnknownDispatch) => {
            "A previous model request has an unknown outcome. This send was blocked."
        }
        Some(LocalDispatchDenial::Dispatch(ProviderRecoveryDispatchDenial::StaleAdmission)) => {
            "Model admission could not be verified. This send was blocked."
        }
        Some(_) => "A local safety check blocked this model send.",
        // Legacy diagnostics cannot prove a reason or whether this send occurred.
        None => "The model request could not continue.",
    };
    let execution_reentry = descriptor
        .safe_context
        .get("recovery_disposition")
        .is_some_and(|disposition| disposition == "execution_reentry");
    Some(if execution_reentry {
        format!(
            "{base} The WorkItem re-enters the queue automatically after this pre-IO stop; \
             persistent conflicts pause it until the blocker is cleared."
        )
    } else {
        format!("{base} Check the diagnostics for recovery status.")
    })
}

/// A same-scope repeat inside one recovery episode: the guard rejects the
/// second send by design, but the summary must name the provider cause, not a
/// local safety check. Both the dispatch guard and the candidate preview can
/// surface this denial.
fn is_scope_already_attempted(denial: Option<LocalDispatchDenial>) -> bool {
    matches!(
        denial,
        Some(
            LocalDispatchDenial::Dispatch(ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted)
                | LocalDispatchDenial::Reservation(
                    ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted
                )
        )
    )
}

/// A provider response that stopped at the output token limit while carrying
/// no usable text and no complete tool call.
fn is_empty_output_truncation(response: &ProviderTurnResponse) -> bool {
    // The transport reports the provider's own output-limit stop reason. The
    // empty-response classifiers keep the wire value ("length" for OpenAI chat
    // completions); only runtime-created responses use the normalized ones.
    if !matches!(
        response.stop_reason.as_deref(),
        Some("max_tokens") | Some("max_output_tokens") | Some("length")
    ) {
        return false;
    }
    !response.blocks.iter().any(|block| match block {
        crate::provider::ModelBlock::Text { text } => !text.trim().is_empty(),
        crate::provider::ModelBlock::ToolUse { id, name, .. } => !id.is_empty() && !name.is_empty(),
        _ => false,
    })
}

/// Build the same-scope repeat explanation from sanitized safe-context fields
/// (`cause_code`, `model_ref`, `status`, `next_retry_at`).
///
/// Without retained evidence the summary may only state that local admission
/// stopped this send before provider IO. A same-scope repeat is not proof of an
/// earlier channel failure, so it never infers one or promises a cooldown
/// window. Retained cause and server `Retry-After` evidence keep the #4300
/// 401/403/429 explanation.
fn scope_already_attempted_summary(
    descriptor: &crate::runtime_error::RuntimeErrorDescriptor,
) -> String {
    let cause = descriptor
        .safe_context
        .get("cause_code")
        .map(String::as_str);
    let route = descriptor.safe_context.get("model_ref").map(String::as_str);
    let retry_at = descriptor
        .safe_context
        .get("next_retry_at")
        .map(String::as_str);
    let status = descriptor.safe_context.get("status").map(String::as_str);
    let Some(cause) = cause else {
        return "This model request was stopped by local admission before any provider \
                request was sent."
            .to_string();
    };

    let mut text = match route {
        Some(route) if cause == "auth_error" => {
            format!("The provider rejected the credential for model route {route}.")
        }
        None if cause == "auth_error" => {
            "The provider rejected the credential for this model route.".to_string()
        }
        Some(route) => {
            format!("Model route {route} already failed in this recovery episode (cause: {cause}).")
        }
        None => {
            format!("This model route already failed in this recovery episode (cause: {cause}).")
        }
    };
    if let Some(status) = status {
        text.push_str(&format!(" The upstream returned HTTP {status}."));
    }
    text.push_str(
        " This send was stopped by local admission before any provider request was sent.",
    );
    if let Some(retry_at) = retry_at {
        text.push_str(&format!(" The provider asked to retry after {retry_at}."));
    }
    text
}

#[derive(Clone, Copy)]
enum ProviderPauseDisposition {
    Waiting,
    SuspendedByControl,
}

impl ProviderPauseDisposition {
    fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::SuspendedByControl => "suspended_by_control",
        }
    }
}

pub(super) struct ProviderPauseSettlement<'a> {
    pub pause: &'a ProviderDispatchPause,
    pub source: &'a MessageEnvelope,
    pub original_run_id: &'a str,
    brief: BriefRecord,
    rejection: crate::runtime_error::RuntimeErrorDescriptor,
}

impl ProviderPauseSettlement<'_> {
    fn brief(&self, disposition: ProviderPauseDisposition) -> BriefRecord {
        let mut brief = self.brief.clone();
        let deadline = self.pause.parking.not_before.to_rfc3339();
        brief.text = match disposition {
            ProviderPauseDisposition::Waiting => format!(
                "Waiting for provider cooldown until {deadline}; input retained. Automatic retry is eligible only while the agent is running and all recovery fences hold."
            ),
            ProviderPauseDisposition::SuspendedByControl => format!(
                "Provider dispatch paused until {deadline}; input retained and the agent remains stopped. An explicit Start is required before recovery."
            ),
        };
        brief
    }

    pub(super) fn evidence(&self, state: &AgentState) -> Result<(BriefRecord, Vec<AuditEvent>)> {
        let disposition = if state.status == AgentStatus::Stopped {
            ProviderPauseDisposition::SuspendedByControl
        } else {
            ProviderPauseDisposition::Waiting
        };
        let brief = self.brief(disposition);
        let events = vec![
            AuditEvent::legacy(
                "provider_dispatch_paused",
                serde_json::json!({
                    "message_id": self.source.id,
                    "message_kind": self.source.kind,
                    "attempt_id": self.pause.attempt_id,
                    "turn_id": brief.turn_id,
                    "brief_id": brief.id,
                    "episode_key": self.pause.parking.episode_key,
                    "chain_fingerprint": self.pause.parking.chain_fingerprint,
                    "not_before": self.pause.parking.not_before.to_rfc3339(),
                    "denial": self.pause.denial,
                    "dispatch_phase": "before_send",
                    "recovery_disposition": disposition.as_str(),
                    "request_retryable": self.rejection.retryable,
                    "rejection": self.rejection,
                }),
            ),
            AuditEvent::legacy(
                "queue_entry_settled",
                serde_json::json!({
                    "message_id": self.source.id,
                    "message_kind": self.source.kind,
                    "status": crate::types::QueueEntryStatus::Interrupted,
                    "reason": "provider_dispatch_parked",
                    "recovery_disposition": disposition.as_str(),
                }),
            ),
            crate::types::brief_created_event_for(&brief)?,
        ];
        Ok((brief, events))
    }

    fn matches_brief(&self, stored: &BriefRecord) -> bool {
        [
            ProviderPauseDisposition::Waiting,
            ProviderPauseDisposition::SuspendedByControl,
        ]
        .into_iter()
        .any(|disposition| {
            let expected = self.brief(disposition);
            stored.id == expected.id
                && stored.text == expected.text
                && stored.turn_id == expected.turn_id
                && stored.turn_index == expected.turn_index
                && stored.kind == expected.kind
        })
    }
}

pub(super) fn is_parked_dispatch_rejection(error: &anyhow::Error) -> bool {
    dispatch_pause(error).is_some()
}

/// Inspect the denial only; callers must separately require a dispatch guard rejection.
pub(super) fn is_continuation_input_changed(error: &anyhow::Error) -> bool {
    matches!(
        dispatch_denial(error),
        Some(DispatchDeferred(LocalDispatchDenial::InputChanged, _))
    )
}

#[derive(Debug, Clone, Copy)]
enum LocalDispatchDenial {
    ScopeCooling { not_before: DateTime<Utc> },
    CooldownUnsafe,
    CooldownPersistenceFailed,
    CooldownRecheckScheduled,
    InputChanged,
    UnknownDispatch,
    NoEligibleCandidate,
    EpisodeChanged,
    Reservation(ProviderRecoveryDispatchDenial),
    Dispatch(ProviderRecoveryDispatchDenial),
}

impl std::fmt::Display for LocalDispatchDenial {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl LocalDispatchDenial {
    fn is_availability_pause(self) -> bool {
        matches!(
            self,
            Self::ScopeCooling { .. }
                | Self::Reservation(ProviderRecoveryDispatchDenial::EpisodePaused)
                | Self::Dispatch(ProviderRecoveryDispatchDenial::EpisodePaused)
        )
    }
}

#[derive(Debug)]
struct RequestState {
    cooldown_elapsed: Duration,
    lease: Option<ProviderAdmissionLease>,
    dispatch: Option<ProviderRecoveryDispatch>,
    main_dispatch: bool,
    unknown_dispatch: bool,
    dispatched: bool,
    /// The in-flight dispatch's contract rejection is adapter-correctable
    /// in-turn (a prepared lossless replay or an auxiliary probe the adapter
    /// can skip); it is not candidate fatal. Consumed by the next
    /// `after_request` settlement.
    adapter_correctable_dispatch: bool,
    /// The in-flight dispatch's auth rejection is adapter-correctable
    /// in-turn (a prepared credential refresh and resend); it is not
    /// candidate fatal. Consumed by the next `after_request` settlement.
    auth_refreshable_dispatch: bool,
    side_effect_boundary: bool,
}

pub(super) struct ProviderTurnAdmission {
    db: RuntimeDb,
    clock: Arc<dyn super::clock::Clock>,
    attempt: ExecutionAttempt,
    episode_key: String,
    chain_fingerprint: String,
    candidate: Candidate,
    next_cursor: u32,
    recovery_reselection_reason: Option<&'static str>,
    state: Mutex<RequestState>,
    input_fence: Mutex<Option<(Arc<std::sync::atomic::AtomicU64>, u64)>>,
    #[cfg(test)]
    dispatch_barrier: Mutex<Option<Box<dyn FnMut() + Send>>>,
}

impl std::fmt::Debug for ProviderTurnAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderTurnAdmission")
            .field("attempt_id", &self.attempt.attempt_id)
            .field("episode_key", &self.episode_key)
            .field("model", &self.candidate.model)
            .finish_non_exhaustive()
    }
}

impl ProviderTurnAdmission {
    fn admit_dispatch(&self, allow_probe: bool) -> Result<bool> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("provider admission poisoned"))?;
        if self
            .input_fence
            .lock()
            .map_err(|_| anyhow!("provider input fence poisoned"))?
            .as_ref()
            .is_some_and(|(revision, expected)| {
                revision.load(std::sync::atomic::Ordering::Acquire) != *expected
            })
        {
            return self
                .deny(&mut state, LocalDispatchDenial::InputChanged)
                .map(|()| true);
        }
        if state.dispatch.take().is_some() {
            state.unknown_dispatch = true;
        }
        if state.unknown_dispatch {
            return self
                .deny(&mut state, LocalDispatchDenial::UnknownDispatch)
                .map(|()| true);
        }
        #[cfg(test)]
        if let Some(barrier) = self.dispatch_barrier.lock().unwrap().as_mut() {
            barrier();
        }
        let now = self.clock.now();
        let mut episode = self.episode()?;
        if episode.state == ProviderRecoveryBudgetState::Resolved {
            let next = self.db.begin_provider_recovery_probe_epoch(&episode, now)?;
            let Some(next) = next else {
                return self
                    .deny(&mut state, LocalDispatchDenial::EpisodeChanged)
                    .map(|()| true);
            };
            episode = next;
        }
        match self.db.admit_provider_recovery_dispatch_for_attempt(
            &episode,
            &self.candidate.scopes,
            &uuid::Uuid::new_v4().to_string(),
            self.next_cursor,
            &self.attempt,
            now,
            PROBE_LEASE,
            allow_probe,
        )? {
            ProviderRecoveryDispatchAdmission::Charged { lease, dispatch } => {
                state.lease = Some(lease);
                state.dispatch = Some(dispatch);
                // Only the main inference takes the probe-capable dispatch path.
                state.main_dispatch = allow_probe;
                state.dispatched = true;
                Ok(true)
            }
            ProviderRecoveryDispatchAdmission::AuxiliarySkipped => {
                state.adapter_correctable_dispatch = false;
                state.auth_refreshable_dispatch = false;
                Ok(false)
            }
            ProviderRecoveryDispatchAdmission::Blocked(blocked) => self
                .deny(
                    &mut state,
                    LocalDispatchDenial::ScopeCooling {
                        not_before: blocked.not_before,
                    },
                )
                .map(|()| true),
            ProviderRecoveryDispatchAdmission::Denied(reason) => self
                .deny(&mut state, LocalDispatchDenial::Dispatch(reason))
                .map(|()| true),
        }
    }

    pub(super) fn fence_operator_interjections(
        &self,
        revision: Arc<std::sync::atomic::AtomicU64>,
        expected: u64,
    ) -> Result<()> {
        *self
            .input_fence
            .lock()
            .map_err(|_| anyhow!("provider input fence poisoned"))? = Some((revision, expected));
        Ok(())
    }

    fn deny(&self, state: &mut RequestState, reason: LocalDispatchDenial) -> Result<()> {
        // A rejected send is not IO. Never release an earlier unknown request.
        if state.dispatch.is_none() && !state.unknown_dispatch {
            if let Some(lease) = state.lease.as_ref() {
                self.db.release_provider_admission(lease)?;
                state.lease = None;
            }
        }
        // Try remaining legal candidates before parking an unsent request.
        let pause = if matches!(reason, LocalDispatchDenial::ScopeCooling { .. }) {
            None
        } else {
            self.availability_pause(state, reason, None, None)?
        };
        Err(DispatchDeferred(reason, pause).into())
    }

    fn availability_pause(
        &self,
        state: &RequestState,
        reason: LocalDispatchDenial,
        deadline: Option<DateTime<Utc>>,
        source: Option<&TransientParking>,
    ) -> Result<Option<Box<ProviderDispatchPause>>> {
        let mut pause = None;
        if reason.is_availability_pause()
            && !state.dispatched
            && !state.unknown_dispatch
            && !state.side_effect_boundary
        {
            let episode = self.episode()?;
            let not_before = match deadline {
                Some(deadline) => deadline,
                None => match reason {
                    LocalDispatchDenial::ScopeCooling { not_before } => not_before,
                    _ => episode
                        .not_before
                        .context("provider pause deadline missing")?,
                },
            };
            ensure!(
                not_before > self.clock.now(),
                "provider pause deadline is not in the future"
            );
            // Persist the original deadline before releasing execution ownership.
            // Interrupted replay retains this attempt's canonical recovery root.
            let parking = ProviderQueueParking {
                agent_id: self.attempt.agent_id.clone(),
                message_id: self
                    .attempt
                    .source_message_id
                    .clone()
                    .context("provider source message missing")?,
                chain_fingerprint: self.chain_fingerprint.clone(),
                episode_key: episode.key().to_owned(),
                not_before,
                reason: if episode.state == ProviderRecoveryBudgetState::BudgetExhausted {
                    "recovery_budget_exhausted"
                } else {
                    "chain_cooling"
                }
                .into(),
            };
            self.db.park_provider_queue_with_source(
                &parking,
                source.map(|source| (&episode, source)),
            )?;
            pause = Some(Box::new(ProviderDispatchPause {
                parking,
                attempt_id: self.attempt.attempt_id.clone(),
                denial: match reason {
                    LocalDispatchDenial::ScopeCooling { .. } => "scope_cooling",
                    _ => "episode_paused",
                },
            }));
        }
        Ok(pause)
    }

    /// Durable cooldown recheck for an unsent continuation request.
    ///
    /// Unlike `availability_pause`, prior rounds may already be completed:
    /// their assistant and tool evidence is durable in the transcript, so the
    /// parked resume rebuilds the conversation with the completed tool
    /// results instead of repeating tool side effects. The in-flight request
    /// itself must still be unsent, and the episode is parked with its
    /// failed-epoch floor so repeated rechecks back off.
    fn cooldown_recheck_pause(
        &self,
        deadline: DateTime<Utc>,
    ) -> Result<Box<ProviderDispatchPause>> {
        {
            let state = self
                .state
                .lock()
                .map_err(|_| anyhow!("provider admission poisoned"))?;
            ensure!(
                state.dispatch.is_none() && !state.unknown_dispatch,
                "cannot park a cooldown recheck with an in-flight or unknown provider request"
            );
        }
        let episode = self.episode()?;
        let now = self.clock.now();
        // Episode deadlines are persisted at millisecond precision; ceil the
        // observed cooldown so the stored value never wakes before it.
        let subsec_nanos = deadline.timestamp_subsec_nanos();
        let deadline = if subsec_nanos % 1_000_000 == 0 {
            deadline
        } else {
            deadline - Duration::nanoseconds((subsec_nanos % 1_000_000) as i64)
                + Duration::milliseconds(1)
        };
        // Park the episode first: its escalated failed-epoch floor paces
        // repeated rechecks with backoff and survives restarts. A concurrent
        // episode writer keeps its own deadline; the queue deadline below
        // still covers the observed cooldown.
        let not_before = self
            .db
            .escalate_provider_recovery_recheck(&episode, deadline, now)?;
        ensure!(
            not_before > now,
            "provider cooldown recheck deadline is not in the future"
        );
        // Persist the deadline before releasing execution ownership. The
        // reason stays chain_cooling so the standard pause settlement,
        // stopped-pause acknowledgment and wake scheduling accept it.
        let parking = ProviderQueueParking {
            agent_id: self.attempt.agent_id.clone(),
            message_id: self
                .attempt
                .source_message_id
                .clone()
                .context("provider source message missing")?,
            chain_fingerprint: self.chain_fingerprint.clone(),
            episode_key: episode.key().to_owned(),
            not_before,
            reason: if episode.state == ProviderRecoveryBudgetState::BudgetExhausted {
                "recovery_budget_exhausted"
            } else {
                "chain_cooling"
            }
            .into(),
        };
        self.db.park_provider_queue(&parking)?;
        Ok(Box::new(ProviderDispatchPause {
            parking,
            attempt_id: self.attempt.attempt_id.clone(),
            denial: "cooldown_recheck",
        }))
    }

    pub(super) fn model(&self) -> &ModelRouteRef {
        &self.candidate.model
    }

    /// Evidence for a same-scope repeat: the retained cause recorded for one of
    /// this candidate's own scopes, together with a server-provided retry time.
    ///
    /// The cooldown deadline of some other scope is not evidence for this
    /// rejection, so it is never surfaced as `retry_at`.
    fn scope_attempt_evidence(&self) -> Option<(ProviderAdmissionScope, ProviderCooldownCause)> {
        let mut scopes = self.candidate.scopes.iter();
        scopes.find_map(|scope| {
            self.db
                .provider_cooldown_cause(scope)
                .ok()
                .flatten()
                .map(|cause| (scope.clone(), cause))
        })
    }

    /// True when this dispatch is an operator-budget send truncated at the
    /// output token limit without usable content.
    ///
    /// The budget kind is read from the episode this real dispatch belongs to,
    /// never inferred from the caller's identity or a dispatch label.
    fn is_empty_operator_output_truncation(&self, response: &ProviderTurnResponse) -> bool {
        if !is_empty_output_truncation(response) {
            return false;
        }

        self.db
            .provider_recovery_episode(&self.episode_key)
            .ok()
            .flatten()
            .is_some_and(|episode| episode.kind == ProviderRecoveryBudgetKind::Operator)
    }

    pub(super) fn recovery_reselection_reason(&self) -> Option<&'static str> {
        self.recovery_reselection_reason
    }

    fn episode(&self) -> Result<ProviderRecoveryEpisode> {
        self.db
            .provider_recovery_episode(&self.episode_key)?
            .context("provider recovery episode disappeared")
    }

    pub(super) fn mark_side_effect_boundary(&self, crossed: bool) -> Result<()> {
        self.state
            .lock()
            .map_err(|_| anyhow!("provider admission poisoned"))?
            .side_effect_boundary |= crossed;
        Ok(())
    }
}

impl Drop for ProviderTurnAdmission {
    fn drop(&mut self) {
        if let Ok(state) = self.state.get_mut() {
            // Once dispatched, an unknown result retains its charge and lease.
            if state.dispatch.is_none() && !state.unknown_dispatch {
                if let Some(lease) = state.lease.take() {
                    let _ = self.db.release_provider_admission(&lease);
                }
            }
        }
    }
}

impl ProviderDispatchGuard for ProviderTurnAdmission {
    fn declare_adapter_correctable_dispatch(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.adapter_correctable_dispatch = true;
        }
    }

    fn declare_auth_refreshable_dispatch(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.auth_refreshable_dispatch = true;
        }
    }

    fn before_dispatch(&self) -> Result<()> {
        self.admit_dispatch(true).map(|_| ())
    }

    fn before_auxiliary_dispatch(&self) -> Result<bool> {
        self.admit_dispatch(false)
    }

    fn allows_auxiliary_dispatch(&self) -> Result<bool> {
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow!("provider admission poisoned"))?;
        if let Some(lease) = state.lease.as_ref() {
            return Ok(!lease.is_probe());
        }
        // Optional compaction must not take the one recovery probe. This is
        // only a preview; its own send still passes the atomic dispatch guard.
        Ok(matches!(
            self.db.preview_provider_recovery_admission(
                &self.episode()?,
                &self.candidate.scopes,
                self.clock.now(),
            )?,
            ProviderRecoveryAdmissionPreview::Granted { is_probe: false }
        ))
    }

    fn after_request(
        &self,
        result: std::result::Result<Option<&ProviderTurnResponse>, &anyhow::Error>,
    ) -> Result<()> {
        let now = self.clock.now();
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("provider admission poisoned"))?;
        let Some(dispatch) = state.dispatch.take() else {
            return Ok(()); // Local construction or the final guard rejected IO.
        };
        let adapter_correctable_dispatch = state.adapter_correctable_dispatch;
        state.adapter_correctable_dispatch = false;
        let auth_refreshable_dispatch = state.auth_refreshable_dispatch;
        state.auth_refreshable_dispatch = false;
        let lease = state
            .lease
            .take()
            .context("dispatched provider lease missing")?;
        let main_dispatch = std::mem::take(&mut state.main_dispatch);
        let outcome = match result {
            Ok(Some(response))
                if response.blocks.iter().any(|block| match block {
                    crate::provider::ModelBlock::Text { text } => !text.trim().is_empty(),
                    crate::provider::ModelBlock::ToolUse { id, name, .. } => {
                        !id.is_empty() && !name.is_empty()
                    }
                    _ => false,
                }) =>
            {
                self.db.record_provider_admission_success(&lease, now)?;
                ProviderRecoveryRequestOutcome::AvailableResponse
            }
            Ok(None) => {
                self.db.release_provider_admission(&lease)?;
                ProviderRecoveryRequestOutcome::NonRecoveryResponse
            }
            Err(error) if main_dispatch && is_pre_output_context_rejection(error) => {
                // This lease witnessed a rejected HTTP request, not a broken
                // route. Settlement precedes the provider attempt timeline;
                // the turn loop still requires that timeline before retrying.
                self.db.release_provider_admission(&lease)?;
                ProviderRecoveryRequestOutcome::ContextLengthRejected
            }
            Err(error) => {
                let kind = classify_provider_error(error).kind;
                let failure = match kind {
                    ProviderFailureKind::Timeout
                        if provider_transport_diagnostics(error).is_some_and(|diagnostics| {
                            diagnostics.stage == "request_send"
                                && diagnostics
                                    .reqwest
                                    .as_ref()
                                    .is_some_and(|error| error.is_connect)
                        }) =>
                    {
                        Some((
                            &self.candidate.connection,
                            ProviderCooldownPolicy::Transport,
                        ))
                    }
                    ProviderFailureKind::Connection => Some((
                        &self.candidate.connection,
                        ProviderCooldownPolicy::Transport,
                    )),
                    ProviderFailureKind::Timeout | ProviderFailureKind::ServerError => {
                        Some((&self.candidate.request, ProviderCooldownPolicy::Transport))
                    }
                    ProviderFailureKind::RateLimited => {
                        let hard = provider_transport_diagnostics(error)
                            .and_then(|diagnostics| diagnostics.throttle.as_ref())
                            .is_some_and(|throttle| {
                                throttle.kind == ProviderThrottleKind::HardQuota
                            });
                        Some((
                            &self.candidate.rate_limit,
                            if hard {
                                ProviderCooldownPolicy::HardQuota
                            } else {
                                ProviderCooldownPolicy::TransientQuota
                            },
                        ))
                    }
                    ProviderFailureKind::PaymentRequired => Some((
                        &self.candidate.payment,
                        ProviderCooldownPolicy::PaymentRequired,
                    )),
                    ProviderFailureKind::AuthError if auth_refreshable_dispatch => {
                        // The adapter refreshes the credential and resends
                        // this inference in-turn: consuming the candidate
                        // would block the corrected same-turn send.
                        None
                    }
                    ProviderFailureKind::AuthError => Some((
                        &self.candidate.rate_limit,
                        ProviderCooldownPolicy::Credential,
                    )),
                    ProviderFailureKind::ContractError if adapter_correctable_dispatch => {
                        // The adapter corrects this rejection in-turn: a
                        // lossless replay without the rejected continuation
                        // form, or skipping a rejected auxiliary probe. So
                        // consuming the candidate would block the corrected
                        // same-turn send.
                        None
                    }
                    ProviderFailureKind::ContractError => {
                        Some((&self.candidate.contract, ProviderCooldownPolicy::Contract))
                    }
                    _ => None,
                };
                if let Some((scope, policy)) = failure {
                    let server_not_before =
                        provider_transport_diagnostics(error).and_then(|diagnostics| {
                            diagnostics.retry_after_not_before.max(
                                diagnostics
                                    .throttle
                                    .as_ref()
                                    .and_then(|throttle| throttle.not_before),
                            )
                        });
                    let diagnostics = provider_transport_diagnostics(error);
                    let cause = ProviderCooldownCause {
                        failure_kind: match kind {
                            ProviderFailureKind::Connection => "connection",
                            ProviderFailureKind::Timeout => "timeout",
                            ProviderFailureKind::RateLimited => "rate_limited",
                            ProviderFailureKind::ServerError => "server_error",
                            ProviderFailureKind::PaymentRequired => "payment_required",
                            ProviderFailureKind::AuthError => "auth_error",
                            ProviderFailureKind::ContractError => "contract_error",
                            _ => "unknown",
                        }
                        .into(),
                        http_status: diagnostics.and_then(|diagnostics| diagnostics.status),
                        occurred_at: now,
                        server_not_before,
                        incident_id: None,
                        details_available: true,
                    };
                    let recorded = self.db.record_provider_admission_failure_with_cause(
                        &lease,
                        scope,
                        policy,
                        now,
                        server_not_before,
                        &self.candidate.model.as_string(),
                        Some(&cause),
                    )?;
                    if recorded && kind == ProviderFailureKind::RateLimited {
                        let observed = diagnostics
                            .and_then(|d| d.throttle.as_ref())
                            .map_or(now, |hint| hint.observed_at);
                        let effective = self
                            .db
                            .provider_admission_blocked(std::slice::from_ref(scope), now)?;
                        let cap = now + holon_storage::provider_admission::SHARED_THROTTLE_WINDOW;
                        let raw_retry = server_not_before.map(|until| {
                            holon_storage::provider_admission::padded_server_deadline(
                                scope, now, until,
                            )
                        });
                        let event = AuditEvent::legacy(
                            "provider_throttle_admission",
                            serde_json::json!({
                                "scope_kind": scope.kind(),
                                "retry_after_seconds": server_not_before.map(|until| ((until - observed).num_milliseconds().max(0) as u64).div_ceil(1000)),
                                "server_not_before_raw": server_not_before,
                                "server_not_before_effective": server_not_before.map(|until| until.min(cap)),
                                "next_retry_at": effective.map(|blocked| blocked.not_before),
                                "server_retry_with_jitter_raw": raw_retry,
                                "truncated": raw_retry.is_some_and(|until| until > cap),
                                "decision": "cool_until_probe",
                            }),
                        );
                        self.db
                            .audit_events()
                            .append(Some(&self.attempt.agent_id), &event)?;
                    }
                    if policy == ProviderCooldownPolicy::Credential {
                        // Diagnosable credential failure: route + HTTP status
                        // only, never a token or raw response body.
                        self.db
                            .record_provider_auth_failure_event(
                                &self.attempt.agent_id,
                                &self.candidate.model.as_string(),
                                &cause,
                            )
                            .context("recording provider auth failure audit event")?;
                    }
                    match policy {
                        ProviderCooldownPolicy::Transport => {
                            ProviderRecoveryRequestOutcome::NetworkFailure(scope)
                        }
                        ProviderCooldownPolicy::PaymentRequired => {
                            ProviderRecoveryRequestOutcome::PaymentRequired(scope)
                        }
                        ProviderCooldownPolicy::Credential => {
                            ProviderRecoveryRequestOutcome::AuthFailure(scope)
                        }
                        ProviderCooldownPolicy::Contract => {
                            ProviderRecoveryRequestOutcome::ContractFailure(scope)
                        }
                        _ => ProviderRecoveryRequestOutcome::RateLimited(scope),
                    }
                } else {
                    self.db.release_provider_admission(&lease)?;
                    if lease.is_probe() {
                        ProviderRecoveryRequestOutcome::OtherFailure
                    } else {
                        ProviderRecoveryRequestOutcome::NonRecoveryResponse
                    }
                }
            }
            // An operator-budget send that the provider truncated at the output
            // token limit without any usable content is not a channel failure.
            // Settling it as `OtherFailure` would consume the whole candidate
            // for the epoch and the in-turn continuation would be denied by
            // `ScopeAlreadyAttempted`. Settle it as a non-recovery response
            // instead: the probe (if any) is released, no failure scope is
            // recorded, and the earlier charge keeps counting.
            Ok(Some(response)) if self.is_empty_operator_output_truncation(response) => {
                self.db.release_provider_admission(&lease)?;
                ProviderRecoveryRequestOutcome::NonRecoveryResponse
            }
            _ => {
                self.db.release_provider_admission(&lease)?;
                ProviderRecoveryRequestOutcome::OtherFailure
            }
        };
        self.db.record_provider_recovery_request_outcome(
            &dispatch,
            outcome,
            state.side_effect_boundary,
            now,
        )?;
        Ok(())
    }
}

/// A turn-local handle for dispatch admission and response settlement.
pub(super) struct ActiveAdmission {
    inner: Arc<RuntimeInner>,
}

impl Drop for ActiveAdmission {
    fn drop(&mut self) {
        if let Ok(mut current) = self.inner.turn_provider_admission.lock() {
            current.take();
        }
    }
}

impl RuntimeHandle {
    /// Only suppress selection. The source's canonical state and recovery
    /// authority remain untouched, including after the revision fault disappears.
    pub(super) fn suppress_repair_blocked_source(&self, message: &MessageEnvelope) -> Result<bool> {
        if matches!(
            message.kind,
            MessageKind::Control
                | MessageKind::TaskStatus
                | MessageKind::BriefAck
                | MessageKind::BriefResult
        ) {
            return Ok(false);
        }
        let blocked = self
            .inner
            .runtime_db
            .source_revision_repair_blocks_source(message, self.now())?;
        self.publish_pending_source_revision_repair_briefs(&message.agent_id)?;
        Ok(blocked)
    }

    pub(super) fn publish_pending_source_revision_repair_briefs(
        &self,
        agent_id: &str,
    ) -> Result<()> {
        let index = self.inner.storage.index_outbox();
        for brief in self
            .inner
            .runtime_db
            .pending_source_revision_repair_briefs(agent_id)?
        {
            let Some(commit) = self
                .inner
                .runtime_db
                .commit_source_revision_repair_brief(&brief, &index.changes_for_brief(&brief))?
            else {
                continue;
            };
            index.enqueue_brief_best_effort(&commit.brief)?;
            if commit.event_inserted {
                if let Err(error) = self
                    .inner
                    .storage
                    .event_log()
                    .publish_committed_event(Some(agent_id.into()), &commit.event)
                {
                    tracing::warn!(
                        error = %error,
                        event_id = %commit.event.id,
                        "failed to publish committed repair-block brief_created event"
                    );
                }
            }
            self.inner.notify.notify_one();
        }
        Ok(())
    }

    /// A committed Stop may win the dispatch before its pause settles. Only the
    /// canonical Stop receipt, proven in one transaction together with the
    /// unchanged parking condition, may acknowledge that pause. Read-only.
    pub(super) fn provider_pause_control_lease(
        &self,
        source: &MessageEnvelope,
        original_run_id: &str,
        pause: &ProviderDispatchPause,
    ) -> Result<Arc<super::control_cancellation::ControlRunLease>> {
        let lease = self
            .inner
            .control_cancellations
            .run_for(original_run_id)
            .context("provider pause original control lease disappeared")?;
        ensure!(
            source.agent_id == self.inner.mutation_owner.agent_id()
                && lease.run_id() == original_run_id
                && lease.source_message_id() == source.id
                && lease.activation_id() == Some(pause.attempt_id.as_str()),
            "provider pause differs from its original run/source/activation"
        );
        Ok(lease)
    }

    async fn stopped_provider_pause_is_committed(
        &self,
        source: &MessageEnvelope,
        original_run_id: &str,
        pause: &ProviderDispatchPause,
    ) -> Result<bool> {
        let lease = self.provider_pause_control_lease(source, original_run_id, pause)?;
        let original = crate::runtime_db::control_transition::ControlStoppedRun {
            agent_id: &source.agent_id,
            identity_incarnation: self.inner.identity_incarnation,
            owner_epoch: self.inner.mutation_owner.owner_epoch(),
            run_id: original_run_id,
            runtime_lease_id: lease.lease_id(),
            activation_id: lease.activation_id(),
            source,
        };
        let _mutation = self.begin_mutation().await?;
        let acknowledged = self.inner.runtime_db.transaction_once(|tx| {
            crate::runtime_db::provider_admission::acknowledge_stopped_provider_pause_tx(
                tx, &original, pause,
            )
        })?;
        Ok(acknowledged)
    }

    pub(super) async fn settle_provider_dispatch_pause(
        &self,
        message: &MessageEnvelope,
        original_run_id: &str,
        error: &anyhow::Error,
        pause: &ProviderDispatchPause,
        duration_ms: u64,
    ) -> Result<()> {
        let source = {
            let mutation = self.begin_mutation().await?;
            let root = mutation.capture_published_root()?;
            let scope = mutation.input_evidence_scope();
            let source = self.inner.runtime_db.read_for_preparation_labelled(
                "provider_pause.source_message",
                |tx| {
                    let read =
                        crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                            .scope_read()?;
                    ensure!(
                        read.facts().state.as_deref() == Some(root.state.as_ref())
                            && read.facts().control_revision.is_some(),
                        "provider pause canonical State changed during source lookup"
                    );
                    let reader =
                        crate::runtime_db::cached_scoped_evidence_reader::CachedScopedEvidenceReader::new(
                            tx,
                            scope.clone(),
                            &read,
                            super::versioned_domain::ScopeLiveness::ActiveOnly,
                            read.facts().control_revision,
                        )?;
                    reader
                        .message_by_id(&message.id)?
                        .context("provider pause source disappeared")
                },
            )?;
            ensure!(
                mutation.capture_published_root()?.token == root.token,
                "provider pause publication token changed during source lookup"
            );
            source
        };
        let mut terminal = self
            .build_turn_interrupted_record("provider_dispatch_parked", None, duration_ms)
            .await;
        let mut brief = crate::brief::make_ack(&message.agent_id, message);
        brief.turn_id = Some(terminal.turn_id.clone());
        brief.turn_index = Some(terminal.turn_index);
        terminal.no_brief_reason = None;
        let mut turn_record = self.build_turn_record(&terminal).await?;
        turn_record.include_brief(&brief.id)?;
        let transition = super::turn::TurnTerminalTransition {
            terminal,
            turn_record,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: Vec::new(),
        };
        let report = ProviderPauseSettlement {
            pause,
            source: &source,
            original_run_id,
            brief,
            rejection: crate::runtime_error::describe_runtime_error(error),
        };
        let record = crate::types::QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: message.agent_id.clone(),
            priority: message.priority.clone(),
            status: crate::types::QueueEntryStatus::Interrupted,
            created_at: message.created_at,
            updated_at: self.now(),
        };
        let stopped = self
            .inner
            .runtime_db
            .agent_states()
            .latest_for_incarnation(&source.agent_id, self.inner.identity_incarnation)?
            .is_some_and(|state| state.status == AgentStatus::Stopped);
        let witness = if stopped {
            // The final Queue writer verifies the original Stop in its own TX.
            None
        } else {
            let witness = super::terminal_execution_settlement_witness(
                &self.inner.storage,
                &self.inner.runtime_db,
                &record,
                &transition,
            )?;
            ensure!(
                witness
                    .as_ref()
                    .is_some_and(|witness| witness.attempt_id == pause.attempt_id),
                "provider pause execution identity changed before settlement"
            );
            witness
        };
        match self
            .commit_queue_terminal_settlement_with_evidence(
                record.clone(),
                Vec::new(),
                true,
                Some(&transition),
                None,
                Vec::new(),
                Vec::new(),
                Some(&report),
            )
            .await
        {
            Ok(true) => Ok(()),
            outcome => {
                let stopped = self
                    .inner
                    .runtime_db
                    .agent_states()
                    .latest_for_incarnation(&source.agent_id, self.inner.identity_incarnation)?
                    .is_some_and(|state| state.status == AgentStatus::Stopped);
                let acknowledged = if stopped {
                    // A winning Stop keeps its own Turn, attempt and queue
                    // terminal; only the canonical Stop proof together with
                    // unchanged parking and acknowledgement treats this as
                    // committed. An Interrupted alone is never success.
                    self.stopped_provider_pause_is_committed(&source, original_run_id, pause)
                        .await?
                } else {
                    self.terminal_settlement_readback(&record, &transition, witness.as_ref())?
                        == super::TerminalSettlementReadback::Committed
                };
                if acknowledged
                    && self
                        .inner
                        .storage
                        .read_brief_by_id(&report.brief.id)?
                        .is_some_and(|stored| report.matches_brief(&stored))
                    && self
                        .inner
                        .runtime_db
                        .provider_queue_parking(&source.agent_id, &source.id)?
                        .as_ref()
                        == Some(&pause.parking)
                {
                    if stopped {
                        // Durable parking/source stay untouched until explicit Start.
                        Ok(())
                    } else {
                        self.restore_parked_provider_source(&source.id).await
                    }
                } else {
                    outcome.context("provider pause settlement did not commit")?;
                    anyhow::bail!("provider pause settlement was not applied")
                }
            }
        }
    }

    pub(super) async fn local_provider_dispatch_error(
        &self,
        mut error: anyhow::Error,
    ) -> anyhow::Error {
        if !crate::provider::is_dispatch_guard_rejected(&error) {
            return error;
        }
        let Some(denial) = dispatch_denial(&error).map(|error| error.0) else {
            // The transport marker also covers storage/infrastructure failures.
            // Keep their domain, code and retryability rather than inventing a denial.
            return error;
        };
        let manual = matches!(
            denial,
            LocalDispatchDenial::CooldownUnsafe | LocalDispatchDenial::CooldownPersistenceFailed
        );
        let disposition = if manual {
            "needs_attention"
        } else if dispatch_pause(&error).is_some() {
            if matches!(denial, LocalDispatchDenial::CooldownRecheckScheduled) {
                "cooldown_recheck_scheduled"
            } else {
                "pause_requested"
            }
        } else if matches!(denial, LocalDispatchDenial::ScopeCooling { .. })
            && self
                .active_provider_admission()
                .ok()
                .flatten()
                .is_some_and(|admission| {
                    admission
                        .state
                        .lock()
                        .is_ok_and(|state| state.dispatch.is_none() && !state.unknown_dispatch)
                })
        {
            // This is a local send result, not the final turn disposition.
            "continuation_pending"
        } else {
            "execution_reentry"
        };
        // The marker describes only this send. Earlier requests remain charged
        // and their diagnostics stay attached to the original error chain.
        let category = denial.to_string();
        let admission = self.active_provider_admission().ok().flatten();
        let episode = admission
            .as_ref()
            .and_then(|admission| admission.episode().ok());
        let evidence = admission
            .as_ref()
            .and_then(|admission| admission.scope_attempt_evidence());
        let own_failure = admission.as_ref().is_some_and(|admission| {
            evidence.as_ref().is_some_and(|(scope, _)| {
                if scope.kind() != holon_storage::provider_admission::ScopeKind::Quota {
                    return true;
                }
                self.inner
                    .runtime_db
                    .provider_quota_incident(scope.key())
                    .ok()
                    .flatten()
                    .and_then(|incident| incident.last_model_ref)
                    .is_none_or(|model_ref| model_ref == admission.model().as_string())
            })
        });
        let trigger_model_ref = evidence.as_ref().and_then(|(scope, _)| {
            (scope.kind() == holon_storage::provider_admission::ScopeKind::Quota)
                .then(|| {
                    self.inner
                        .runtime_db
                        .provider_quota_incident(scope.key())
                        .ok()
                        .flatten()
                        .and_then(|incident| incident.last_model_ref)
                })
                .flatten()
        });
        let candidate_model_ref = admission
            .as_ref()
            .map(|admission| admission.model().as_string());
        let candidate_scope_refs = admission.as_ref().map(|admission| {
            admission
                .candidate
                .scopes
                .iter()
                .map(|scope| {
                    serde_json::json!({
                        "kind": format!("{:?}", scope.kind()),
                        "key": scope.key(),
                    })
                })
                .collect::<Vec<_>>()
        });
        let collateral_denial =
            matches!(denial, LocalDispatchDenial::ScopeCooling { .. }) && !own_failure;
        let mut collateral_denial_count = None;
        if collateral_denial {
            if let (Some((scope, _)), Some(candidate_model_ref)) =
                (evidence.as_ref(), candidate_model_ref.as_deref())
            {
                if scope.kind() == holon_storage::provider_admission::ScopeKind::Quota {
                    match self
                        .inner
                        .runtime_db
                        .record_provider_quota_collateral_denial(scope.key(), candidate_model_ref)
                    {
                        Ok(true) => {
                            match self.inner.runtime_db.provider_quota_incident(scope.key()) {
                                Ok(Some(incident)) => {
                                    collateral_denial_count = Some(incident.collateral_denials);
                                }
                                Ok(None) => {}
                                Err(count_error) => {
                                    error = error.context(count_error);
                                }
                            }
                        }
                        Ok(false) => {}
                        Err(count_error) => {
                            error = error.context(count_error);
                        }
                    }
                }
            }
        }
        if let Err(audit_error) = self
            .append_original_audit_event(AuditEvent::legacy(
                "provider_dispatch_rejected",
                serde_json::json!({
                    "dispatch_occurred": false,
                    "denial": category,
                    "episode_key": episode.as_ref().map(|episode| episode.key()),
                    "epoch": episode.as_ref().map(|episode| episode.epoch()),
                    "prior_dispatches": episode.as_ref().map(|episode| episode.total_requests),
                    "candidate_cursor": episode.as_ref().map(|episode| episode.candidate_cursor),
                    "recovery_disposition": disposition,
                    "candidate_model_ref": candidate_model_ref,
                    "candidate_route_ref": candidate_model_ref.clone(),
                    "candidate_scope_refs": candidate_scope_refs,
                    "own_failure": own_failure,
                    "collateral_denial": collateral_denial,
                    "collateral_denial_count": collateral_denial_count,
                    "trigger_model_ref": trigger_model_ref,
                    "trigger_route_ref": trigger_model_ref.clone(),
                }),
            ))
            .await
        {
            error = error.context(audit_error);
        }
        let mut runtime_error = crate::runtime_error::RuntimeError::new(
            crate::runtime_error::RuntimeErrorDomain::Conflict,
            "provider_dispatch_rejected",
            "Local provider dispatch admission rejected this send before IO.",
        )
        .with_safe_context("stage", "before_dispatch")
        .with_safe_context("predicate", category)
        .with_safe_context("recovery_disposition", disposition)
        .with_recovery_hint(if manual {
            "No automatic replay: verify with the provider whether the interrupted request was received, list completed tool side effects, and re-send the retained model requests yourself once the cooldown clears."
        } else {
            "The WorkItem re-enters the queue automatically; persistent conflicts pause it until its blocker is cleared. Run `holon debug scheduler-recovery --agent <id> --json` to inspect retained input."
        });
        if is_scope_already_attempted(Some(denial)) {
            // The typed denial proves the scope repeat; enrich the summary with
            // the retained provider cause instead of the generic local wording.
            if let Some(admission) = admission.as_ref() {
                runtime_error =
                    runtime_error.with_safe_context("model_ref", admission.model().as_string());
                // Only a cause recorded for one of this candidate's own scopes
                // is evidence for this rejection. An unrelated scope's fresh
                // cooldown must not be presented as the reason or as a retry
                // deadline for this send.
                if let Some((_, cause)) = admission.scope_attempt_evidence() {
                    runtime_error =
                        runtime_error.with_safe_context("cause_code", cause.failure_kind.clone());
                    if let Some(status) = cause.http_status {
                        runtime_error =
                            runtime_error.with_safe_context("status", status.to_string());
                    }
                    if let Some(server_not_before) = cause.server_not_before {
                        runtime_error = runtime_error
                            .with_safe_context("next_retry_at", server_not_before.to_rfc3339());
                    }
                }
            }
        }
        error.context(runtime_error)
    }

    /// Before publishing the runtime, recheck attributed local waits and
    /// reconcile legacy server deadlines without granting a dispatch.
    pub(super) fn restore_provider_parking_deadlines(&self) -> Result<()> {
        let agent = self
            .inner
            .agent
            .try_lock()
            .context("provider parking startup")?;
        if self
            .inner
            .runtime_db
            .next_provider_queue_recheck_at_for_preparation(&agent.state.id)?
            .is_none()
        {
            return Ok(());
        }
        if let Some(chain) = self.provider_admission_chain(&agent.state)? {
            self.inner.runtime_db.recheck_transient_parking(
                &agent.state.id,
                &chain.fingerprint,
                chain
                    .candidates
                    .iter()
                    .map(|candidate| candidate.scopes.as_slice()),
                self.now(),
            )?;
            self.inner.runtime_db.restore_provider_parking_deadlines(
                &agent.state.id,
                &chain.fingerprint,
                chain
                    .candidates
                    .iter()
                    .map(|candidate| &candidate.rate_limit),
            )?;
        }
        Ok(())
    }

    fn provider_admission_chain(&self, state: &crate::types::AgentState) -> Result<Option<Chain>> {
        let snapshot = self.inner.config_snapshot.load();
        let Some(reconfig) = snapshot.provider_reconfig.as_ref() else {
            return Ok(None); // Static/local providers have no configured HTTP path.
        };
        let config = &reconfig.config;
        // An unresolved persisted override is treated as absent so admission
        // follows the same default model that execution falls back to.
        let override_route = state.model_override.as_ref().filter(|route| {
            snapshot
                .model_catalog
                .try_resolve_explicit_model_metadata(&snapshot.base_context_config, route)
                .is_ok()
        });
        let mut candidates = Vec::new();
        for model in snapshot
            .model_catalog
            .provider_chain(override_route)
            .into_iter()
            .take(if config.provider_fallback_disabled() {
                1
            } else {
                usize::MAX
            })
        {
            let Some(route) = snapshot.model_catalog.resolve_explicit_model_route(
                &snapshot.base_context_config,
                &model,
                ModelRouteCapability::Turn,
            ) else {
                continue;
            };
            let Ok(provider) = build_candidate(config, &model) else {
                continue;
            };
            let endpoint = &route.endpoint.runtime_config;
            // Include the actual configured proxy path, never infer a host-wide
            // outage from one route. Only hashes leave this local construction.
            let proxies: Vec<_> = [
                "HTTPS_PROXY",
                "https_proxy",
                "HTTP_PROXY",
                "http_proxy",
                "ALL_PROXY",
                "all_proxy",
                "NO_PROXY",
                "no_proxy",
            ]
            .map(|name| std::env::var(name).unwrap_or_default())
            .into();
            let path = format!("{:?}:{}:{proxies:?}", endpoint.transport, endpoint.base_url);
            let connection = ProviderAdmissionScope::transport("connection", &path)?;
            let request = ProviderAdmissionScope::transport(
                "request",
                &format!("{path}:{}", route.route_ref.as_string()),
            )?;
            let quota_scopes_for_route = provider
                .provider
                .quota_identity()
                .as_ref()
                .map(|identity| quota_scopes(identity, &route.route_ref.as_string()))
                .unwrap_or_default();
            let quota = quota_scopes_for_route.first().cloned();
            let payment = ProviderAdmissionScope::candidate(&format!(
                "{path}:{}:{:?}",
                route.route_ref.as_string(),
                quota.as_ref().map(ProviderAdmissionScope::key)
            ))?;
            let contract = ProviderAdmissionScope::candidate(&format!(
                "{path}:{}:{:?}:contract",
                route.route_ref.as_string(),
                quota.as_ref().map(ProviderAdmissionScope::key)
            ))?;
            let mut scopes = quota_scopes_for_route;
            scopes.extend([
                connection.clone(),
                request.clone(),
                payment.clone(),
                contract.clone(),
            ]);
            let rate_limit = match quota.as_ref() {
                Some(scope) => scope.clone(),
                None => {
                    let scope = ProviderAdmissionScope::route_throttle(&format!(
                        "{path}:{}",
                        route.route_ref.as_string()
                    ))?;
                    scopes.push(scope.clone());
                    scope
                }
            };
            candidates.push(Candidate {
                model,
                scopes,
                quota,
                rate_limit,
                connection,
                request,
                payment,
                contract,
            });
        }
        ensure!(
            !candidates.is_empty(),
            "no configured model candidate is available for admission"
        );
        // Upgrade any legacy coarse incident only after the effective chain is
        // known. If the incident cannot be attributed to an available model,
        // retain the legacy scope on every coarse candidate (fail closed).
        let mut migrated_legacy_incident = false;
        for candidate in &mut candidates {
            let Some(provider) = build_candidate(config, &candidate.model).ok() else {
                continue;
            };
            let Some(identity) = provider.provider.quota_identity() else {
                continue;
            };
            if !matches!(
                identity.confidence,
                crate::provider::ProviderQuotaIdentityConfidence::Coarse
            ) {
                continue;
            }
            let legacy_key = serde_json::to_string(&identity)?;
            migrated_legacy_incident |= matches!(
                self.inner.runtime_db.rekey_provider_quota_incident(
                    &identity,
                    &candidate.model.as_string(),
                    self.inner.clock.now(),
                )?,
                holon_storage::provider_admission::LegacyQuotaIncidentRekey::Migrated
            );
            if self
                .inner
                .runtime_db
                .provider_quota_incident(&legacy_key)?
                .is_some()
            {
                let legacy_scope = legacy_quota_scope(&identity);
                if candidate.scopes.iter().all(|scope| scope != &legacy_scope) {
                    candidate.scopes.push(legacy_scope);
                }
            }
        }
        let identity: Vec<_> = candidates
            .iter()
            .map(|candidate| {
                // Supplemental throttle admission must not rebind unfinished
                // pre-upgrade roots to a fresh recovery budget.
                (
                    candidate.model.as_string(),
                    candidate
                        .quota
                        .iter()
                        .chain([&candidate.connection, &candidate.request])
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        let fingerprint = format!(
            "sha256:{:x}",
            Sha256::digest(serde_json::to_vec(&identity)?)
        );
        if migrated_legacy_incident {
            self.inner
                .runtime_db
                .invalidate_provider_queue_parking_after_incident_rekey(
                    &state.id,
                    &fingerprint,
                    self.inner.clock.now(),
                )?;
        }
        Ok(Some(Chain {
            fingerprint,
            candidates,
        }))
    }

    pub(super) fn prepare_provider_turn_admission(
        &self,
        state: &crate::types::AgentState,
        message: &MessageEnvelope,
        attempt: &ExecutionAttempt,
        inputs: &CapturedInputEvidence,
    ) -> Result<ProviderTurnGate> {
        let Some(chain) = self.provider_admission_chain(state)? else {
            return Ok(ProviderTurnGate::Bypass);
        };
        let now = self.now();
        if self
            .inner
            .runtime_db
            .provider_queue_parking(&message.agent_id, &message.id)?
            .is_some_and(|parking| {
                parking.chain_fingerprint == chain.fingerprint && parking.not_before > now
            })
        {
            return Ok(ProviderTurnGate::Parked(None));
        }
        // Canonical admission already resolved source/owner eligibility. Walk
        // that exact predecessor chain, never select a root by current focus.
        ensure!(
            inputs.scope.agent_id == message.agent_id && attempt.agent_id == message.agent_id,
            "provider admission captured scope mismatch"
        );
        let protocol = inputs
            .execution_state_if_initialized()?
            .unwrap_or_else(|| ExecutionProtocolState::empty(message.agent_id.clone()));
        let mut root = attempt.clone();
        let mut visited = std::collections::BTreeSet::new();
        while let Some(prior) = root.recovery_of_attempt_id.as_ref() {
            ensure!(visited.insert(prior.clone()), "provider root cycle");
            root = protocol
                .attempts
                .get(prior)
                .context("canonical provider predecessor missing")?
                .clone();
        }
        let binding = ProviderRecoveryBinding::from_root_attempt(&root, &chain.fingerprint)?;
        let root_message = super::provider_recovery::captured_message(
            inputs,
            root.source_message_id
                .as_deref()
                .context("provider root message missing")?,
        )?
        .context("persisted provider root input missing")?;
        let operator = root_message.authority_class == AuthorityClass::OperatorInstruction
            && matches!(root_message.origin, MessageOrigin::Operator { .. })
            && matches!(
                root_message.admission_context,
                Some(
                    AdmissionContext::ControlAuthenticated
                        | AdmissionContext::OperatorTransportAuthenticated
                        | AdmissionContext::LocalProcess
                )
            );
        let mut episode = self.inner.runtime_db.open_provider_recovery_episode(
            &binding,
            if operator {
                ProviderRecoveryBudgetKind::Operator
            } else {
                ProviderRecoveryBudgetKind::Network
            },
            now,
        )?;
        if episode.state != ProviderRecoveryBudgetState::Ready {
            if episode.state == ProviderRecoveryBudgetState::Resolved
                || episode.not_before.is_some_and(|until| until <= now)
            {
                let Some(next) = self
                    .inner
                    .runtime_db
                    .begin_provider_recovery_probe_epoch(&episode, now)?
                else {
                    return Ok(ProviderTurnGate::Parked(None));
                };
                episode = next;
            } else {
                let parked = self.persist_provider_queue_parking(
                    message,
                    &chain,
                    &episode,
                    episode
                        .not_before
                        .context("provider pause deadline missing")?,
                    episode.state == ProviderRecoveryBudgetState::BudgetExhausted,
                    None,
                )?;
                return Ok(ProviderTurnGate::Parked(parked));
            }
        }
        self.select_provider_turn_candidate(
            message,
            attempt,
            inputs,
            &protocol,
            &chain,
            &episode,
            &std::collections::BTreeSet::new(),
        )
    }

    fn select_provider_turn_candidate(
        &self,
        message: &MessageEnvelope,
        attempt: &ExecutionAttempt,
        inputs: &CapturedInputEvidence,
        protocol: &ExecutionProtocolState,
        chain: &Chain,
        episode: &ProviderRecoveryEpisode,
        excluded: &std::collections::BTreeSet<String>,
    ) -> Result<ProviderTurnGate> {
        let (not_before, untried, source) = match self.available_provider_turn_candidate(
            message, attempt, inputs, protocol, chain, episode, excluded,
        )? {
            ProviderCandidateSelection::Granted(admission) => {
                self.inner
                    .runtime_db
                    .clear_provider_queue_parking(&message.agent_id, &message.id)?;
                return Ok(ProviderTurnGate::Granted(admission));
            }
            ProviderCandidateSelection::Cooling {
                not_before,
                untried,
                source,
            } => (not_before, untried, source),
            // No scope deadline remains; the existing failed-epoch floor owns
            // the pause. This is not a synthetic scope cooldown.
            ProviderCandidateSelection::Exhausted => (self.now(), false, None),
        };
        let changed = self.inner.runtime_db.park_provider_recovery_episode(
            episode,
            not_before,
            untried,
            self.now(),
        )?;
        let parked = self
            .inner
            .runtime_db
            .provider_recovery_episode(episode.key())?
            .context("parked provider episode missing")?;
        let parked = self.persist_provider_queue_parking(
            message,
            chain,
            &parked,
            parked
                .not_before
                .context("parked provider deadline missing")?,
            parked.state == ProviderRecoveryBudgetState::BudgetExhausted,
            source.as_ref().filter(|_| {
                changed
                    && episode.state == ProviderRecoveryBudgetState::Ready
                    && parked.is_successor_of(episode)
            }),
        )?;
        Ok(ProviderTurnGate::Parked(parked))
    }

    fn available_provider_turn_candidate(
        &self,
        message: &MessageEnvelope,
        attempt: &ExecutionAttempt,
        inputs: &CapturedInputEvidence,
        protocol: &ExecutionProtocolState,
        chain: &Chain,
        episode: &ProviderRecoveryEpisode,
        excluded: &std::collections::BTreeSet<String>,
    ) -> Result<ProviderCandidateSelection> {
        let now = self.now();
        let len = chain.candidates.len();
        let start = usize::try_from(episode.candidate_cursor)
            .unwrap_or(len)
            .min(len);
        let mut order: Vec<_> = (start..len).chain(0..start).collect();
        let selection = super::turn::TurnModelSelection::from_message(message)?;
        let requested = selection
            .recovery
            .as_ref()
            .map(|directive| &directive.fallback_model_ref);
        let mut reselection_reason = None;
        if let Some(requested) = requested {
            super::provider_recovery::resolve_from_captured(inputs, message, protocol)?;
            if let Some(index) = chain
                .candidates
                .iter()
                .position(|candidate| &candidate.model == requested)
            {
                order.retain(|candidate| *candidate != index);
                order.insert(0, index);
            } else {
                reselection_reason = Some("requested_model_not_in_effective_chain");
            }
        }
        // A new operator input tries healthy candidates before exercising its
        // one-shot permission to probe a local-policy cooldown.
        if episode.kind == ProviderRecoveryBudgetKind::Operator {
            let mut cooling = Vec::new();
            for &index in &order {
                if self
                    .inner
                    .runtime_db
                    .provider_admission_blocked(&chain.candidates[index].scopes, now)?
                    .is_some()
                {
                    cooling.push(index);
                    if requested == Some(&chain.candidates[index].model) {
                        reselection_reason = Some("requested_candidate_cooling");
                    }
                }
            }
            order.sort_by_key(|index| cooling.contains(index));
        }
        let mut earliest: Option<DateTime<Utc>> = None;
        let mut source = None;
        let mut untried = false;
        let mut attempted_candidates = 0;
        let mut pending_forward = false;
        for index in order {
            let candidate = &chain.candidates[index];
            let blocked = self
                .inner
                .runtime_db
                .provider_admission_blocked(&candidate.scopes, now)?;
            if let Some(blocked) = blocked {
                if earliest.is_none_or(|at| blocked.not_before < at) {
                    earliest = Some(blocked.not_before);
                    source = TransientParking::from_block(blocked, &candidate.scopes)?;
                }
            }
            if excluded.contains(&candidate.model.as_string()) {
                if requested == Some(&candidate.model) {
                    reselection_reason = Some("requested_candidate_excluded");
                }
                continue;
            }
            if self
                .inner
                .runtime_db
                .provider_recovery_candidate_attempted(&episode, &candidate.scopes)?
            {
                attempted_candidates += 1;
                if requested == Some(&candidate.model) {
                    reselection_reason = Some("requested_candidate_already_attempted");
                }
                continue;
            }
            untried = true;
            pending_forward |= index >= start;
            match self.inner.runtime_db.preview_provider_recovery_admission(
                &episode,
                &candidate.scopes,
                now,
            )? {
                ProviderRecoveryAdmissionPreview::Granted { is_probe } => {
                    // Do not renew a failed prefix's floor while a later probe
                    // is pending. A prefix recovered by another root is usable.
                    if episode.kind == ProviderRecoveryBudgetKind::Network
                        && index < start
                        && pending_forward
                        && is_probe
                    {
                        continue;
                    }
                    return Ok(ProviderCandidateSelection::Granted(Arc::new(
                        ProviderTurnAdmission {
                            db: self.inner.runtime_db.clone(),
                            clock: self.inner.clock.clone(),
                            attempt: attempt.clone(),
                            episode_key: episode.key().to_owned(),
                            chain_fingerprint: chain.fingerprint.clone(),
                            candidate: candidate.clone(),
                            next_cursor: u32::try_from(index + 1)
                                .context("provider chain too long")?,
                            recovery_reselection_reason: requested
                                .filter(|requested| *requested != &candidate.model)
                                .map(|_| {
                                    reselection_reason.unwrap_or("requested_candidate_unavailable")
                                }),
                            state: Mutex::new(RequestState {
                                cooldown_elapsed: Duration::zero(),
                                lease: None,
                                dispatch: None,
                                main_dispatch: false,
                                unknown_dispatch: false,
                                dispatched: false,
                                adapter_correctable_dispatch: false,
                                auth_refreshable_dispatch: false,
                                side_effect_boundary: episode.side_effect_boundary,
                            }),
                            input_fence: Mutex::new(None),
                            #[cfg(test)]
                            dispatch_barrier: Mutex::new(None),
                        },
                    )));
                }
                ProviderRecoveryAdmissionPreview::Blocked(blocked) => {
                    if requested == Some(&candidate.model) {
                        reselection_reason = Some("requested_candidate_cooling");
                    }
                    if earliest.is_none_or(|at| blocked.not_before < at) {
                        earliest = Some(blocked.not_before);
                        source = TransientParking::from_block(blocked, &candidate.scopes)?;
                    }
                }
                ProviderRecoveryAdmissionPreview::Denied(reason) => {
                    // A canonical or budget denial is not a cooldown deadline.
                    return Err(
                        DispatchDeferred(LocalDispatchDenial::Reservation(reason), None).into(),
                    );
                }
            }
        }
        if let Some(not_before) = earliest.or(episode.not_before) {
            return Ok(ProviderCandidateSelection::Cooling {
                not_before,
                untried,
                source,
            });
        }
        if attempted_candidates == len
            && self
                .inner
                .runtime_db
                .provider_recovery_epoch_has_settled_failure(episode)?
        {
            return Ok(ProviderCandidateSelection::Exhausted);
        }
        Err(DispatchDeferred(LocalDispatchDenial::NoEligibleCandidate, None).into())
    }

    /// Replan an unsent candidate cooldown, never execution or budget fences.
    async fn reselect_cooling_provider(
        &self,
        current: &Arc<ProviderTurnAdmission>,
        cooling_until: DateTime<Utc>,
        excluded: &mut std::collections::BTreeSet<String>,
    ) -> Result<CoolingReplanOutcome> {
        excluded.insert(current.model().as_string());
        let source_message_id = current
            .attempt
            .source_message_id
            .as_deref()
            .context("cooling provider source message missing")?;
        let (state, inputs) = {
            use super::resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey};
            let mutation = self.begin_mutation().await?;
            let (mut roots, _, _) = mutation.context_input_evidence_policy()?;
            roots.insert(InputEvidenceKey::new(
                InputEvidenceFamily::Message,
                source_message_id,
            ));
            roots.insert(InputEvidenceKey::new(
                InputEvidenceFamily::Attempt,
                &current.attempt.attempt_id,
            ));
            let inputs = mutation
                .capture_scoped_input_roots_read(
                    "provider_admission.reselect_cooling",
                    roots,
                    Default::default(),
                    true,
                    None,
                    None,
                )
                .context("cooling provider source message not persisted in prepared evidence")?;
            (mutation.state.clone(), inputs)
        };
        let protocol = inputs
            .execution_state_if_initialized()?
            .context("cooling provider execution state missing")?;
        let message = super::provider_recovery::captured_message(&inputs, source_message_id)?
            .context("cooling provider source message not persisted")?;
        let chain = self
            .provider_admission_chain(&state)?
            .context("cooling provider chain disappeared")?;
        ensure!(
            chain.fingerprint == current.chain_fingerprint,
            "provider chain changed during candidate replan"
        );
        let episode = current.episode()?;
        // before_dispatch already opened the epoch; replan cannot renew it.
        ensure!(
            episode.state == ProviderRecoveryBudgetState::Ready,
            "provider episode changed during candidate replan"
        );
        match self.available_provider_turn_candidate(
            &message,
            &current.attempt,
            &inputs,
            &protocol,
            &chain,
            &episode,
            excluded,
        )? {
            ProviderCandidateSelection::Granted(next) => {
                {
                    // Candidate reselection stays in the same turn: it cannot
                    // erase evidence that replay would repeat a prior request.
                    let previous = current
                        .state
                        .lock()
                        .map_err(|_| anyhow!("provider admission poisoned"))?;
                    let mut replacement = next
                        .state
                        .lock()
                        .map_err(|_| anyhow!("provider admission poisoned"))?;
                    replacement.dispatched |= previous.dispatched;
                    replacement.unknown_dispatch |= previous.unknown_dispatch;
                    replacement.side_effect_boundary |= previous.side_effect_boundary;
                    replacement.cooldown_elapsed = previous.cooldown_elapsed;
                }
                let model = next.model().clone();
                {
                    let mut active = self
                        .inner
                        .turn_provider_admission
                        .lock()
                        .map_err(|_| anyhow!("turn provider admission poisoned"))?;
                    ensure!(
                        active
                            .as_ref()
                            .is_some_and(|active| Arc::ptr_eq(active, current)),
                        "provider admission changed during candidate replan"
                    );
                    *active = Some(next);
                }
                self.append_original_audit_event(AuditEvent::legacy(
                    "provider_candidate_reselected",
                    serde_json::json!({
                        "from_model_ref": current.model(),
                        "model_ref": model,
                        "episode_key": episode.key(),
                        "dispatch_occurred": false,
                        "predicate": "scope_cooling",
                        "cooling_until": cooling_until,
                    }),
                ))
                .await?;
                Ok(CoolingReplanOutcome::Reselect(model))
            }
            // A continuation has already crossed its source replay boundary.
            // Exhausted candidate selection must not mutate it into source parking.
            ProviderCandidateSelection::Cooling {
                not_before, source, ..
            } => Ok(CoolingReplanOutcome::Wait(
                episode
                    .not_before
                    .map_or(not_before, |floor| floor.max(not_before)),
                source,
            )),
            // Local replan exclusions are not a failed-epoch exhaustion proof.
            ProviderCandidateSelection::Exhausted => {
                Err(DispatchDeferred(LocalDispatchDenial::NoEligibleCandidate, None).into())
            }
        }
    }

    /// A local denial may change candidates or wait, never replay the source.
    pub(super) async fn continue_cooling_provider(
        &self,
        error: anyhow::Error,
        excluded: &mut std::collections::BTreeSet<String>,
        may_reselect: bool,
        round: usize,
        observed_interjections: &mut std::collections::BTreeSet<String>,
    ) -> Result<CoolingContinuation> {
        if !crate::provider::is_dispatch_guard_rejected(&error) || dispatch_pause(&error).is_some()
        {
            return Err(error);
        }
        let Some(mut cooling_until) = scope_cooling_deadline(&error) else {
            return Err(error);
        };
        let current = self
            .active_provider_admission()?
            .context("cooling provider admission missing")?;
        {
            let state = current
                .state
                .lock()
                .map_err(|_| anyhow!("provider admission poisoned"))?;
            if state.dispatch.is_some() || state.unknown_dispatch {
                return Err(error);
            }
        }
        let mut source = None;
        // A first send has no completed round to port to another candidate.
        if may_reselect || round == 1 {
            match self
                .reselect_cooling_provider(&current, cooling_until, excluded)
                .await
                .context("scope cooldown candidate replan failed")?
            {
                CoolingReplanOutcome::Reselect(model) => {
                    return Ok(CoolingContinuation::Reselect(model));
                }
                CoolingReplanOutcome::Wait(not_before, copy) => {
                    cooling_until = not_before;
                    source = copy;
                }
            }
        }
        let reason = dispatch_denial(&error)
            .expect("typed availability was checked")
            .0;
        let pause = {
            let state = current
                .state
                .lock()
                .map_err(|_| anyhow!("provider admission poisoned"))?;
            current.availability_pause(&state, reason, Some(cooling_until), source.as_ref())
        };
        let failure = match pause {
            Ok(Some(pause)) => return Err(error.context(DispatchDeferred(reason, Some(pause)))),
            Err(cause) => error.context(cause).context(DispatchDeferred(
                LocalDispatchDenial::CooldownPersistenceFailed,
                None,
            )),
            Ok(None) => {
                let result = self
                    .wait_for_cooling_provider(
                        &current,
                        cooling_until,
                        round,
                        observed_interjections,
                    )
                    .await;
                let Err(ref cause) = result else {
                    return result;
                };
                let Some(exhausted) = cause.downcast_ref::<CoolingBudgetExceeded>() else {
                    return result;
                };
                // A different scope may have recovered while we were asleep.
                if may_reselect || round == 1 {
                    if let CoolingReplanOutcome::Reselect(model) = self
                        .reselect_cooling_provider(&current, exhausted.0, excluded)
                        .await?
                    {
                        return Ok(CoolingContinuation::Reselect(model));
                    }
                }
                // The in-flight request never left this process and prior
                // completed rounds are durable in the transcript. Park a
                // recheck instead of requiring attention: the queue wakes at
                // the cooled deadline without a new operator message, and the
                // parked resume carries the completed tool results instead of
                // replaying them.
                // Park at the observed cooldown deadline, not the budget
                // expiry: the queue must wake only when the provider can
                // actually serve the retried request.
                let recheck_not_before = cooling_until.max(exhausted.0);
                match current.cooldown_recheck_pause(recheck_not_before) {
                    Ok(pause) => {
                        self.append_original_audit_event(AuditEvent::legacy(
                            "provider_cooldown_recheck",
                            serde_json::json!({
                                "outcome": "recheck_scheduled",
                                "reselect_eligible": may_reselect || round == 1,
                                "reselect_attempted": may_reselect || round == 1,
                                "not_before": pause.parking.not_before,
                                "episode_key": current.episode()?.key(),
                                "model_ref": current.model().as_string(),
                                "round": round,
                            }),
                        ))
                        .await?;
                        return Err(error.context(DispatchDeferred(
                            LocalDispatchDenial::CooldownRecheckScheduled,
                            Some(pause),
                        )));
                    }
                    Err(cause) => {
                        self.append_original_audit_event(AuditEvent::legacy(
                            "provider_cooldown_recheck",
                            serde_json::json!({
                                "outcome": if may_reselect || round == 1 {
                                    "no_eligible_candidate"
                                } else {
                                    "reselect_not_attempted"
                                },
                                "parking_error": cause.to_string(),
                                "deadline": recheck_not_before,
                                "episode_key": current.episode().ok().map(|e| e.key().to_owned()),
                                "model_ref": current.model().as_string(),
                                "round": round,
                            }),
                        ))
                        .await
                        .ok();
                        error
                            .context(cause)
                            .context(DispatchDeferred(LocalDispatchDenial::CooldownUnsafe, None))
                    }
                }
            }
        };
        Err(self.local_provider_dispatch_error(failure).await)
    }

    async fn wait_for_cooling_provider(
        &self,
        current: &Arc<ProviderTurnAdmission>,
        original_deadline: DateTime<Utc>,
        round: usize,
        observed_interjections: &mut std::collections::BTreeSet<String>,
    ) -> Result<CoolingContinuation> {
        let episode = current.episode()?;
        let abort = self.current_run_abort_token().await;
        let mut deadline = original_deadline;
        let mut visible = None;
        let result: Result<CoolingContinuation> = async {
            loop {
                let input_changed = self.inner.operator_interjection_notify.notified();
                tokio::pin!(input_changed);
                input_changed.as_mut().enable();
                if let Some(abort) = abort.as_ref().filter(|abort| abort.token.is_cancelled()) {
                    return Err(super::CurrentRunAborted {
                        run_id: abort.run_id.clone(),
                        reason: abort.reason(),
                    }
                    .into());
                }
                {
                    let state = current
                        .state
                        .lock()
                        .map_err(|_| anyhow!("provider admission poisoned"))?;
                    ensure!(
                        state.dispatch.is_none() && !state.unknown_dispatch,
                        "cannot wait with an in-flight or unknown provider request"
                    );
                }
                ensure!(
                    self.inner
                        .runtime_db
                        .provider_recovery_attempt_rejection(&episode, &current.attempt,)?
                        .is_none(),
                    "canonical provider execution changed during cooldown wait"
                );
                let agent_state = self.inner.agent.lock().await.state.clone();
                ensure!(
                    self.provider_admission_chain(&agent_state)?
                        .is_some_and(|chain| chain.fingerprint == current.chain_fingerprint),
                    "provider chain changed during cooldown wait"
                );
                let now = self.now();
                let blocked = self
                    .inner
                    .runtime_db
                    .provider_admission_blocked(&current.candidate.scopes, now)?;
                if let Some(blocked) = blocked.as_ref() {
                    deadline = deadline.max(blocked.not_before);
                }
                if self
                    .has_unseen_cooling_interjection(round, observed_interjections)
                    .await?
                {
                    return Ok(CoolingContinuation::Interject);
                }
                if now >= deadline {
                    return Ok(CoolingContinuation::RetrySame);
                }
                let elapsed = current
                    .state
                    .lock()
                    .map_err(|_| anyhow!("provider admission poisoned"))?
                    .cooldown_elapsed;
                if deadline - now > Duration::seconds(30) - elapsed {
                    return Err(CoolingBudgetExceeded(deadline).into());
                }
                let cause = blocked
                    .as_ref()
                    .map(|blocked| {
                        self.inner
                            .runtime_db
                            .provider_cooldown_cause(&blocked.scope)
                    })
                    .transpose()?
                    .flatten()
                    .map(super::provider_cooldown_wait::cooldown_cause_summary)
                    .unwrap_or_else(|| crate::types::ProviderCooldownCauseSummary {
                        detail_unavailable_reason: Some("cause_record_unavailable".into()),
                        ..Default::default()
                    });
                let next_visible = (deadline, cause.clone());
                if visible.as_ref() != Some(&next_visible) {
                    if visible.is_none() {
                        self.begin_provider_cooldown_wait(crate::types::ProviderCooldownWait {
                            turn_id: agent_state.current_turn_id.clone(),
                            turn_index: agent_state.turn_index,
                            attempt_id: Some(current.attempt.attempt_id.clone()),
                            model: Some(current.model().clone()),
                            started_at: now,
                            not_before: deadline,
                            cause,
                        })
                        .await?;
                    } else {
                        self.extend_provider_cooldown_wait(deadline, Some(cause))
                            .await?;
                    }
                    visible = Some(next_visible);
                }
                let recheck = deadline;
                let sleep_start = self.now();
                if let Some(abort) = abort.as_ref() {
                    tokio::select! {
                        _ = self.inner.clock.sleep_until(recheck) => {}
                        _ = &mut input_changed => {}
                        _ = abort.token.cancelled() => {
                            return Err(super::CurrentRunAborted {
                                run_id: abort.run_id.clone(),
                                reason: abort.reason(),
                            }.into());
                        }
                    }
                } else {
                    tokio::select! {
                        _ = self.inner.clock.sleep_until(recheck) => {}
                        _ = &mut input_changed => {}
                    }
                }
                let slept = (self.now() - sleep_start).max(Duration::zero());
                current
                    .state
                    .lock()
                    .map_err(|_| anyhow!("provider admission poisoned"))?
                    .cooldown_elapsed += slept;
            }
        }
        .await;
        if visible.is_some() {
            use crate::types::ProviderCooldownWaitEndOutcome;
            let outcome = match &result {
                Ok(CoolingContinuation::Interject) => ProviderCooldownWaitEndOutcome::Interjected,
                Ok(_) => ProviderCooldownWaitEndOutcome::Resumed,
                Err(error) if error.downcast_ref::<super::CurrentRunAborted>().is_some() => {
                    ProviderCooldownWaitEndOutcome::Cancelled
                }
                Err(_) => ProviderCooldownWaitEndOutcome::ValidationFailed,
            };
            self.end_provider_cooldown_wait(outcome).await?;
        }
        result
    }

    fn persist_provider_queue_parking(
        &self,
        message: &MessageEnvelope,
        chain: &Chain,
        episode: &ProviderRecoveryEpisode,
        not_before: DateTime<Utc>,
        exhausted: bool,
        source: Option<&TransientParking>,
    ) -> Result<Option<AuditEvent>> {
        let parking = ProviderQueueParking {
            agent_id: message.agent_id.clone(),
            message_id: message.id.clone(),
            chain_fingerprint: chain.fingerprint.clone(),
            episode_key: episode.key().to_owned(),
            not_before,
            reason: if exhausted {
                "recovery_budget_exhausted"
            } else {
                "chain_cooling"
            }
            .into(),
        };
        if self
            .inner
            .runtime_db
            .park_provider_queue_with_source(&parking, source.map(|source| (episode, source)))?
        {
            Ok(Some(AuditEvent::legacy(
                "provider_queue_parked",
                serde_json::json!({
                    "agent_id": parking.agent_id,
                    "message_id": parking.message_id,
                    "reason": parking.reason,
                    "not_before": parking.not_before,
                    "episode_key": parking.episode_key,
                    "request_count": episode.request_count,
                    "candidate_cursor": episode.candidate_cursor,
                    "untried_candidates": exhausted,
                }),
            )))
        } else {
            Ok(None)
        }
    }

    pub(super) fn active_provider_admission(&self) -> Result<Option<Arc<ProviderTurnAdmission>>> {
        Ok(self
            .inner
            .turn_provider_admission
            .lock()
            .map_err(|_| anyhow!("turn provider admission poisoned"))?
            .clone())
    }

    pub(super) fn activate_provider_admission(
        &self,
        admission: Option<Arc<ProviderTurnAdmission>>,
    ) -> Result<ActiveAdmission> {
        let mut active = self
            .inner
            .turn_provider_admission
            .lock()
            .map_err(|_| anyhow!("turn provider admission poisoned"))?;
        ensure!(active.is_none(), "another provider turn is already active");
        *active = admission;
        Ok(ActiveAdmission {
            inner: self.inner.clone(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("provider cooldown exceeds remaining turn budget")]
struct CoolingBudgetExceeded(DateTime<Utc>);

fn scope_cooling_deadline(error: &anyhow::Error) -> Option<DateTime<Utc>> {
    dispatch_denial(error).and_then(|denial| match denial.0 {
        LocalDispatchDenial::ScopeCooling { not_before } => Some(not_before),
        _ => None,
    })
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
