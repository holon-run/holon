//! Durable internal Agent message delivery ledger.

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Transaction};
use std::{collections::BTreeSet, sync::Arc};

use super::task_snapshot as tasks;
use crate::{
    domain::execution_protocol::{
        eligible_work_item_at_generation, ExecutionAttempt, ExecutionAttemptState,
        WorkItemExecutionRecord,
    },
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        resident_input_evidence::InputEvidenceScope,
        resident_task::{CommittedTaskDelta, TaskCaptureRequest, TaskFamily, TaskKey},
    },
    runtime_db::agent_relations::canonical_relations_from_connection,
    runtime_db::AgentMessageDeliveryRepository,
    runtime_error::RuntimeError,
    types::{
        AdmissionContext, AgentCanonicalResolution, AgentIdentityLifecycle, AgentIdentityRecord,
        AgentMessageAdmissionEvidence, AgentMessageDeliveryError, AgentMessageDeliveryOutcome,
        AgentMessageDeliveryReceipt, AgentMessageDeliveryRecord, AgentMessageDeliveryRejectionCode,
        AgentMessageDeliveryState, AgentMessageDerivedGrant, AgentMessagePrincipalKind,
        AgentMessageRoutingContext, AgentPolicyEffect, AgentRegistryStatus, AgentState,
        AgentStatus, MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin,
        TurnRecord,
    },
};

use holon_storage::agent_message_delivery::{
    active_deliveries_for_target_tx, delivery_by_message_id_on, delivery_rowid_on,
    first_accepted_delivery_after_on, replace_delivery_tx,
};
pub(crate) use holon_storage::agent_message_delivery::{
    advance_delivery_state_for_message_tx, charge_chain_budget_tx, delivery_by_id,
    delivery_by_idempotency_scope_tx, delivery_by_message_id_on as delivery_by_message_id_tx,
    exhausted_chain_limit_tx, insert_delivery_tx,
};

mod provider_recovery_routes;
mod remote;
mod replies;
#[cfg(test)]
pub(crate) use replies::prepare_final_brief_reply_tx;
pub(crate) use replies::{
    commit_final_brief_reply_tx, prepare_final_brief_reply_scoped_tx,
    validate_message_wait_terminal_tx, MessageWaitOutcome, MessageWaitReply,
};

mod chains;
pub(crate) use chains::resolve_delivery_chain_tx;

pub(crate) struct ResolvedAgentMessageReplyContext {
    pub activation_id: String,
    pub turn_id: String,
    pub routing_context: AgentMessageRoutingContext,
}

// A projection of canonical admission evidence, never a second routing ledger.
struct ReplyRouteRegistry {
    remote: Vec<AgentMessageDeliveryRecord>,
    inherited_remote_count: usize,
    activation_id: String,
    turn_id: String,
    admitted_input_ids: BTreeSet<String>,
    routes: Vec<AgentMessageRoutingContext>,
    latest_input_routed: bool,
}

#[derive(serde::Deserialize)]
struct ReplyRouteExecutionState {
    status: AgentStatus,
    current_turn_id: Option<String>,
    current_execution_binding: Option<crate::types::WorkItemExecutionBinding>,
}

fn invalid_reply_context_with_hint(reason: &str, hint: impl Into<String>) -> anyhow::Error {
    RuntimeError::policy("agent_reply_context_invalid", reason)
        .with_recovery_hint(hint)
        .into()
}

fn invalid_reply_context(reason: &str) -> anyhow::Error {
    invalid_reply_context_with_hint(
        reason,
        "select a runtime-provided message ID admitted in the current live turn",
    )
}

fn invalid_reply_context_no_execution(reason: &str) -> anyhow::Error {
    invalid_reply_context_with_hint(
        reason,
        "retry only from an active turn with a live canonical execution; no eligible local reply_context_id is available",
    )
}

fn eligible_local_routes_recovery_hint(routes: &[AgentMessageRoutingContext]) -> String {
    if routes.is_empty() {
        "no eligible local reply_context_id in this turn".into()
    } else {
        let ids = routes
            .iter()
            .map(|route| route.message_id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!("eligible local reply_context_id in this turn: {ids}")
    }
}

pub(super) fn foreign_turn_bound_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_id: &str,
) -> Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM turn_records WHERE turn_id = ?1)
             OR EXISTS(SELECT 1 FROM execution_protocol_attempts
                       WHERE agent_id = ?2
                         AND json_extract(payload_json, '$.turn_id') = ?1)",
        params![turn_id, agent_id],
        |row| row.get::<_, bool>(0),
    )
    .map_err(Into::into)
}

fn batch_ingress_admits_reply_source(
    tx: &Transaction<'_>,
    turn: &TurnRecord,
    activation_id: &str,
    message: &MessageEnvelope,
    is_live_batch: bool,
) -> Result<bool> {
    let Some(ingress_turn_id) = message.turn_id.as_deref() else {
        return Ok(true);
    };
    if ingress_turn_id == turn.turn_id {
        return Ok(true);
    }
    // Enqueue assigns an ingress turn ID before execution. A batched follower
    // still needs its real accepted delivery, not just a copied input ID.
    let delivery = delivery_by_message_id_tx(tx, &message.id)?;
    if delivery.is_none_or(|delivery| {
        delivery.target_agent_id != message.agent_id
            || delivery.message_id.as_deref() != Some(message.id.as_str())
            || delivery.outcome != AgentMessageDeliveryOutcome::Accepted
            || (is_live_batch && delivery.accepted_at.is_none())
            || !((delivery.activation_id.is_none() && delivery.turn_id.is_none())
                || (is_live_batch
                    && delivery.activation_id.as_deref() == Some(activation_id)
                    && delivery.turn_id.as_deref() == Some(turn.turn_id.as_str())))
            || delivery.routing_context != message.routing_context
    }) {
        return Ok(false);
    }
    Ok(!foreign_turn_bound_tx(
        tx,
        &message.agent_id,
        ingress_turn_id,
    )?)
}

pub(super) fn idle_batch_admits_reply_source(
    tx: &Transaction<'_>,
    turn: &TurnRecord,
    activation_id: &str,
    anchor_id: &str,
    message: &MessageEnvelope,
    require_recovery_structure: bool,
) -> Result<bool> {
    if !turn.input_message_ids.contains(&message.id) {
        return Ok(false);
    }
    let Some(batch) = turn.idle_input_batch.as_ref() else {
        return Ok(false);
    };
    let structure_ok = if require_recovery_structure {
        batch.activation_id.as_deref() == Some(activation_id)
            && batch.anchor_message_id == anchor_id
            && batch.items.first().map(|item| item.message_id.as_str()) == Some(anchor_id)
    } else {
        batch
            .activation_id
            .as_deref()
            .is_none_or(|batch_activation| batch_activation == activation_id)
            && batch.anchor_message_id == anchor_id
            && batch.items.iter().any(|item| item.message_id == anchor_id)
    };
    if !structure_ok
        || !batch.items.iter().any(|item| {
            item.message_id == message.id && item.source_ref == format!("message:{}", message.id)
        })
    {
        return Ok(false);
    }
    batch_ingress_admits_reply_source(tx, turn, activation_id, message, false)
}

pub(super) fn live_batch_admits_reply_source(
    tx: &Transaction<'_>,
    turn: &TurnRecord,
    activation_id: &str,
    message: &MessageEnvelope,
) -> Result<bool> {
    if !turn.input_message_ids.contains(&message.id) {
        return Ok(false);
    }
    let admitted_in_batch = turn.live_input_batches.iter().any(|batch| {
        batch.activation_id == activation_id
            && batch.items.iter().any(|item| {
                item.message_id == message.id
                    && item.source_ref == format!("message:{}", message.id)
            })
    });
    if !admitted_in_batch {
        return Ok(false);
    }
    batch_ingress_admits_reply_source(tx, turn, activation_id, message, true)
}

fn batch_admits_reply_source(
    tx: &Transaction<'_>,
    turn: &TurnRecord,
    activation_id: &str,
    anchor_id: &str,
    message: &MessageEnvelope,
    require_recovery_structure: bool,
) -> Result<bool> {
    if idle_batch_admits_reply_source(
        tx,
        turn,
        activation_id,
        anchor_id,
        message,
        require_recovery_structure,
    )? {
        return Ok(true);
    }
    live_batch_admits_reply_source(tx, turn, activation_id, message)
}

fn load_reply_routes_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    expected_turn_id: Option<&str>,
) -> Result<Option<ReplyRouteRegistry>> {
    load_reply_routes_internal_tx(tx, agent_id, expected_turn_id, None)
}

fn load_reply_routes_for_settlement_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn: &TurnRecord,
) -> Result<Option<ReplyRouteRegistry>> {
    load_reply_routes_internal_tx(tx, agent_id, Some(&turn.turn_id), Some(turn))
}

fn load_reply_routes_internal_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    expected_turn_id: Option<&str>,
    terminal_turn: Option<&TurnRecord>,
) -> Result<Option<ReplyRouteRegistry>> {
    let payload = tx
        .query_row(
            "SELECT payload_json FROM execution_protocol_attempts
             WHERE agent_id = ?1 AND lifecycle_state = 'open'",
            [agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
    let state = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<ReplyRouteExecutionState>(&payload))
        .transpose()?;
    let Some(state) = state else {
        return Ok(None);
    };
    if state.status == AgentStatus::Stopped {
        return Ok(None);
    }
    let identity = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<AgentIdentityRecord>(&payload))
        .transpose()?;
    if identity
        .as_ref()
        .is_none_or(|identity| identity.status != AgentRegistryStatus::Active)
    {
        return Ok(None);
    }
    let Some(binding) = state.current_execution_binding.as_ref() else {
        return Ok(None);
    };
    let turn_id = binding.turn_id.as_str();
    if attempt.agent_id != agent_id
        || attempt.state != ExecutionAttemptState::Open
        || attempt.terminal_outcome_id.is_some()
        || attempt.terminal_at.is_some()
        || state.current_turn_id.as_deref() != Some(turn_id)
        || binding.activation_id.as_deref() != Some(attempt.attempt_id.as_str())
        || attempt.source_message_id.as_deref() != Some(binding.source_message_id.as_str())
        || !matches!(
            &binding.admission_provenance,
            Some(crate::types::ExecutionAdmissionProvenance::Canonical { activation_id, .. })
                if activation_id == &attempt.attempt_id
        )
        || expected_turn_id.is_some_and(|expected| expected != turn_id)
    {
        return Ok(None);
    }
    let payload = tx
        .query_row(
            "SELECT payload_json FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
            params![agent_id, turn_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let turn: TurnRecord = serde_json::from_str(&payload)?;
    let owner_matches = attempt.binding.matches_agent_partition(agent_id)
        && attempt.turn_owner() == turn.effective_owner();
    if turn.agent_id != agent_id
        || turn.turn_id != turn_id
        || (turn.terminal.is_some() && terminal_turn != Some(&turn))
        || !owner_matches
        || !turn.input_message_ids.contains(&binding.source_message_id)
        || binding
            .owner
            .as_ref()
            .is_some_and(|owner| *owner != turn.effective_owner())
    {
        return Ok(None);
    }
    let fences = crate::runtime_db::transitions::authority_fences_tx(tx, agent_id)?;
    // Ordinary state persistence also advances control_revision; canonical
    // authority validation checks Stopped/identity instead of treating it as revocation.
    if attempt.admitted_fences.host_registry_revision != fences.host_registry_revision {
        return Ok(None);
    }
    if let Some(work_item_id) = attempt.binding.work_item_id() {
        let payload = tx
            .query_row(
                "SELECT payload_json FROM execution_protocol_work_items
                 WHERE agent_id = ?1 AND work_item_id = ?2",
                params![agent_id, work_item_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let work: WorkItemExecutionRecord = serde_json::from_str(&payload)?;
        if !eligible_work_item_at_generation(&work, attempt.admitted_fences.work_item_generation) {
            return Ok(None);
        }
    }
    let replay_source =
        if let (Some(replay), Some(prior_id)) = (&turn.replay, &attempt.recovery_of_attempt_id) {
            let prior = tx
                .query_row(
                    "SELECT payload_json FROM execution_protocol_attempts
                 WHERE agent_id = ?1 AND attempt_id = ?2",
                    params![agent_id, prior_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| serde_json::from_str::<ExecutionAttempt>(&payload))
                .transpose()?;
            if prior.as_ref().is_some_and(|prior| {
                prior.state == ExecutionAttemptState::Interrupted
                    && prior.agent_id == agent_id
                    && prior.source_message_id.as_deref() == Some(replay.source_message_id.as_str())
                    && attempt.source_message_id == prior.source_message_id
                    && prior.binding == attempt.binding
            }) {
                let anchor = tx
                    .query_row(
                        "SELECT payload_json FROM messages WHERE agent_id = ?1 AND message_id = ?2",
                        params![agent_id, binding.source_message_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|payload| serde_json::from_str::<MessageEnvelope>(&payload))
                    .transpose()?;
                tx.query_row(
                    "SELECT payload_json FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
                    params![agent_id, replay.source_turn_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| serde_json::from_str::<TurnRecord>(&payload))
                .transpose()?
                .filter(|source| {
                    source.agent_id == agent_id
                        && source.turn_id == replay.source_turn_id
                        && prior.as_ref().is_some_and(|prior| {
                            match source.idle_input_batch.as_ref() {
                                Some(batch) => {
                                    // Replays retain the anchor's ingress stamp, not the live turn.
                                    // Only the predecessor's admitted snapshot proves attachment.
                                    (prior.turn_id.as_deref() == Some(source.turn_id.as_str())
                                        || prior.turn_id.is_none()
                                        || anchor.as_ref().is_some_and(|anchor| {
                                            anchor.agent_id == agent_id
                                                && anchor.id == binding.source_message_id
                                                && anchor.turn_id == prior.turn_id
                                        }))
                                        && batch.activation_id.as_deref()
                                            == Some(prior.attempt_id.as_str())
                                        && batch.anchor_message_id == binding.source_message_id
                                        && batch.items.first().map(|item| item.message_id.as_str())
                                            == Some(binding.source_message_id.as_str())
                                        && source
                                            .trigger
                                            .as_ref()
                                            .and_then(|trigger| trigger.message_id.as_deref())
                                            == Some(binding.source_message_id.as_str())
                                }
                                None if !source.live_input_batches.is_empty() => {
                                    (prior.turn_id.as_deref() == Some(source.turn_id.as_str())
                                        || prior.turn_id.is_none()
                                        || anchor.as_ref().is_some_and(|anchor| {
                                            anchor.agent_id == agent_id
                                                && anchor.id == binding.source_message_id
                                                && anchor.turn_id == prior.turn_id
                                        }))
                                        && source
                                            .live_input_batches
                                            .iter()
                                            .any(|batch| batch.activation_id == prior.attempt_id)
                                        && source
                                            .trigger
                                            .as_ref()
                                            .and_then(|trigger| trigger.message_id.as_deref())
                                            == Some(binding.source_message_id.as_str())
                                }
                                None => prior.turn_id.as_deref() == Some(source.turn_id.as_str()),
                            }
                        })
                        && source.effective_owner() == turn.effective_owner()
                        && source.terminal.as_ref().is_none_or(|terminal| {
                            terminal.kind == crate::types::TurnTerminalKind::Interrupted
                        })
                        && source
                            .input_message_ids
                            .contains(&binding.source_message_id)
                })
            } else {
                None
            }
        } else {
            None
        };
    let provider_source = provider_recovery_routes::resolve_verified_provider_recovery_tx(
        tx,
        agent_id,
        &turn,
        &attempt,
        &binding.source_message_id,
    )?;
    let mut admitted_input_ids = BTreeSet::new();
    let mut routes = Vec::new();
    let mut remote = Vec::new();
    let mut inherited_remote_count = 0usize;
    let mut latest_input_routed = false;
    for message_id in &turn.input_message_ids {
        let payload = tx
            .query_row(
                "SELECT payload_json FROM messages WHERE agent_id = ?1 AND message_id = ?2",
                params![agent_id, message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| {
                invalid_reply_context("admitted input is missing its durable envelope")
            })?;
        let message: MessageEnvelope = serde_json::from_str(&payload)?;
        if message.id != *message_id || message.agent_id != agent_id {
            continue;
        }
        admitted_input_ids.insert(message_id.clone());
        if holon_domain::message_has_provider_recovery_provenance(&message) {
            continue;
        }
        latest_input_routed = false;
        let in_provider_chain = provider_source
            .as_ref()
            .is_some_and(|source| source.contains_chain_input(message_id));
        // Copied replay/provider evidence uses its predecessor. New live
        // admissions after recovery are proved by the current canonical attachment.
        let unrecovered_turn = turn.replay.is_none() && attempt.recovery_of_attempt_id.is_none();
        let new_live_on_recovered_turn = !unrecovered_turn
            && (replay_source.is_some() || provider_source.is_some())
            && replay_source
                .as_ref()
                .is_none_or(|source| !source.input_message_ids.contains(message_id))
            && turn.live_input_batches.iter().any(|batch| {
                batch.activation_id == attempt.attempt_id
                    && batch
                        .items
                        .iter()
                        .any(|item| &item.message_id == message_id)
            });
        let batch_source = !in_provider_chain
            && ((unrecovered_turn
                && batch_admits_reply_source(
                    tx,
                    &turn,
                    &attempt.attempt_id,
                    &binding.source_message_id,
                    &message,
                    false,
                )?)
                || (new_live_on_recovered_turn
                    && live_batch_admits_reply_source(tx, &turn, &attempt.attempt_id, &message)?)
                || match replay_source.as_ref() {
                    Some(source) => batch_admits_reply_source(
                        tx,
                        source,
                        attempt
                            .recovery_of_attempt_id
                            .as_deref()
                            .unwrap_or_default(),
                        &binding.source_message_id,
                        &message,
                        true,
                    )?,
                    None => false,
                });
        // Batched followers retain their ingress turn assignment. The existing
        // atomic queue claim + TurnRecord attachment proves admission instead.
        let attached_batch_source = batch_source
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM queue_entries
                 WHERE agent_id = ?1 AND message_id = ?2 AND status = 'interjected')",
                params![agent_id, message_id],
                |row| row.get::<_, bool>(0),
            )?;
        // Canonical anchor admission does not require an ingress turn stamp.
        let canonical_anchor_source = !in_provider_chain
            && message.id == binding.source_message_id
            && message.turn_id == attempt.turn_id
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM queue_entries
                 WHERE agent_id = ?1 AND message_id = ?2 AND status = 'dequeued')",
                params![agent_id, message_id],
                |row| row.get::<_, bool>(0),
            )?;
        let direct_turn_stamped = !in_provider_chain
            && turn.replay.is_none()
            && attempt.recovery_of_attempt_id.is_none()
            && message.turn_id.as_deref() == Some(turn_id);
        let non_provider_admitted = direct_turn_stamped
            || canonical_anchor_source
            || attached_batch_source
            || (!in_provider_chain
                && replay_source.as_ref().is_some_and(|source| {
                    source.agent_id == agent_id
                        && message.turn_id.as_deref() == Some(source.turn_id.as_str())
                        && source.input_message_ids.contains(message_id)
                }));
        if !(non_provider_admitted || in_provider_chain)
            || message.kind != MessageKind::InternalFollowup
            || message.admission_context != Some(AdmissionContext::RuntimeOwned)
            || message.delivery_surface != Some(MessageDeliverySurface::RuntimeSystem)
            || !matches!(
                message.origin,
                MessageOrigin::System { .. } | MessageOrigin::Task { .. }
            )
        {
            continue;
        }
        let Some(delivery) = delivery_by_message_id_tx(tx, &message.id)? else {
            continue;
        };
        if non_provider_admitted {
            if remote::authenticates_invocation(&delivery, &message) {
                remote.push(delivery);
                continue;
            }
            if !delivery.authenticates_agent_message(&message) {
                continue;
            }
        } else {
            let source = provider_source
                .as_ref()
                .expect("in_provider_chain implies provider_source");
            if source.admits_remote_invocation_ambiguity_tx(tx, agent_id, &message, &delivery)? {
                inherited_remote_count += 1;
                continue;
            }
            if !source.admits_local_reply_source_tx(tx, agent_id, &message, &delivery)? {
                continue;
            }
        }
        if let Some(route) = message.routing_context {
            if route.message_id == message.id
                && route.recipient_agent_id == agent_id
                && route.sender_agent_id.is_some()
            {
                latest_input_routed = true;
                if !routes.iter().any(|existing: &AgentMessageRoutingContext| {
                    existing.message_id == route.message_id
                }) {
                    routes.push(route);
                }
            }
        }
    }
    Ok(Some(ReplyRouteRegistry {
        remote,
        inherited_remote_count,
        activation_id: attempt.attempt_id,
        turn_id: turn_id.to_string(),
        admitted_input_ids,
        routes,
        latest_input_routed,
    }))
}

fn select_reply_route(
    registry: Option<ReplyRouteRegistry>,
    selector: Option<&str>,
    target_agent_id: &str,
    forward: bool,
) -> Result<Option<ResolvedAgentMessageReplyContext>> {
    let Some(registry) = registry else {
        return if selector.is_some() || forward {
            Err(invalid_reply_context_no_execution(
                "no live canonical execution is available for agent-message reply routing",
            ))
        } else {
            Ok(None)
        };
    };
    let selected = if let Some(selector) = selector {
        Some(
            registry
                .routes
                .iter()
                .find(|route| route.message_id == selector)
                .ok_or_else(|| {
                    let reason = if registry.admitted_input_ids.contains(selector) {
                        "selected input is present in the current turn but has no eligible local agent-message reply route"
                    } else {
                        "reply_context_id is not in the current turn's admitted inputs"
                    };
                    invalid_reply_context_with_hint(
                        reason,
                        eligible_local_routes_recovery_hint(&registry.routes),
                    )
                })?,
        )
    } else if registry.routes.len() + registry.remote.len() + registry.inherited_remote_count > 1
        && !registry.routes.is_empty()
        && (forward
            || registry.routes.iter().any(|route| {
                route.sender_agent_id.as_deref() == Some(target_agent_id)
                    || route.reply_to_agent_id.as_deref() == Some(target_agent_id)
            }))
    {
        let ids = registry
            .routes
            .iter()
            .map(|route| route.message_id.as_str())
            .collect::<Vec<_>>();
        return Err(RuntimeError::policy(
            "agent_reply_context_ambiguous",
            format!(
                "multiple admitted routes; set reply_context_id to one of: {}",
                ids.join(", ")
            ),
        )
        .with_recovery_hint(
            "choose the runtime-provided message ID of the request being answered or forwarded",
        )
        .into());
    } else {
        registry
            .routes
            .first()
            .filter(|_| registry.routes.len() == 1 && registry.latest_input_routed)
    };
    let selected = selected.filter(|route| {
        selector.is_some()
            || forward
            || route.sender_agent_id.as_deref() == Some(target_agent_id)
            || route.reply_to_agent_id.as_deref() == Some(target_agent_id)
    });
    if forward && selected.is_none() {
        return Err(invalid_reply_context_with_hint(
            "forward requires a unique or explicit admitted source",
            eligible_local_routes_recovery_hint(&registry.routes),
        ));
    }
    Ok(selected.map(|route| ResolvedAgentMessageReplyContext {
        activation_id: registry.activation_id.clone(),
        turn_id: registry.turn_id.clone(),
        routing_context: route.clone(),
    }))
}

pub(crate) enum AgentMessageDeliveryAdmissionDecision {
    Queue {
        record: AgentMessageDeliveryRecord,
        replace_existing: bool,
    },
    Complete {
        record: AgentMessageDeliveryRecord,
        insert: bool,
        replay: bool,
    },
}

impl AgentMessageDeliveryAdmissionDecision {
    pub(crate) fn receipt(&self) -> AgentMessageDeliveryReceipt {
        match self {
            Self::Queue { record, .. } => record.receipt(false),
            Self::Complete { record, replay, .. } => record.receipt(*replay),
        }
    }
}

impl AgentMessageDeliveryRepository<'_> {
    pub(crate) fn resolve_reply_context(
        &self,
        agent_id: &str,
        expected_turn_id: Option<&str>,
        selector: Option<&str>,
        target_agent_id: &str,
        forward: bool,
    ) -> Result<Option<ResolvedAgentMessageReplyContext>> {
        self.db.transaction(|tx| {
            select_reply_route(
                load_reply_routes_tx(tx, agent_id, expected_turn_id)?,
                selector,
                target_agent_id,
                forward,
            )
        })
    }

    pub(crate) fn rowid(&self, delivery_id: &str) -> Result<Option<i64>> {
        self.db.with_read(|connection| {
            delivery_rowid_on(connection, delivery_id)
                .optional()
                .context("reading agent message delivery rowid")
        })
    }

    pub(crate) fn first_accepted_from_sender_after(
        &self,
        target_agent_id: &str,
        sender_agent_id: &str,
        after_rowid: i64,
    ) -> Result<Option<AgentMessageDeliveryRecord>> {
        self.db.with_read(|connection| {
            first_accepted_delivery_after_on(connection, target_agent_id, after_rowid, |record| {
                record.caller.caller_agent_id.as_deref() == Some(sender_agent_id)
            })
        })
    }

    pub fn latest(&self, delivery_id: &str) -> Result<Option<AgentMessageDeliveryRecord>> {
        self.db
            .with_read(|connection| delivery_by_id(connection, delivery_id))
    }

    pub fn latest_for_message(
        &self,
        message_id: &str,
    ) -> Result<Option<AgentMessageDeliveryRecord>> {
        self.db
            .with_read(|connection| delivery_by_message_id_on(connection, message_id))
    }

    pub(crate) async fn latest_for_message_async(
        &self,
        message_id: &str,
    ) -> Result<Option<AgentMessageDeliveryRecord>> {
        let message_id = message_id.to_owned();
        self.db
            .with_read_async(move |connection| delivery_by_message_id_on(connection, &message_id))
            .await
    }

    pub(crate) fn latest_for_message_preparation(
        &self,
        message_id: &str,
    ) -> Result<Option<AgentMessageDeliveryRecord>> {
        self.db
            .read_for_preparation(|tx| delivery_by_message_id_on(tx, message_id))
    }

    pub fn receipt(&self, delivery_id: &str) -> Result<Option<AgentMessageDeliveryReceipt>> {
        Ok(self
            .latest(delivery_id)?
            .map(|record| record.receipt(false)))
    }

    pub(crate) fn admit_without_queue(
        &self,
        candidate: &AgentMessageDeliveryRecord,
    ) -> Result<AgentMessageDeliveryReceipt> {
        self.db.transaction(|tx| {
            let decision = prepare_delivery_admission_tx(tx, candidate)?;
            match &decision {
                AgentMessageDeliveryAdmissionDecision::Complete { .. } => {
                    persist_completed_admission_tx(tx, &decision)?;
                    Ok(decision.receipt())
                }
                AgentMessageDeliveryAdmissionDecision::Queue { .. } => {
                    anyhow::bail!("active delivery admission requires a target queue transaction")
                }
            }
        })
    }
}

pub(crate) fn prepare_delivery_admission_tx(
    tx: &Transaction<'_>,
    candidate: &AgentMessageDeliveryRecord,
) -> Result<AgentMessageDeliveryAdmissionDecision> {
    // Check before idempotency replay, in the same transaction as queue admission.
    if let Some(expected_incarnation) = candidate.expected_incarnation {
        let identity = tx
            .query_row(
                "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                [&candidate.target_agent_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<AgentIdentityRecord>(&payload))
            .transpose()?;
        let actual_incarnation = identity.map(|identity| identity.incarnation);
        if actual_incarnation != Some(expected_incarnation) {
            return Err(AgentMessageDeliveryError::StaleIncarnation {
                expected_incarnation,
                actual_incarnation,
            }
            .into());
        }
    }
    if let Some(activation_id) = candidate.caller.routing_activation_id.as_deref() {
        let caller_id = candidate.caller.caller_agent_id.as_deref().ok_or_else(|| {
            invalid_reply_context_no_execution("selected route has no runtime caller")
        })?;
        let turn_id = candidate.caller.current_turn_id.as_deref().ok_or_else(|| {
            invalid_reply_context_no_execution("selected route has no runtime turn")
        })?;
        let registry = load_reply_routes_tx(tx, caller_id, Some(turn_id))?.ok_or_else(|| {
            invalid_reply_context_no_execution("selected route execution is no longer live")
        })?;
        if registry.activation_id != activation_id {
            return Err(invalid_reply_context_no_execution(
                "selected route activation or source changed before delivery",
            ));
        }
        if !registry
            .routes
            .iter()
            .any(|route| candidate.caller.inherited_routing_context.as_ref() == Some(route))
        {
            return Err(invalid_reply_context_with_hint(
                "selected route activation or source changed before delivery",
                eligible_local_routes_recovery_hint(&registry.routes),
            ));
        }
    }
    let existing = delivery_by_idempotency_scope_tx(
        tx,
        &candidate.idempotency_scope,
        &candidate.idempotency_key_digest,
    )?;
    if let Some(existing) = existing.as_ref() {
        if existing.request_digest != candidate.request_digest {
            return Err(AgentMessageDeliveryError::IdempotencyConflict {
                idempotency_scope: candidate.idempotency_scope.clone(),
                idempotency_key_digest: candidate.idempotency_key_digest.clone(),
            }
            .into());
        }
        if existing.outcome == AgentMessageDeliveryOutcome::Accepted || !existing.retryable {
            return Ok(AgentMessageDeliveryAdmissionDecision::Complete {
                record: existing.clone(),
                insert: false,
                replay: true,
            });
        }
    }

    let identity = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&candidate.target_agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| {
            serde_json::from_str::<AgentIdentityRecord>(&payload)
                .context("decoding delivery target identity")
        })
        .transpose()?;
    let state = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [&candidate.target_agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| {
            serde_json::from_str::<AgentState>(&payload)
                .context("decoding delivery target agent state")
        })
        .transpose()?;
    let relations = canonical_relations_from_connection(tx, &candidate.target_agent_id)?;
    let policy = relations
        .as_ref()
        .and_then(|projection| projection.message_policy.as_ref());
    let principal_id = match candidate.caller.principal_kind {
        crate::types::AgentMessagePrincipalKind::SupervisingParent
        | crate::types::AgentMessagePrincipalKind::PeerAgent => candidate
            .caller
            .caller_agent_id
            .as_deref()
            .unwrap_or(&candidate.caller.caller_principal),
        crate::types::AgentMessagePrincipalKind::Operator
        | crate::types::AgentMessagePrincipalKind::ExternalIngress
        | crate::types::AgentMessagePrincipalKind::RuntimeCapability => {
            &candidate.caller.caller_principal
        }
    };
    let active_supervision_matches = candidate.caller.principal_kind
        != AgentMessagePrincipalKind::SupervisingParent
        || relations.as_ref().is_some_and(|relations| {
            relations.supervision.as_ref().is_some_and(|supervision| {
                supervision.supervisor_agent_id == principal_id
                    && matches!(
                        supervision.state,
                        crate::types::AgentSupervisionState::Active
                            | crate::types::AgentSupervisionState::CleanupRequired
                    )
            })
        });
    let matched_rule = policy.and_then(|policy| {
        policy.rules.iter().enumerate().find(|(_, rule)| {
            rule.principal_kind == candidate.caller.principal_kind
                && (rule.effect == AgentPolicyEffect::Deny || active_supervision_matches)
                && rule
                    .principal_id
                    .as_deref()
                    .is_none_or(|expected| expected == principal_id)
                && rule
                    .route
                    .as_deref()
                    .is_none_or(|expected| expected == candidate.caller.route)
        })
    });
    // A rejected supervision follow-up never falls back to a local peer route.
    let derived_grant = if matched_rule.is_none()
        && identity
            .as_ref()
            .is_some_and(|identity| identity.status == AgentRegistryStatus::Active)
        && relations
            .as_ref()
            .is_some_and(|r| r.resolution == AgentCanonicalResolution::Resolved)
        && candidate.caller.principal_kind == AgentMessagePrincipalKind::PeerAgent
        && candidate.caller.caller_agent_id.is_some()
        && candidate.caller.admission_context == AdmissionContext::RuntimeOwned
    {
        match candidate.caller.route.as_str() {
            "agent_message" => Some(AgentMessageDerivedGrant::LocalPeerMessage),
            "agent_invocation" => Some(AgentMessageDerivedGrant::LocalPeerInvocation),
            _ => None,
        }
    } else {
        None
    };
    let allowed = matched_rule.map_or_else(
        || {
            derived_grant.is_some()
                || policy.is_some_and(|policy| policy.default_effect == AgentPolicyEffect::Allow)
        },
        |(_, rule)| rule.effect == AgentPolicyEffect::Allow,
    );
    let evidence = AgentMessageAdmissionEvidence {
        identity_revision: identity.as_ref().map(|identity| identity.revision),
        identity_status: identity.as_ref().map(|identity| match identity.status {
            AgentRegistryStatus::Active => AgentIdentityLifecycle::Active,
            AgentRegistryStatus::Deleting => AgentIdentityLifecycle::Deleting,
            AgentRegistryStatus::Deleted => AgentIdentityLifecycle::Deleted,
        }),
        runtime_status: state
            .as_ref()
            .map(|state| holon_storage::codec::enum_string(&state.status))
            .transpose()?,
        message_policy_revision: policy.map(|policy| policy.revision),
        principal_kind: candidate.caller.principal_kind,
        principal_id: Some(principal_id.to_string()),
        route: candidate.caller.route.clone(),
        matched_rule_index: matched_rule.map(|(index, _)| index),
        derived_grant,
    };
    let rejection = match identity.as_ref().map(|identity| identity.status) {
        None => Some((
            AgentMessageDeliveryRejectionCode::TargetNotFound,
            "target agent identity was not found",
        )),
        Some(AgentRegistryStatus::Deleting) => Some((
            AgentMessageDeliveryRejectionCode::AgentDeleting,
            "target agent is deletion-fenced",
        )),
        Some(AgentRegistryStatus::Deleted) => Some((
            AgentMessageDeliveryRejectionCode::AgentDeleted,
            "target agent is deleted",
        )),
        Some(AgentRegistryStatus::Active)
            if state
                .as_ref()
                .is_some_and(|state| state.status == AgentStatus::Stopped) =>
        {
            Some((
                AgentMessageDeliveryRejectionCode::AgentStopped,
                "target agent is stopped",
            ))
        }
        Some(AgentRegistryStatus::Active) if !allowed => Some((
            AgentMessageDeliveryRejectionCode::MessageNotAuthorized,
            "caller is not authorized by the target message policy",
        )),
        Some(AgentRegistryStatus::Active) => None,
    };
    let now = Utc::now();
    let replace_existing = existing.is_some();
    let mut record = existing.unwrap_or_else(|| candidate.clone());
    record.admission_evidence = evidence;
    record.updated_at = now;
    record.state_version = record
        .state_version
        .saturating_add(u64::from(replace_existing));
    if let Some((code, diagnostic)) = rejection {
        record.message_id = None;
        record.outcome = AgentMessageDeliveryOutcome::Rejected;
        record.state = AgentMessageDeliveryState::Rejected;
        record.rejection_code = Some(code);
        record.retryable = code.retryable();
        record.diagnostic = Some(AgentMessageDeliveryRecord::bounded_diagnostic(diagnostic));
        record.accepted_at = None;
        record.terminal_at = Some(now);
        return Ok(AgentMessageDeliveryAdmissionDecision::Complete {
            record,
            insert: !replace_existing,
            replay: replace_existing,
        });
    }

    record.message_id.clone_from(&candidate.message_id);
    record.correlation_id.clone_from(&candidate.correlation_id);
    record.causation_id.clone_from(&candidate.causation_id);
    record.message_chain_id = Some(resolve_delivery_chain_tx(tx, candidate)?);
    record.outcome = AgentMessageDeliveryOutcome::Accepted;
    record.state = AgentMessageDeliveryState::Queued;
    record.rejection_code = None;
    record.retryable = false;
    record.diagnostic = None;
    record.accepted_at = Some(now);
    record.terminal_at = None;
    Ok(AgentMessageDeliveryAdmissionDecision::Queue {
        record,
        replace_existing,
    })
}

pub(crate) fn persist_completed_admission_tx(
    tx: &Transaction<'_>,
    decision: &AgentMessageDeliveryAdmissionDecision,
) -> Result<()> {
    let AgentMessageDeliveryAdmissionDecision::Complete { record, insert, .. } = decision else {
        return Ok(());
    };
    if *insert {
        insert_delivery_tx(tx, record)
    } else {
        replace_delivery_tx(tx, record)
    }
}

pub(in crate::runtime_db) fn persist_queued_admission_tx(
    tx: &Transaction<'_>,
    decision: &AgentMessageDeliveryAdmissionDecision,
    binding: Option<&PreparedMessageWaitTaskWrite>,
) -> Result<()> {
    let AgentMessageDeliveryAdmissionDecision::Queue {
        record,
        replace_existing,
    } = decision
    else {
        return Ok(());
    };
    if *replace_existing {
        replace_delivery_tx(tx, record)?;
    } else {
        insert_delivery_tx(tx, record)?;
    }
    bind_message_wait_tx(tx, record, binding)
}

/// Record the durable rejection of an admission whose chain has no allowance.
///
/// Nothing is queued, no reply wait is touched and no wake follows; the same
/// request replays this rejection instead of consuming another attempt.
pub(in crate::runtime_db) fn record_chain_budget_rejection_tx(
    tx: &Transaction<'_>,
    queued: &AgentMessageDeliveryRecord,
    replace_existing: bool,
    chain_id: &str,
    max_deliveries: i64,
) -> Result<AgentMessageDeliveryReceipt> {
    let now = Utc::now();
    let mut record = queued.clone();
    record.message_id = None;
    record.outcome = AgentMessageDeliveryOutcome::Rejected;
    record.state = AgentMessageDeliveryState::Rejected;
    record.rejection_code = Some(AgentMessageDeliveryRejectionCode::MessageChainBudgetExhausted);
    record.retryable = false;
    record.message_chain_id = Some(chain_id.to_owned());
    record.diagnostic = Some(AgentMessageDeliveryRecord::bounded_diagnostic(&format!(
        "message chain {chain_id} exhausted at {max_deliveries} accepted deliveries"
    )));
    record.accepted_at = None;
    record.terminal_at = Some(now);
    record.updated_at = now;
    record.state_version = record.state_version.saturating_add(1);
    if replace_existing {
        replace_delivery_tx(tx, &record)?;
    } else {
        insert_delivery_tx(tx, &record)?;
    }
    Ok(record.receipt(false))
}

pub(in crate::runtime_db) struct MessageWaitTaskWriteBudget<'a> {
    pub owner_scope: Option<InputEvidenceScope>,
    pub request: &'a tasks::TaskDomainLoadRequest,
    pub ledger: &'a InputEvidenceBudgetLedger,
    pub memory: Option<&'a mut super::dispatch_memory::DispatchMemoryTransactionBudget>,
}

pub(in crate::runtime_db) struct PreparedMessageWaitTaskWrite {
    proof: tasks::TaskWriteProof,
    keys: BTreeSet<TaskKey>,
    request: tasks::TaskDomainLoadRequest,
}

fn message_wait_task_tx<'a>(
    tx: &Transaction<'_>,
    delivery: &'a AgentMessageDeliveryRecord,
) -> Result<Option<(&'a str, &'a str)>> {
    let (Some(task_id), Some(owner)) = (
        delivery.caller.current_task_id.as_deref(),
        delivery.caller.caller_agent_id.as_deref(),
    ) else {
        return Ok(None);
    };
    if !matches!(&delivery.caller.origin, MessageOrigin::Task { task_id: origin } if origin == task_id)
    {
        return Ok(None);
    }
    let kind = tx
        .query_row(
            "SELECT kind, json_extract(payload_json, '$.kind') FROM tasks
             WHERE task_id = ?1 AND owner_agent_id = ?2",
            params![task_id, owner],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((normalized, payload)) = kind else {
        return Ok(None);
    };
    anyhow::ensure!(
        normalized == payload,
        "message wait Task kind projection differs"
    );
    Ok((normalized == "agent_message_wait").then_some((task_id, owner)))
}

/// The caller's Task belongs to its own scope, not the target queue's scope.
pub(in crate::runtime_db) fn prepare_message_wait_task_write_tx(
    tx: &Transaction<'_>,
    decision: Option<&AgentMessageDeliveryAdmissionDecision>,
    budget: Option<&mut MessageWaitTaskWriteBudget<'_>>,
) -> Result<Option<PreparedMessageWaitTaskWrite>> {
    let Some(AgentMessageDeliveryAdmissionDecision::Queue { record, .. }) = decision else {
        return Ok(None);
    };
    let Some((task_id, owner)) = message_wait_task_tx(tx, record)? else {
        return Ok(None);
    };
    let budget = budget.context("message wait binding requires the original Task writer budget")?;
    let scope = budget
        .owner_scope
        .as_ref()
        .context("message wait binding requires its original reserved owner scope")?
        .clone();
    super::input_evidence_writes::validate_input_evidence_scope_tx(tx, &scope, owner)?;
    let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, task_id)]);
    let mut capture = TaskCaptureRequest::current();
    capture.required_keys = keys.clone();
    let request = tasks::TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture,
        byte_limit: budget.request.byte_limit,
        record_limit: budget.request.record_limit,
    };
    let proof = tasks::prepare_task_write_tx(tx, &scope, &keys)?;
    let task = proof.task_before(task_id)?;
    anyhow::ensure!(
        task.kind == crate::types::TaskKind::AgentMessageWait
            && super::repositories::is_active_task_status(&task.status),
        "message wait is no longer active"
    );
    tasks::preflight_task_write_snapshot_with_budget_tx(tx, &proof, &request, budget.ledger)?
        .require_current()?;
    Ok(Some(PreparedMessageWaitTaskWrite {
        proof,
        keys,
        request,
    }))
}

impl PreparedMessageWaitTaskWrite {
    pub(in crate::runtime_db) fn task_write_keys(&self) -> &BTreeSet<TaskKey> {
        &self.keys
    }

    pub(in crate::runtime_db) fn finish(
        self,
        tx: &Transaction<'_>,
        budget: &mut MessageWaitTaskWriteBudget<'_>,
    ) -> Result<CommittedTaskDelta> {
        let scope = self.proof.scope();
        let state = super::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
            .scope_facts()?
            .state
            .context("message wait finalizer requires actual final State")?;
        let facts = tasks::register_task_writes_with_budget_tx(
            tx,
            &self.proof,
            &self.keys,
            &state,
            &self.request,
            budget.ledger,
        )?;
        Ok(facts.delta)
    }
}

/// Acceptance must not outlive the parent-owned generation/cursor binding.
/// The target may be purged before this parent's monitor is started or recovered.
fn bind_message_wait_tx(
    tx: &Transaction<'_>,
    delivery: &AgentMessageDeliveryRecord,
    binding: Option<&PreparedMessageWaitTaskWrite>,
) -> Result<()> {
    use crate::types::{TaskRecoverySpec, TaskTargetKind, TaskTargetRef};
    let Some((task_id, owner)) = message_wait_task_tx(tx, delivery)? else {
        anyhow::ensure!(binding.is_none(), "prepared message wait Task disappeared");
        return Ok(());
    };
    let binding = binding.context("message wait binding omitted original Task proof")?;
    anyhow::ensure!(
        binding.proof.scope().agent_id == owner,
        "message wait Task proof owner differs"
    );
    binding.proof.validate_task_before_tx(tx, task_id)?;
    let mut task = binding.proof.task_before(task_id)?.clone();
    let identity: String = tx.query_row(
        "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
        [&delivery.target_agent_id],
        |row| row.get(0),
    )?;
    let identity: AgentIdentityRecord = serde_json::from_str(&identity)?;
    let cursor = delivery_rowid_on(tx, &delivery.delivery_id)?;
    let detail = task.detail.get_or_insert_with(|| serde_json::json!({}));
    let detail = detail
        .as_object_mut()
        .context("invalid message wait detail")?;
    detail.insert(
        "target_agent_id".into(),
        serde_json::json!(delivery.target_agent_id),
    );
    detail.insert(
        "target".into(),
        serde_json::to_value(TaskTargetRef {
            kind: TaskTargetKind::AgentMessageWait,
            agent_id: delivery.target_agent_id.clone(),
            incarnation: Some(identity.incarnation),
        })?,
    );
    detail.insert(
        "request_delivery_id".into(),
        serde_json::json!(delivery.delivery_id),
    );
    detail.insert(
        "message_wait_after_delivery_rowid".into(),
        serde_json::json!(cursor),
    );
    if let Some(TaskRecoverySpec::AgentMessageWait {
        delivery_id,
        after_delivery_rowid,
        ..
    }) = task.recovery.as_mut()
    {
        *delivery_id = Some(delivery.delivery_id.clone());
        *after_delivery_rowid = Some(cursor);
    }
    task.updated_at = std::cmp::max(task.updated_at, delivery.updated_at);
    super::repositories::upsert_task_tx(tx, &task)?;
    Ok(())
}

pub(crate) fn bind_delivery_execution_for_message_tx(
    tx: &Transaction<'_>,
    message_id: &str,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
) -> Result<bool> {
    let Some(mut record) = delivery_by_message_id_tx(tx, message_id)? else {
        return Ok(false);
    };
    if !matches!(
        record.state,
        AgentMessageDeliveryState::Queued | AgentMessageDeliveryState::Dispatched
    ) {
        return Ok(false);
    }
    anyhow::ensure!(
        attempt.source_message_id.as_deref() == Some(message_id),
        "delivery execution attempt does not reference its message"
    );
    if let Some(existing) = record.activation_id.as_deref() {
        anyhow::ensure!(
            existing == attempt.attempt_id
                || attempt.recovery_of_attempt_id.as_deref() == Some(existing),
            "delivery execution attempt conflicts with its canonical activation"
        );
    }
    if let (Some(existing), Some(turn_id)) = (record.turn_id.as_deref(), attempt.turn_id.as_deref())
    {
        anyhow::ensure!(
            existing == turn_id || attempt.recovery_of_attempt_id.is_some(),
            "delivery execution turn conflicts with its canonical activation"
        );
    }

    let changed = record.activation_id.as_deref() != Some(attempt.attempt_id.as_str())
        || record.turn_id != attempt.turn_id;
    if !changed {
        return Ok(false);
    }
    record.activation_id = Some(attempt.attempt_id.clone());
    record.turn_id.clone_from(&attempt.turn_id);
    record.updated_at = Utc::now();
    replace_delivery_tx(tx, &record)?;
    Ok(true)
}

pub(crate) fn cancel_active_deliveries_for_target_tx(
    tx: &Transaction<'_>,
    target_agent_id: &str,
) -> Result<usize> {
    let records = active_deliveries_for_target_tx(tx, target_agent_id)?;

    let mut cancelled = 0;
    for record in records {
        cancelled += usize::from(advance_delivery_state_for_message_tx(
            tx,
            record
                .message_id
                .as_deref()
                .context("accepted delivery is missing its message id")?,
            AgentMessageDeliveryState::CancelledByDeletion,
            Some("target agent entered the deletion fence"),
        )?);
    }
    Ok(cancelled)
}

#[cfg(any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b"))]
#[cfg(test)]
mod tests;
