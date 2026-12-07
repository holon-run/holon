use std::collections::HashMap;

use anyhow::{anyhow, bail, Result};
use holon_domain::{
    message_has_provider_recovery_provenance,
    scheduler::{SchedulerOwner, SchedulerScenarioClass},
    wake_matching::{
        is_agent_message, message_matches_wait_condition, scheduler_wait_correlation,
        trigger_wait_order,
    },
    AdmissionContext, AuthorityClass, MessageDeliverySurface, MessageEnvelope, MessageKind,
    MessageOrigin, Priority, TaskRecord, TaskStatus, WaitConditionKind, WaitConditionRecord,
    WaitConditionStatus, WakeSource, WorkItemRecord,
};

pub const WORK_ITEM_AUTONOMOUS_CONTINUATION_SCENARIO: SchedulerScenarioClass =
    SchedulerScenarioClass::WorkItemAutonomousContinuation;
pub const EXACT_TASK_REJOIN_SCENARIO: SchedulerScenarioClass =
    SchedulerScenarioClass::ExactTaskRejoin;
pub const EXACT_WAIT_RESUME_SCENARIO: SchedulerScenarioClass =
    SchedulerScenarioClass::ExactWaitResume;
const EXPLICITLY_BOUND_OPERATOR_INPUT_SCENARIO: SchedulerScenarioClass =
    SchedulerScenarioClass::ExplicitlyBoundOperatorInput;

/// Canonical execution facts selected by Runtime from its validated observation.
#[derive(Clone, Copy)]
pub struct ActivationFacts<'a> {
    pub activation_waits: &'a [WaitConditionRecord],
    pub canonical_work_states: Option<&'a HashMap<String, CanonicalWorkExecutionState>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalWorkExecutionState {
    Runnable {
        source_revision: u64,
        generation: u64,
    },
    Waiting {
        wait_id: String,
    },
    Other,
}

impl ActivationFacts<'_> {
    pub fn execution_authorizes_autonomous(&self, work_item: &WorkItemRecord) -> bool {
        // None means the legacy scheduler opted out of canonical execution authority.
        self.canonical_work_states.is_none_or(|states| {
            matches!(
                states.get(&work_item.id),
                Some(CanonicalWorkExecutionState::Runnable { source_revision, .. })
                    if *source_revision == work_item.revision
            )
        })
    }

    pub fn autonomous_execution_generation(&self, work_item: &WorkItemRecord) -> Option<u64> {
        match self
            .canonical_work_states
            .and_then(|states| states.get(&work_item.id))
        {
            Some(CanonicalWorkExecutionState::Runnable {
                source_revision,
                generation,
            }) if *source_revision == work_item.revision => Some(*generation),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalActivationScenario {
    UnboundProviderRecovery {
        agent_id: String,
    },
    WorkItemAutonomousContinuation {
        work_item_id: String,
        expected_work_item_revision: u64,
        expected_work_item_generation: Option<u64>,
    },
    ProviderRecovery {
        work_item_id: String,
    },
    InternalFollowup {
        work_item_id: String,
    },
    ExactTaskRejoin {
        task_id: String,
        work_item_id: String,
        wait_id: Option<String>,
    },
    ExactWaitResume {
        owner: SchedulerOwner,
        wait_id: String,
    },
    LifecycleExternalNudge {
        agent_id: String,
    },
    ExplicitlyBoundOperatorInput {
        work_item_id: String,
        wait_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalActivationCandidate {
    UnboundProviderRecovery {
        agent_id: String,
    },
    UnboundTaskResultWaitOrReduce,
    WorkItemAutonomousContinuation {
        work_item_id: String,
        expected_work_item_revision: u64,
        expected_work_item_generation: Option<u64>,
    },
    ProviderRecovery {
        work_item_id: String,
    },
    InternalFollowup {
        work_item_id: String,
    },
    ExactTaskRejoin {
        task_id: String,
        work_item_id: String,
    },
    ExactWaitResume {
        expected_work_item_id: Option<String>,
        correlated_wait: Option<String>,
    },
    LifecycleExternalNudge {
        agent_id: String,
    },
    ExplicitlyBoundOperatorInput {
        work_item_id: String,
    },
}

impl CanonicalActivationScenario {
    pub fn work_item_id(&self) -> Option<&str> {
        match self {
            Self::WorkItemAutonomousContinuation { work_item_id, .. }
            | Self::ProviderRecovery { work_item_id }
            | Self::InternalFollowup { work_item_id }
            | Self::ExactTaskRejoin { work_item_id, .. }
            | Self::ExplicitlyBoundOperatorInput { work_item_id, .. } => Some(work_item_id),
            Self::ExactWaitResume { owner, .. } => owner.work_item_id(),
            Self::LifecycleExternalNudge { .. } | Self::UnboundProviderRecovery { .. } => None,
        }
    }
}

impl CanonicalActivationCandidate {
    pub fn scenario_class(&self) -> SchedulerScenarioClass {
        match self {
            Self::UnboundTaskResultWaitOrReduce => EXACT_WAIT_RESUME_SCENARIO,
            Self::WorkItemAutonomousContinuation { .. }
            | Self::ProviderRecovery { .. }
            | Self::InternalFollowup { .. } => WORK_ITEM_AUTONOMOUS_CONTINUATION_SCENARIO,
            Self::ExactTaskRejoin { .. } => EXACT_TASK_REJOIN_SCENARIO,
            Self::ExactWaitResume { .. }
            | Self::LifecycleExternalNudge { .. }
            | Self::UnboundProviderRecovery { .. } => EXACT_WAIT_RESUME_SCENARIO,
            Self::ExplicitlyBoundOperatorInput { .. } => EXPLICITLY_BOUND_OPERATOR_INPUT_SCENARIO,
        }
    }

    fn expected_work_item_id(&self) -> Option<&str> {
        match self {
            Self::UnboundTaskResultWaitOrReduce => None,
            Self::WorkItemAutonomousContinuation { work_item_id, .. }
            | Self::ProviderRecovery { work_item_id }
            | Self::InternalFollowup { work_item_id }
            | Self::ExactTaskRejoin { work_item_id, .. }
            | Self::ExplicitlyBoundOperatorInput { work_item_id } => Some(work_item_id),
            Self::ExactWaitResume {
                expected_work_item_id,
                ..
            } => expected_work_item_id.as_deref(),
            Self::LifecycleExternalNudge { .. } | Self::UnboundProviderRecovery { .. } => None,
        }
    }
}

pub fn is_retired_work_item_recheck(message: &MessageEnvelope) -> bool {
    matches!(
        (&message.kind, &message.origin),
        (MessageKind::SystemTick, MessageOrigin::System { subsystem })
            if subsystem == "work_item_recheck"
    )
}

pub fn canonical_activation_candidate(
    message: &MessageEnvelope,
    task: Option<&TaskRecord>,
) -> Result<Option<CanonicalActivationCandidate>> {
    if matches!(
        (&message.kind, &message.origin),
        (MessageKind::SystemTick, MessageOrigin::System { subsystem })
            if subsystem == "work_queue"
    ) {
        let metadata = message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("work_queue"));
        let metadata_work_item_id = metadata
            .and_then(|metadata| metadata.get("work_item_id"))
            .and_then(serde_json::Value::as_str);
        let expected_work_item_revision = metadata
            .and_then(|metadata| metadata.get("work_item_revision"))
            .and_then(serde_json::Value::as_u64)
            .filter(|revision| *revision > 0);
        let expected_work_item_generation = metadata
            .and_then(|metadata| metadata.get("work_item_generation"))
            .and_then(serde_json::Value::as_u64);
        let reason = metadata
            .and_then(|metadata| metadata.get("reason"))
            .and_then(serde_json::Value::as_str);
        return Ok(
            match (
                message.work_item_id.as_deref(),
                metadata_work_item_id,
                expected_work_item_revision,
                expected_work_item_generation,
                reason,
            ) {
                (
                    Some(bound_work_item_id),
                    Some(metadata_work_item_id),
                    Some(expected_work_item_revision),
                    expected_work_item_generation,
                    Some("continue_active" | "queued_available"),
                ) if bound_work_item_id == metadata_work_item_id => Some(
                    CanonicalActivationCandidate::WorkItemAutonomousContinuation {
                        work_item_id: bound_work_item_id.to_string(),
                        expected_work_item_revision,
                        expected_work_item_generation,
                    },
                ),
                _ => None,
            },
        );
    }
    if is_retired_work_item_recheck(message) {
        // Retired ticks may still be queued after an upgrade. Do not give
        // them either WorkItem or lifecycle activation authority.
        return Ok(None);
    }
    if message.kind == MessageKind::InternalFollowup {
        if message_has_provider_recovery_provenance(message) {
            return Ok(Some(match message.work_item_id.clone() {
                Some(work_item_id) => {
                    CanonicalActivationCandidate::ProviderRecovery { work_item_id }
                }
                None => CanonicalActivationCandidate::UnboundProviderRecovery {
                    agent_id: message.agent_id.clone(),
                },
            }));
        }
        return Ok(if let Some(work_item_id) = message.work_item_id.clone() {
            Some(CanonicalActivationCandidate::InternalFollowup { work_item_id })
        } else if runtime_owned_internal_followup(message) {
            Some(CanonicalActivationCandidate::LifecycleExternalNudge {
                agent_id: message.agent_id.clone(),
            })
        } else {
            None
        });
    }
    if message.kind == MessageKind::TaskResult {
        let MessageOrigin::Task { task_id } = &message.origin else {
            bail!("canonical task rejoin requires task message origin");
        };
        if message.task_id.as_deref() != Some(task_id.as_str()) {
            bail!("canonical task rejoin has inconsistent task identity");
        }
        let task = task.ok_or_else(|| anyhow!("canonical task rejoin is missing task record"))?;
        if task.id != *task_id || task.agent_id != message.agent_id {
            bail!("canonical task rejoin requires a same-agent task identity");
        }
        if !matches!(
            task.status,
            TaskStatus::Completed
                | TaskStatus::Failed
                | TaskStatus::Cancelled
                | TaskStatus::Interrupted
        ) {
            return Ok(None);
        }
        if let Some(work_item_id) = task.effective_work_item_id() {
            if message.work_item_id.as_deref() != Some(work_item_id) {
                bail!("canonical task rejoin has inconsistent WorkItem binding");
            }
            return Ok(Some(CanonicalActivationCandidate::ExactTaskRejoin {
                task_id: task_id.clone(),
                work_item_id: work_item_id.to_string(),
            }));
        }
        if task.terminal_reentry() {
            return Ok(Some(CanonicalActivationCandidate::LifecycleExternalNudge {
                agent_id: message.agent_id.clone(),
            }));
        }
        return Ok(Some(
            CanonicalActivationCandidate::UnboundTaskResultWaitOrReduce,
        ));
    }

    if message.kind == MessageKind::OperatorPrompt {
        let operator_ingress =
            trusted_operator_prompt(message) || authenticated_operator_ingress(message);
        if operator_ingress && message.work_item_id.is_some() {
            let work_item_id = message
                .work_item_id
                .clone()
                .ok_or_else(|| anyhow!("explicit operator input requires a WorkItem binding"))?;
            return Ok(Some(
                CanonicalActivationCandidate::ExplicitlyBoundOperatorInput { work_item_id },
            ));
        }
        if operator_ingress {
            return Ok(Some(CanonicalActivationCandidate::ExactWaitResume {
                expected_work_item_id: None,
                correlated_wait: None,
            }));
        }
        return Ok(None);
    }

    if matches!(
        (&message.kind, &message.origin),
        (
            MessageKind::CallbackEvent | MessageKind::WebhookEvent | MessageKind::ChannelEvent,
            _
        ) | (MessageKind::SystemTick, MessageOrigin::System { .. })
    ) {
        if let Some(correlated_wait) = scheduler_wait_correlation(message) {
            return Ok(Some(CanonicalActivationCandidate::ExactWaitResume {
                expected_work_item_id: message.work_item_id.clone(),
                correlated_wait: Some(correlated_wait.to_owned()),
            }));
        }
        return Ok(Some(CanonicalActivationCandidate::LifecycleExternalNudge {
            agent_id: message.agent_id.clone(),
        }));
    }

    if matches!(
        (&message.kind, &message.origin),
        (MessageKind::TimerTick, MessageOrigin::Timer { .. })
    ) {
        return Ok(Some(CanonicalActivationCandidate::ExactWaitResume {
            expected_work_item_id: message.work_item_id.clone(),
            correlated_wait: None,
        }));
    }

    Ok(None)
}

fn trusted_operator_prompt(message: &MessageEnvelope) -> bool {
    message.authority_class == AuthorityClass::OperatorInstruction
        && matches!(message.origin, MessageOrigin::Operator { .. })
}

pub fn runtime_owned_internal_followup(message: &MessageEnvelope) -> bool {
    message.is_runtime_owned_internal_followup()
}

pub fn resolve_canonical_activation_scenario(
    projection: &ActivationFacts<'_>,
    message: &MessageEnvelope,
    candidate: CanonicalActivationCandidate,
) -> Result<Option<CanonicalActivationScenario>> {
    if is_agent_message(message) {
        if let Some(wait) = projection.activation_waits.iter().find(|wait| {
            wait.status == WaitConditionStatus::Triggered
                && wait.trigger_message_id() == Some(message.id.as_str())
                && message_matches_wait_condition(message, wait)
        }) {
            return Ok(Some(CanonicalActivationScenario::ExactWaitResume {
                owner: wait
                    .work_item_id
                    .clone()
                    .map(|work_item_id| SchedulerOwner::WorkItem { work_item_id })
                    .unwrap_or_else(|| SchedulerOwner::AgentLifecycle {
                        agent_id: message.agent_id.clone(),
                    }),
                wait_id: wait.id.clone(),
            }));
        }
    }
    if let CanonicalActivationCandidate::WorkItemAutonomousContinuation {
        work_item_id,
        expected_work_item_revision,
        expected_work_item_generation,
    } = candidate
    {
        return Ok(Some(
            CanonicalActivationScenario::WorkItemAutonomousContinuation {
                work_item_id,
                expected_work_item_revision,
                expected_work_item_generation,
            },
        ));
    }
    if let CanonicalActivationCandidate::ProviderRecovery { work_item_id } = candidate {
        return Ok(Some(CanonicalActivationScenario::ProviderRecovery {
            work_item_id,
        }));
    }
    if let CanonicalActivationCandidate::UnboundProviderRecovery { agent_id } = candidate {
        return Ok(Some(CanonicalActivationScenario::UnboundProviderRecovery {
            agent_id,
        }));
    }
    if let CanonicalActivationCandidate::InternalFollowup { work_item_id } = candidate {
        return Ok(Some(CanonicalActivationScenario::InternalFollowup {
            work_item_id,
        }));
    }
    if let CanonicalActivationCandidate::LifecycleExternalNudge { agent_id } = candidate {
        return Ok(Some(CanonicalActivationScenario::LifecycleExternalNudge {
            agent_id,
        }));
    }

    let mut matching_waits = match &candidate {
        CanonicalActivationCandidate::ExactWaitResume {
            correlated_wait: Some(wait_id),
            ..
        } => projection
            .activation_waits
            .iter()
            .filter(|condition| {
                condition.id == *wait_id
                    && (condition.status == WaitConditionStatus::Active
                        || (condition.status == WaitConditionStatus::Triggered
                            && condition.trigger_message_id() == Some(message.id.as_str())))
                    && condition.work_item_id.as_deref() == candidate.expected_work_item_id()
            })
            .collect(),
        _ => {
            let mut waits = matching_wait_conditions_for_work_item(
                projection,
                message,
                candidate.expected_work_item_id(),
            );
            if message.work_item_id.is_none()
                && matches!(
                    message.kind,
                    MessageKind::OperatorPrompt | MessageKind::TaskResult
                )
            {
                waits.retain(|wait| {
                    wait.work_item_id.is_none()
                        || (message.kind == MessageKind::OperatorPrompt
                            && message.priority != Priority::Interject
                            && wait.kind == WaitConditionKind::Operator)
                });
            }
            waits
        }
    };
    if matching_waits.len() > 1
        && matches!(
            candidate,
            CanonicalActivationCandidate::ExactTaskRejoin { .. }
        )
        && projection.canonical_work_states.is_none()
    {
        // The durable task rejoin fence is authoritative. Before the canonical
        // scheduler partition exists, duplicate legacy wait rows are mirrors
        // and must not make the exact task identity ambiguous.
        matching_waits.clear();
    } else if matching_waits.len() > 1 {
        // One wake consumes exactly one waiter (#3914). An exact task waiter
        // for this result wins, then a WorkItem wait over agent-lifecycle
        // scope, then the earliest registration and stable wait id. Matching
        // several waits is not a reason to quarantine the wake or retire its
        // timer row; the remaining matches keep their own durable state.
        matching_waits.sort_by(|left, right| trigger_wait_order(message, left, right));
    }
    let matching_wait = matching_waits.first().copied();

    // #3124: the exact task wait may be held by a WorkItem other than the
    // task owner (or by agent lifecycle). The dependency wake is a
    // scheduling consequence of the result and routes to the recorded
    // waiter; the task owner keeps its own continuation path.
    if message.kind == MessageKind::TaskResult && matching_wait.is_none() {
        if let MessageOrigin::Task { task_id } = &message.origin {
            if let Some(wait) = triggered_task_wait_for_other_owner(
                projection,
                message,
                task_id,
                candidate.expected_work_item_id(),
            ) {
                return Ok(Some(CanonicalActivationScenario::ExactWaitResume {
                    owner: wait
                        .work_item_id
                        .clone()
                        .map(|work_item_id| SchedulerOwner::WorkItem { work_item_id })
                        .unwrap_or_else(|| SchedulerOwner::AgentLifecycle {
                            agent_id: wait.agent_id.clone(),
                        }),
                    wait_id: wait.id.clone(),
                }));
            }
        }
    }

    if let CanonicalActivationCandidate::ExactTaskRejoin {
        task_id,
        work_item_id,
    } = candidate
    {
        if matching_wait.is_none() {
            match projection
                .canonical_work_states
                .as_ref()
                .and_then(|states| states.get(&work_item_id))
            {
                Some(
                    CanonicalWorkExecutionState::Runnable { .. }
                    | CanonicalWorkExecutionState::Other,
                ) => {}
                Some(CanonicalWorkExecutionState::Waiting { .. }) => {
                    return Ok(None);
                }
                None if projection.canonical_work_states.is_some() => return Ok(None),
                None => {}
            }
        }
        return Ok(Some(CanonicalActivationScenario::ExactTaskRejoin {
            task_id,
            work_item_id,
            wait_id: matching_wait.map(|wait| wait.id.clone()),
        }));
    }

    if let CanonicalActivationCandidate::ExplicitlyBoundOperatorInput { work_item_id } = candidate {
        return Ok(Some(
            CanonicalActivationScenario::ExplicitlyBoundOperatorInput {
                work_item_id,
                wait_id: matching_wait.map(|wait| wait.id.clone()),
            },
        ));
    }

    let Some(wait) = matching_wait else {
        if matches!(
            message.kind,
            MessageKind::OperatorPrompt | MessageKind::TimerTick
        ) {
            return Ok(Some(CanonicalActivationScenario::LifecycleExternalNudge {
                agent_id: message.agent_id.clone(),
            }));
        }
        return Ok(None);
    };
    Ok(Some(CanonicalActivationScenario::ExactWaitResume {
        owner: wait
            .work_item_id
            .clone()
            .map(|work_item_id| SchedulerOwner::WorkItem { work_item_id })
            .unwrap_or_else(|| SchedulerOwner::AgentLifecycle {
                agent_id: wait.agent_id.clone(),
            }),
        wait_id: wait.id.clone(),
    }))
}

pub fn matching_wait_conditions<'a>(
    projection: &ActivationFacts<'a>,
    message: &MessageEnvelope,
) -> Vec<&'a WaitConditionRecord> {
    matching_wait_conditions_for_work_item(projection, message, None)
}

fn matching_wait_conditions_for_work_item<'a>(
    projection: &ActivationFacts<'a>,
    message: &MessageEnvelope,
    expected_work_item_id: Option<&str>,
) -> Vec<&'a WaitConditionRecord> {
    projection
        .activation_waits
        .iter()
        .filter(|condition| {
            expected_work_item_id
                .is_none_or(|work_item_id| condition.work_item_id.as_deref() == Some(work_item_id))
                && (condition.status == WaitConditionStatus::Active
                    || (condition.status == WaitConditionStatus::Triggered
                        && condition.trigger_message_id() == Some(message.id.as_str()))
                    || (message.kind == MessageKind::TaskResult
                        && condition.status == WaitConditionStatus::Resolved
                        && condition.kind == WaitConditionKind::Task
                        && condition.work_item_id == message.work_item_id
                        && condition.trigger_message_id() == Some(message.id.as_str())
                        && resolved_task_wait_is_current(projection, condition)))
                && message_matches_wait_condition(message, condition)
                && (!(message.kind == MessageKind::TaskResult
                    && condition.kind == WaitConditionKind::Task)
                    || resolved_task_wait_is_current(projection, condition))
        })
        .collect()
}

/// Finds the exact task-result wait for `task_id` that is held by an owner
/// other than `expected_work_item_id` and was triggered by this message.
/// A wait that was already atomically Resolved while claiming this result
/// still needs message replay after a restart; a current Resolved wait
/// carries the same routing authority as a Triggered one.
/// The wake layer admits exactly one wait per result message
/// (UNIQUE(agent_id, trigger_message_id)); when several waiters hold the
/// dependency, the deterministic first waiter carries the wake and the rest
/// keep their unsatisfied waits as durable evidence (#3124).
fn triggered_task_wait_for_other_owner<'a>(
    projection: &ActivationFacts<'a>,
    message: &MessageEnvelope,
    task_id: &str,
    expected_work_item_id: Option<&str>,
) -> Option<&'a WaitConditionRecord> {
    let mut matching = projection
        .activation_waits
        .iter()
        .filter(|condition| {
            condition.kind == WaitConditionKind::Task
                && condition.work_item_id.as_deref() != expected_work_item_id
                && ((condition.status == WaitConditionStatus::Triggered
                    && condition.trigger_message_id() == Some(message.id.as_str()))
                    || (condition.status == WaitConditionStatus::Resolved
                        && condition.trigger_message_id() == Some(message.id.as_str())
                        && resolved_task_wait_is_current(projection, condition)))
                && condition.wake_sources.iter().any(|source| {
                    matches!(
                        source,
                        WakeSource::TaskResult { task_id: id } if id == task_id
                    )
                })
        })
        .collect::<Vec<_>>();
    matching.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    matching.into_iter().next()
}

fn resolved_task_wait_is_current(
    projection: &ActivationFacts<'_>,
    condition: &WaitConditionRecord,
) -> bool {
    let Some(states) = &projection.canonical_work_states else {
        return true;
    };
    let Some(work_item_id) = condition.work_item_id.as_deref() else {
        return condition.trigger_message_id().is_some();
    };
    matches!(
        states.get(work_item_id),
        Some(CanonicalWorkExecutionState::Waiting { wait_id }) if wait_id == &condition.id
    )
}

pub fn authenticated_operator_ingress(message: &MessageEnvelope) -> bool {
    message
        .message_seq
        .is_some_and(|message_seq| message_seq > 0)
        && matches!(message.origin, MessageOrigin::Operator { .. })
        && matches!(
            (message.delivery_surface, message.admission_context),
            (
                Some(MessageDeliverySurface::CliPrompt | MessageDeliverySurface::RunOnce),
                Some(AdmissionContext::LocalProcess)
            ) | (
                Some(MessageDeliverySurface::HttpControlPrompt),
                Some(AdmissionContext::ControlAuthenticated)
            ) | (
                Some(MessageDeliverySurface::RemoteOperatorTransport),
                Some(AdmissionContext::OperatorTransportAuthenticated)
            )
        )
}

pub fn is_operator_interjection_message(message: &MessageEnvelope) -> bool {
    matches!(
        (
            &message.kind,
            &message.origin,
            &message.authority_class,
            &message.priority,
        ),
        (
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator { .. },
            AuthorityClass::OperatorInstruction,
            Priority::Interject,
        )
    )
}
