use super::*;
use crate::domain::execution_protocol::WorkItemExecutionState;
use crate::domain::scheduler::SchedulerScenarioClass;
use crate::runtime::closure::runtime_error_active_at;
use crate::storage::{AppStorage, WorkQueueReadModel};
use crate::types::{
    AgentPostureProjection, AgentSchedulingPosture, AgentStatus, ExternalWaitRecoverability,
    MessageEnvelope, TaskRecord, TimerStatus, TurnTerminalKind, WaitConditionKind,
    WaitConditionRecord, WaitConditionStatus, WorkItemRecord, WorkItemSchedulingState,
    WorkReactivationMode, WorkReactivationSignal,
};
use chrono::{DateTime, Utc};
pub(crate) use holon_domain::is_terminal_task_status;
pub(super) use holon_domain::wake_matching::message_matches_wait_condition;
pub(super) use holon_scheduler::activation::is_retired_work_item_recheck;
pub(crate) use holon_scheduler::activation::{
    authenticated_operator_ingress, is_operator_interjection_message,
    runtime_owned_internal_followup, CanonicalActivationCandidate, CanonicalActivationScenario,
    EXACT_TASK_REJOIN_SCENARIO, EXACT_WAIT_RESUME_SCENARIO,
    WORK_ITEM_AUTONOMOUS_CONTINUATION_SCENARIO,
};
pub(crate) use holon_scheduler::decision::{
    wake_hint_idempotency_key, work_queue_tick_idempotency_key, SchedulerBoundary,
    SchedulerDecision, SchedulerDecisionKind, SchedulerDuplicateEvidence, SchedulerIdleSignal,
    SchedulerInput,
};
use std::collections::HashMap;

/// The ordinary closure policy has always observed the latest 64 Briefs.
pub(crate) const SCHEDULER_BRIEF_LIMIT: usize = 64;

/// Initialization/planning only; prompt rendering keeps its frozen own policy.
pub(crate) fn include_scheduler_brief_window(
    windows: &mut Vec<crate::runtime_db::input_evidence_snapshot::InputWindowRequest>,
) {
    use crate::runtime::resident_input_evidence::InputWindowSelector;
    if let Some(window) = windows
        .iter_mut()
        .find(|window| window.selector == InputWindowSelector::RecentBriefs)
    {
        window.limit = window.limit.max(SCHEDULER_BRIEF_LIMIT);
    } else {
        windows.push(
            crate::runtime_db::input_evidence_snapshot::InputWindowRequest {
                selector: InputWindowSelector::RecentBriefs,
                limit: SCHEDULER_BRIEF_LIMIT,
            },
        );
    }
}

#[cfg(test)]
pub(crate) const REDUCER_ONLY_CANDIDATES_SCENARIO: SchedulerScenarioClass =
    SchedulerScenarioClass::ReducerOnlyCandidates;
mod diagnostics;
mod projection;
mod semantic_selection;

#[cfg(test)]
pub(crate) use diagnostics::append_scheduling_advisories;
pub(crate) use diagnostics::pending_deferred_activation_advisory;
pub(super) use diagnostics::pending_scheduling_advisory_events;
#[cfg(test)]
pub(crate) use diagnostics::scheduling_advisories_for_facts;
pub(crate) use diagnostics::scheduling_advisories_for_selected_facts;
pub(crate) use diagnostics::{
    pending_interrupted_replay_source_advisory, pending_queue_head_starved_advisory,
    QUEUE_HEAD_STARVATION_AFTER_MS,
};
// Preserve the pre-split scheduler facade even when the current crate has no callers.
#[cfg(test)]
pub(crate) use diagnostics::{scheduling_advisories, scheduling_advisories_with_queue_len};
#[allow(unused_imports)]
pub(crate) use diagnostics::{
    scheduling_advisory_event, SchedulingAdvisory, SchedulingAdvisorySeverity,
};
pub(crate) use projection::{
    SchedulerAgentSnapshot, SchedulerObservations, SchedulerProjection, SchedulerWorkSelection,
};
#[cfg(test)]
pub(crate) use semantic_selection::AutonomousContinuationSnapshotIdentity;
pub(crate) use semantic_selection::{
    resolve_autonomous_continuation_work_item, select_autonomous_continuation_with_async_hook,
    select_autonomous_continuation_with_hook, AsyncSemanticCandidateSelectionHook,
    SemanticCandidateSelectionHook, StaticSemanticCandidateSelectionHook,
};
pub(crate) use semantic_selection::{
    AutonomousContinuationCandidate, AutonomousContinuationProposal,
    AutonomousContinuationSelectionContext, SemanticCandidateSelectionHookError,
    SemanticCandidateSelectionHookErrorKind, SemanticCandidateSelectionHookResult,
};

pub(crate) fn decide_next_action(
    projection: &SchedulerProjection,
    boundary: SchedulerBoundary,
    input: SchedulerInput<'_>,
) -> SchedulerDecision {
    holon_scheduler::decision::decide_next_action(&projection.decision_facts(), boundary, input)
}

pub(crate) fn wait_decision_for_projection(
    projection: &SchedulerProjection,
) -> Option<SchedulerDecision> {
    holon_scheduler::decision::wait_decision_for_projection(&projection.decision_facts())
}

#[cfg(all(test, any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a")))]
pub(crate) fn idle_boundary_decision(
    projection: &SchedulerProjection,
    boundary: impl Into<String>,
) -> SchedulerDecision {
    holon_scheduler::decision::idle_boundary_decision(&projection.decision_facts(), boundary)
}

pub(crate) fn canonical_activation_candidate(
    message: &MessageEnvelope,
    _continuation_resolution: Option<&ContinuationResolution>,
    task: Option<&TaskRecord>,
) -> Result<Option<CanonicalActivationCandidate>> {
    holon_scheduler::activation::canonical_activation_candidate(message, task)
}

pub(crate) fn resolve_canonical_activation_scenario(
    projection: &SchedulerProjection,
    message: &MessageEnvelope,
    candidate: CanonicalActivationCandidate,
) -> Result<Option<CanonicalActivationScenario>> {
    holon_scheduler::activation::resolve_canonical_activation_scenario(
        &projection.activation_facts(),
        message,
        candidate,
    )
}

pub(super) fn matching_wait_conditions<'a>(
    projection: &'a SchedulerProjection,
    message: &MessageEnvelope,
) -> Vec<&'a WaitConditionRecord> {
    holon_scheduler::activation::matching_wait_conditions(&projection.activation_facts(), message)
}

/// Typed boundary for operator interjection drainage within a turn.
/// Replaces the previous single string-labeled drain path so each boundary
/// gets its own shadow comparison facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InterjectionBoundary {
    AfterProviderRound,
    BeforeToolExecution,
    AfterToolResults,
    BeforeProviderContinuation,
}

impl InterjectionBoundary {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::AfterProviderRound => "after_provider_round",
            Self::BeforeToolExecution => "before_tool_execution",
            Self::AfterToolResults => "after_tool_results",
            Self::BeforeProviderContinuation => "before_provider_continuation",
        }
    }
}

pub(crate) fn scheduler_decision_event(decision: &SchedulerDecision) -> AuditEvent {
    AuditEvent::legacy(
        "scheduler_decision",
        serde_json::json!({
            "decision": decision.kind.as_str(),
            "reason": &decision.reason,
            "model_reentry": decision.model_reentry,
            "liveness_only": decision.liveness_only,
            "message_id": &decision.message_id,
            "work_item_id": &decision.work_item_id,
            "task_id": &decision.task_id,
            "boundary": &decision.boundary,
            "evidence": &decision.evidence,
        }),
    )
}

pub(crate) fn scheduler_diagnostic_event(
    agent_id: &str,
    decision: &SchedulerDecision,
) -> Result<AuditEvent> {
    let payload = scheduler_diagnostic_audit_event(agent_id, decision);
    AuditEvent::typed(
        crate::runtime_event::RuntimeEventKind::SchedulerDiagnostic,
        &payload,
    )
}

pub(crate) fn scheduler_invariant_diagnostic_event(
    agent_id: &str,
    code: &str,
    boundary: &'static str,
    work_item_id: Option<String>,
    message_id: Option<String>,
    evidence: Vec<String>,
) -> Result<AuditEvent> {
    AuditEvent::typed(
        crate::runtime_event::RuntimeEventKind::SchedulerDiagnostic,
        &crate::types::SchedulerDiagnosticAuditEvent {
            agent_id: agent_id.to_string(),
            decision: "InvariantViolation".into(),
            reason: code.to_string(),
            boundary: Some(boundary.into()),
            scenario_class: None,
            work_item_id,
            message_id,
            task_id: None,
            evidence,
        },
    )
}

pub(crate) fn scheduler_decision_events(
    agent_id: &str,
    decision: &SchedulerDecision,
) -> Result<[AuditEvent; 2]> {
    Ok([
        scheduler_diagnostic_event(agent_id, decision)?,
        scheduler_decision_event(decision),
    ])
}

#[cfg(test)]
pub(crate) fn append_scheduler_decision(
    storage: &AppStorage,
    agent_id: &str,
    decision: &SchedulerDecision,
) -> Result<bool> {
    let events = scheduler_decision_events(agent_id, decision)?;
    let legacy_event = &events[1];
    let recent_events = storage.read_recent_events(32)?;
    if recent_scheduler_decision_is_duplicate(&recent_events, legacy_event) {
        return Ok(false);
    }
    storage.append_events(&events)?;
    Ok(true)
}

pub(super) fn recent_scheduler_decision_is_duplicate(
    recent_events: &[AuditEvent],
    legacy_event: &AuditEvent,
) -> bool {
    let signature = scheduler_decision_signature(&legacy_event.data);
    // Suppress only when the most recent same-signature occurrence in the
    // window has no model-reentry decision after it: idle boundary alternation
    // still dedupes, while a genuine work -> idle revert is recorded so the
    // latest recorded decision keeps mirroring the current posture.
    let mut duplicate = false;
    let mut model_reentry_since_last_match = false;
    for event in recent_events {
        if event.kind != legacy_event.kind {
            continue;
        }
        if scheduler_decision_signature(&event.data) == signature {
            duplicate = true;
            model_reentry_since_last_match = false;
        } else if scheduler_decision_model_reentry(&event.data) {
            model_reentry_since_last_match = true;
        }
    }
    duplicate && !model_reentry_since_last_match
}

fn scheduler_decision_model_reentry(data: &serde_json::Value) -> bool {
    data.get("model_reentry")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

type SchedulerDecisionSignature<'a> = (
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    bool,
    bool,
);

/// Stable identity of a scheduler decision for duplicate suppression.
///
/// Idle run loops alternate boundaries (`run_loop_idle` / `idle_tick`) with the
/// same wait decision, so comparing only the latest same-kind event never
/// matches: each decision must be compared against its own most recent
/// occurrence. Volatile evidence (per-tick idempotency keys, active counts) is
/// excluded so an unchanged scheduler state is recorded once. The
/// `model_reentry` / `liveness_only` posture flags are part of the identity so
/// a flag flip can never be merged away.
fn scheduler_decision_signature(data: &serde_json::Value) -> SchedulerDecisionSignature<'_> {
    fn field<'a>(data: &'a serde_json::Value, key: &str) -> Option<&'a str> {
        data.get(key).and_then(serde_json::Value::as_str)
    }
    (
        field(data, "decision"),
        field(data, "reason"),
        field(data, "boundary"),
        field(data, "message_id"),
        field(data, "work_item_id"),
        field(data, "task_id"),
        scheduler_decision_model_reentry(data),
        data.get("liveness_only")
            .and_then(serde_json::Value::as_bool)
            == Some(true),
    )
}

pub(crate) fn scheduler_diagnostic_audit_event(
    agent_id: &str,
    decision: &SchedulerDecision,
) -> crate::types::SchedulerDiagnosticAuditEvent {
    crate::types::SchedulerDiagnosticAuditEvent {
        agent_id: agent_id.to_string(),
        decision: decision.kind.as_str().to_string(),
        reason: decision.reason.clone(),
        boundary: decision.boundary.clone(),
        scenario_class: None,
        work_item_id: decision.work_item_id.clone(),
        message_id: decision.message_id.clone(),
        task_id: decision.task_id.clone(),
        evidence: decision.evidence.clone(),
    }
}

#[cfg(test)]
pub(crate) fn authority_scenarios_for_message_claim(
    projection: &SchedulerProjection,
    message: &MessageEnvelope,
    continuation_resolution: Option<&ContinuationResolution>,
) -> Vec<SchedulerScenarioClass> {
    let mut scenarios = Vec::with_capacity(1);
    if message_admission_scenario_applies(message, continuation_resolution) {
        scenarios.push(REDUCER_ONLY_CANDIDATES_SCENARIO);
    }
    if wait_resume_scenario_applies(projection, message) {
        scenarios.push(
            wait_resume_scenario_class(message)
                .expect("applicable wait resume has a registered scenario class"),
        );
    }
    scenarios
}

#[cfg(test)]
fn message_admission_scenario_applies(
    message: &MessageEnvelope,
    continuation_resolution: Option<&ContinuationResolution>,
) -> bool {
    matches!(
        continuation_resolution.map(|resolution| resolution.class),
        None | Some(
            crate::types::ContinuationClass::LocalContinuation
                | crate::types::ContinuationClass::LivenessOnly
        )
    ) && !matches!(
        message.kind,
        MessageKind::OperatorPrompt | MessageKind::TaskResult | MessageKind::SystemTick
    )
}

#[cfg(test)]
fn wait_resume_scenario_class(message: &MessageEnvelope) -> Option<SchedulerScenarioClass> {
    match message.kind {
        MessageKind::TaskResult => Some(EXACT_TASK_REJOIN_SCENARIO),
        MessageKind::CallbackEvent
        | MessageKind::WebhookEvent
        | MessageKind::ChannelEvent
        | MessageKind::TimerTick
        | MessageKind::SystemTick => Some(EXACT_WAIT_RESUME_SCENARIO),
        _ => None,
    }
}

#[cfg(test)]
fn wait_resume_scenario_applies(
    projection: &SchedulerProjection,
    message: &MessageEnvelope,
) -> bool {
    matches!(
        message.kind,
        MessageKind::TaskResult
            | MessageKind::CallbackEvent
            | MessageKind::WebhookEvent
            | MessageKind::ChannelEvent
            | MessageKind::TimerTick
            | MessageKind::SystemTick
    ) && !matching_wait_conditions(projection, message).is_empty()
}

pub(crate) fn projected_status_for_idle(
    state: &AgentState,
    _storage: &AppStorage,
) -> Result<AgentStatus> {
    if matches!(state.status, AgentStatus::Asleep | AgentStatus::Stopped) {
        return Ok(state.status.clone());
    }
    Ok(AgentStatus::AwakeIdle)
}

pub(crate) fn apply_idle_projection(state: &mut AgentState, storage: &AppStorage) -> Result<()> {
    state.status = projected_status_for_idle(state, storage)?;
    state.current_run_id = None;
    Ok(())
}

pub(crate) fn apply_running_projection(state: &mut AgentState, run_id: String) {
    state.status = AgentStatus::AwakeRunning;
    state.current_run_id = Some(run_id);
}

pub(crate) fn apply_message_wake_projection(state: &mut AgentState) -> bool {
    if matches!(state.status, AgentStatus::Asleep | AgentStatus::Booting) {
        state.status = AgentStatus::AwakeIdle;
        state.sleeping_until = None;
        return true;
    }
    false
}

#[cfg(test)]
pub(crate) fn apply_start_projection(state: &mut AgentState) {
    state.status = AgentStatus::AwakeIdle;
    state.current_run_id = None;
}

pub(crate) fn apply_stop_projection(state: &mut AgentState) {
    state.status = AgentStatus::Stopped;
    state.current_run_id = None;
    state.sleeping_until = None;
    state.pending_wake_hint = None;
    if let Some(batch) = state.inbox_wake.as_mut() {
        batch.settle();
    }
}

pub(crate) fn apply_sleep_projection(
    state: &mut AgentState,
    sleeping_until: Option<DateTime<Utc>>,
) {
    state.status = AgentStatus::Asleep;
    state.current_run_id = None;
    state.sleeping_until = sleeping_until;
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AgentState, PendingWakeHint};

    // --- apply_start_projection ---

    #[test]
    fn apply_start_sets_awake_idle_and_clears_run() {
        let mut state = AgentState::new("test");
        state.status = AgentStatus::Stopped;
        state.current_run_id = Some("stale".into());
        apply_start_projection(&mut state);
        assert_eq!(state.status, AgentStatus::AwakeIdle);
        assert_eq!(state.current_run_id, None);
    }

    // --- apply_stop_projection ---

    #[test]
    fn apply_stop_clears_all_runtime_state() {
        let mut state = AgentState::new("test");
        state.status = AgentStatus::AwakeRunning;
        state.current_run_id = Some("run-1".into());
        state.sleeping_until = Some(Utc::now());
        state.pending_wake_hint = Some(PendingWakeHint {
            reason: "test".into(),
            description: None,
            source: None,
            scope: None,
            external_trigger_id: None,
            resource: None,
            body: None,
            content_type: None,
            correlation_id: None,
            causation_id: None,
            created_at: Utc::now(),
        });
        apply_stop_projection(&mut state);
        assert_eq!(state.status, AgentStatus::Stopped);
        assert_eq!(state.current_run_id, None);
        assert_eq!(state.sleeping_until, None);
        assert_eq!(state.pending_wake_hint, None);
    }

    // --- apply_sleep_projection ---

    #[test]
    fn apply_sleep_sets_status_and_clears_run() {
        let mut state = AgentState::new("test");
        state.status = AgentStatus::AwakeRunning;
        state.current_run_id = Some("run-1".into());
        let until = Utc::now() + chrono::Duration::hours(1);
        apply_sleep_projection(&mut state, Some(until));
        assert_eq!(state.status, AgentStatus::Asleep);
        assert_eq!(state.current_run_id, None);
        assert_eq!(state.sleeping_until, Some(until));
    }

    #[test]
    fn apply_sleep_indefinite_clears_sleeping_until() {
        let mut state = AgentState::new("test");
        state.sleeping_until = Some(Utc::now());
        apply_sleep_projection(&mut state, None);
        assert_eq!(state.status, AgentStatus::Asleep);
        assert_eq!(state.sleeping_until, None);
    }

    // --- apply_running_projection ---

    #[test]
    fn apply_running_sets_awake_running_with_run_id() {
        let mut state = AgentState::new("test");
        state.status = AgentStatus::AwakeIdle;
        apply_running_projection(&mut state, "run-42".into());
        assert_eq!(state.status, AgentStatus::AwakeRunning);
        assert_eq!(state.current_run_id.as_deref(), Some("run-42"));
    }

    // --- apply_message_wake_projection ---

    #[test]
    fn apply_message_wake_from_asleep_returns_true() {
        let mut state = AgentState::new("test");
        state.status = AgentStatus::Asleep;
        state.sleeping_until = Some(Utc::now());
        assert!(apply_message_wake_projection(&mut state));
        assert_eq!(state.status, AgentStatus::AwakeIdle);
        assert_eq!(state.sleeping_until, None);
    }

    #[test]
    fn apply_message_wake_from_booting_returns_true() {
        let mut state = AgentState::new("test");
        state.status = AgentStatus::Booting;
        assert!(apply_message_wake_projection(&mut state));
        assert_eq!(state.status, AgentStatus::AwakeIdle);
    }

    #[test]
    fn apply_message_wake_from_running_returns_false() {
        let mut state = AgentState::new("test");
        state.status = AgentStatus::AwakeRunning;
        assert!(!apply_message_wake_projection(&mut state));
        assert_eq!(state.status, AgentStatus::AwakeRunning);
    }
}
