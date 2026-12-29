use anyhow::{bail, Result};
use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
#[cfg(test)]
use tokio::sync::Notify;

use super::RuntimeHandle;
use crate::types::{
    AgentMessageAdmissionEvidence, AgentMessageCallerContext, AgentMessageDeliveryOutcome,
    AgentMessageDeliveryReceipt, AgentMessageDeliveryRecord, AgentMessageDeliveryState,
    AgentMessageRoutingContext, AgentMessageSendRequest, MessageBody, MessageEnvelope, MessageKind,
    Priority,
};

const DELIVERY_IDEMPOTENCY_NAMESPACE: &str = "agent_message_delivery";

#[cfg(test)]
static DELIVERY_CHECKPOINT_ENABLED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static DELIVERY_AT_CHECKPOINT: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static DELIVERY_CHECKPOINT_AGENT_ID: Mutex<Option<String>> = Mutex::new(None);
#[cfg(test)]
static DELIVERY_REACHED_CHECKPOINT: Notify = Notify::const_new();
#[cfg(test)]
static DELIVERY_ALLOW_CONTINUE: Notify = Notify::const_new();

/// One attachment materialized under `<agent_home>/media/inbox/` when an
/// operator control prompt is admitted.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MaterializedPromptAttachment {
    /// `"image"` or `"file"`.
    pub kind: String,
    /// Relative path under `agent_home` (e.g. `media/inbox/<file>`).
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Extract structured `materialized_attachments` from message metadata,
/// skipping malformed entries rather than failing turn execution.
pub(crate) fn extract_materialized_attachments(
    metadata: Option<&serde_json::Value>,
) -> Vec<MaterializedPromptAttachment> {
    metadata
        .and_then(|value| value.get("materialized_attachments"))
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

pub struct AgentMessageDeliveryService<'a> {
    runtime: &'a RuntimeHandle,
}

pub struct PreparedAgentMessageDelivery {
    pub(crate) message: MessageEnvelope,
    pub(crate) record: AgentMessageDeliveryRecord,
}

impl PreparedAgentMessageDelivery {
    pub fn message(&self) -> &MessageEnvelope {
        &self.message
    }

    pub fn delivery_id(&self) -> &str {
        &self.record.delivery_id
    }
}

impl RuntimeHandle {
    pub fn agent_message_delivery_service(&self) -> AgentMessageDeliveryService<'_> {
        AgentMessageDeliveryService { runtime: self }
    }
}

impl AgentMessageDeliveryService<'_> {
    pub async fn deliver(
        &self,
        prepared: &PreparedAgentMessageDelivery,
    ) -> Result<AgentMessageDeliveryReceipt> {
        let receipt = self
            .runtime
            .enqueue_delivery(prepared.message.clone(), &prepared.record)
            .await?;
        #[cfg(test)]
        wait_at_delivery_checkpoint(&prepared.record.target_agent_id).await;
        Ok(receipt)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_operator_control_prompt(
        request: AgentMessageSendRequest,
        caller: AgentMessageCallerContext,
        expected_incarnation: Option<u64>,
        text: String,
        work_item_id: Option<String>,
        client_request_id: Option<String>,
        caption_utf8_bytes: usize,
        materialized_attachments: Vec<MaterializedPromptAttachment>,
        (operator_principal, declared_caller): (String, Option<&str>),
    ) -> Result<PreparedAgentMessageDelivery> {
        let mut prepared = Self::prepare(request, caller)?;
        prepared.message.kind = MessageKind::OperatorPrompt;
        prepared.record.expected_incarnation = expected_incarnation;
        prepared.message.body = MessageBody::Text { text };
        prepared.message.work_item_id = work_item_id;
        let mut metadata = serde_json::json!({
            "control": true,
            "operator_principal": operator_principal,
            "client_request_id": client_request_id,
            "control_prompt_caption_utf8_bytes": caption_utf8_bytes,
        });
        // Unverified trace only; never part of routing, admission or idempotency.
        if let Some(id) = declared_caller {
            metadata["declared_caller_agent_id"] = serde_json::json!(id);
        }
        if !materialized_attachments.is_empty() {
            metadata["materialized_attachments"] = serde_json::to_value(materialized_attachments)?;
        }
        prepared.message.metadata = Some(metadata);
        Ok(prepared)
    }

    pub(crate) fn prepare(
        request: AgentMessageSendRequest,
        mut caller: AgentMessageCallerContext,
    ) -> Result<PreparedAgentMessageDelivery> {
        if request.target_agent_id.trim().is_empty() {
            bail!("agent message delivery requires a target agent");
        }
        if request.client_idempotency_key.trim().is_empty() {
            bail!("agent message delivery requires an idempotency key");
        }
        if let Some(selector) = request.reply_context_id.as_deref() {
            if selector.is_empty()
                || caller
                    .inherited_routing_context
                    .as_ref()
                    .is_none_or(|route| route.message_id != selector)
                || caller.routing_activation_id.is_none()
            {
                bail!("reply_context_id must select a live admitted agent message");
            }
        }

        let inherited_routing_context = caller.inherited_routing_context.clone().filter(|route| {
            caller.caller_agent_id.as_deref() == Some(route.recipient_agent_id.as_str())
                && (request.forward
                    || route.reply_to_agent_id.as_deref() == Some(request.target_agent_id.as_str())
                    || route.sender_agent_id.as_deref() == Some(request.target_agent_id.as_str()))
        });
        if request.forward && inherited_routing_context.is_none() {
            bail!("forwarding requires a unique or explicitly selected admitted agent message");
        }
        if caller.routing_activation_id.is_none() {
            caller
                .inherited_routing_context
                .clone_from(&inherited_routing_context);
        }
        let priority = request
            .requested_priority
            .clone()
            .unwrap_or(Priority::Normal);
        let inherited = inherited_routing_context.as_ref();
        let forwarded = inherited.filter(|route| {
            request.forward
                && route.reply_to_agent_id.as_deref() != Some(request.target_agent_id.as_str())
                && route.sender_agent_id.as_deref() != Some(request.target_agent_id.as_str())
        });
        let correlation_id = request
            .correlation_id
            .clone()
            .or_else(|| inherited.and_then(|route| route.correlation_id.clone()));
        let causation_id = request
            .causation_id
            .clone()
            .or_else(|| inherited.map(|route| route.message_id.clone()));
        let idempotency_scope = format!(
            "{DELIVERY_IDEMPOTENCY_NAMESPACE}:{}:{}",
            caller.caller_principal, request.target_agent_id
        );
        let idempotency_key_digest = digest(
            b"holon.agent-message-delivery.idempotency-key.v1",
            &request.client_idempotency_key,
        )?;
        let request_digest = digest(
            b"holon.agent-message-delivery.request.v1",
            &DeliverySemanticRequest {
                target_agent_id: &request.target_agent_id,
                content: &request.content,
                correlation_id: correlation_id.as_deref(),
                causation_id: causation_id.as_deref(),
                priority: &priority,
                forward: request.forward,
                caller: &caller,
            },
        )?;
        let delivery_id =
            crate::ids::agent_message_delivery_id(&idempotency_scope, &idempotency_key_digest);
        let now = Utc::now();
        let message_authority_version = caller.principal_kind.delivery_authority_version();
        let mut message = MessageEnvelope::new(
            request.target_agent_id.clone(),
            MessageKind::InternalFollowup,
            caller.origin.clone(),
            message_authority_version
                .map(|version| version.message_authority())
                .unwrap_or(caller.authority_class),
            priority,
            request.content,
        )
        .with_admission(caller.delivery_surface, caller.admission_context);
        message.correlation_id.clone_from(&correlation_id);
        message.causation_id.clone_from(&causation_id);
        let sender_agent_id = caller.caller_agent_id.clone();
        message.routing_context = Some(AgentMessageRoutingContext {
            message_id: message.id.clone(),
            sender_agent_id: sender_agent_id.clone(),
            recipient_agent_id: request.target_agent_id.clone(),
            reply_to_agent_id: forwarded
                .and_then(|route| route.reply_to_agent_id.clone())
                .or_else(|| sender_agent_id.clone()),
            correlation_id: correlation_id.clone(),
            in_reply_to_message_id: inherited.map(|route| route.message_id.clone()),
            original_sender_agent_id: forwarded
                .and_then(|route| route.original_sender_agent_id.clone())
                .or_else(|| forwarded.and_then(|route| route.sender_agent_id.clone())),
            original_reply_to_agent_id: forwarded
                .and_then(|route| route.original_reply_to_agent_id.clone())
                .or_else(|| forwarded.and_then(|route| route.reply_to_agent_id.clone())),
        });
        message.metadata = Some(serde_json::json!({
            "agent_message_delivery": {
                "delivery_id": delivery_id,
                "caller_principal": caller.caller_principal,
                "caller_agent_id": caller.caller_agent_id,
                "principal_kind": caller.principal_kind,
                "route": caller.route,
            }
        }));
        let principal_id = caller
            .caller_agent_id
            .clone()
            .unwrap_or_else(|| caller.caller_principal.clone());
        let record = AgentMessageDeliveryRecord {
            remote: None,
            delivery_id,
            target_agent_id: request.target_agent_id,
            message_chain_id: None,
            expected_incarnation: None,
            message_id: Some(message.id.clone()),
            activation_id: None,
            turn_id: None,
            correlation_id,
            causation_id,
            routing_context: message.routing_context.clone(),
            idempotency_scope,
            idempotency_key_digest,
            request_digest,
            caller: caller.clone(),
            message_authority_version,
            outcome: AgentMessageDeliveryOutcome::Rejected,
            state: AgentMessageDeliveryState::Rejected,
            state_version: 1,
            admission_evidence: AgentMessageAdmissionEvidence {
                identity_revision: None,
                identity_status: None,
                runtime_status: None,
                message_policy_revision: None,
                principal_kind: caller.principal_kind,
                principal_id: Some(principal_id),
                route: caller.route,
                matched_rule_index: None,
                derived_grant: None,
            },
            rejection_code: None,
            retryable: false,
            diagnostic: None,
            accepted_at: None,
            terminal_at: None,
            created_at: now,
            updated_at: now,
        };
        Ok(PreparedAgentMessageDelivery { message, record })
    }
}

pub(crate) fn isolate_legacy_cross_agent_execution_bindings(
    message: &mut MessageEnvelope,
    delivery: &AgentMessageDeliveryRecord,
) -> bool {
    if delivery.state != AgentMessageDeliveryState::Queued
        || !legacy_cross_agent_caller_bindings_match(message, delivery)
    {
        return false;
    }
    message.turn_id = None;
    message.task_id = None;
    message.work_item_id = None;
    true
}

pub(crate) fn legacy_cross_agent_caller_bindings_match(
    message: &MessageEnvelope,
    delivery: &AgentMessageDeliveryRecord,
) -> bool {
    let Some(caller_agent_id) = delivery.caller.caller_agent_id.as_deref() else {
        return false;
    };
    if caller_agent_id == message.agent_id
        || delivery.target_agent_id != message.agent_id
        || delivery.message_id.as_deref() != Some(message.id.as_str())
        || delivery.outcome != AgentMessageDeliveryOutcome::Accepted
    {
        return false;
    }

    let caller = &delivery.caller;
    let has_source_binding = caller.current_turn_id.is_some()
        || caller.current_task_id.is_some()
        || caller.current_work_item_id.is_some();
    let bindings_match = message.turn_id == caller.current_turn_id
        && message.task_id == caller.current_task_id
        && message.work_item_id == caller.current_work_item_id;
    has_source_binding && bindings_match
}

#[cfg(test)]
async fn wait_at_delivery_checkpoint(agent_id: &str) {
    if !DELIVERY_CHECKPOINT_ENABLED.load(Ordering::SeqCst)
        || DELIVERY_CHECKPOINT_AGENT_ID.lock().unwrap().as_deref() != Some(agent_id)
    {
        return;
    }
    let released = DELIVERY_ALLOW_CONTINUE.notified();
    tokio::pin!(released);
    released.as_mut().enable();
    DELIVERY_AT_CHECKPOINT.store(true, Ordering::SeqCst);
    DELIVERY_REACHED_CHECKPOINT.notify_one();
    released.await;
    DELIVERY_AT_CHECKPOINT.store(false, Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn enable_delivery_checkpoint(agent_id: impl Into<String>) {
    *DELIVERY_CHECKPOINT_AGENT_ID.lock().unwrap() = Some(agent_id.into());
    DELIVERY_AT_CHECKPOINT.store(false, Ordering::SeqCst);
    DELIVERY_CHECKPOINT_ENABLED.store(true, Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) async fn wait_for_delivery_checkpoint() {
    while !DELIVERY_AT_CHECKPOINT.load(Ordering::SeqCst) {
        DELIVERY_REACHED_CHECKPOINT.notified().await;
    }
}

#[cfg(test)]
pub(crate) fn release_delivery_checkpoint() {
    if !DELIVERY_CHECKPOINT_ENABLED.swap(false, Ordering::SeqCst) {
        return;
    }
    *DELIVERY_CHECKPOINT_AGENT_ID.lock().unwrap() = None;
    // A recovery test may release without any delivery reaching the checkpoint.
    // Wake registered arrivals without leaving a permit for the next test.
    DELIVERY_ALLOW_CONTINUE.notify_waiters();
}

#[derive(Serialize)]
struct DeliverySemanticRequest<'a> {
    target_agent_id: &'a str,
    content: &'a crate::types::MessageBody,
    correlation_id: Option<&'a str>,
    causation_id: Option<&'a str>,
    priority: &'a Priority,
    forward: bool,
    caller: &'a AgentMessageCallerContext,
}

fn digest<T: Serialize>(domain: &[u8], value: &T) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(b"\0");
    hasher.update(serde_json::to_vec(value)?);
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
