//! One invocation is one accepted target delivery. Neither a peer wait nor a
//! separate reply queue participates in admission, settlement or deletion.
use super::*;
use serde_json::{json, Value};

pub(super) fn authenticates_invocation(
    record: &AgentMessageDeliveryRecord,
    message: &MessageEnvelope,
) -> bool {
    let Some(remote) = record.remote.as_ref() else {
        return false;
    };
    remote.invoke
        && record.outcome == AgentMessageDeliveryOutcome::Accepted
        && !matches!(
            record.state,
            AgentMessageDeliveryState::Failed
                | AgentMessageDeliveryState::CancelledByDeletion
                | AgentMessageDeliveryState::Rejected
        )
        && record.message_id.as_deref() == Some(&message.id)
        && record.target_agent_id == message.agent_id
        && record.caller.principal_kind == AgentMessagePrincipalKind::Operator
        && record.caller.route == "operator_control"
        && record.caller.caller_agent_id.is_none()
        && record.routing_context.is_none()
        && message.routing_context.is_none()
        && message.authority_class == holon_domain::AuthorityClass::RuntimeInstruction
        && message.authority_class == record.caller.authority_class
        && message.origin == record.caller.origin
        && message.delivery_surface == Some(record.caller.delivery_surface)
        && message.admission_context == Some(record.caller.admission_context)
        && message.source_refs.get("remote_source").map(String::as_str) == Some(remote.source())
        && message.source_refs.get("declared_caller_agent_id")
            == remote.declared_caller_agent_id.as_ref()
        && message.metadata.as_ref().is_some_and(|metadata| {
            let audit = &metadata["agent_message_delivery"];
            audit["delivery_id"] == record.delivery_id
                && audit["caller_principal"] == record.caller.caller_principal
        })
}

fn current_target(tx: &Transaction<'_>, record: &AgentMessageDeliveryRecord) -> Result<bool> {
    let identity = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&record.target_agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|s| serde_json::from_str::<AgentIdentityRecord>(&s))
        .transpose()?;
    Ok(identity.is_some_and(|identity| {
        identity.status == AgentRegistryStatus::Active
            && Some(identity.incarnation) == record.expected_incarnation
    }))
}

impl AgentMessageDeliveryRepository<'_> {
    pub(crate) fn remote_invocation(&self, principal: &str, id: &str) -> Result<Option<Value>> {
        self.db.transaction(|tx| {
            let Some(record) = delivery_by_id(tx, id)? else {
                return Ok(None);
            };
            let Some(remote) = record.remote.as_ref() else {
                return Ok(None);
            };
            if !remote.invoke
                || record.caller.caller_principal != principal
                || record.outcome != AgentMessageDeliveryOutcome::Accepted
                || record.delivery_id != id
                || !current_target(tx, &record)?
            {
                return Ok(None);
            }
            let relations = canonical_relations_from_connection(tx, &record.target_agent_id)?;
            let Some(policy) = relations.as_ref().and_then(|r| r.message_policy.as_ref()) else {
                return Ok(None);
            };
            let rule = policy.rules.iter().find(|rule| {
                rule.principal_kind == AgentMessagePrincipalKind::Operator
                    && rule.principal_id.as_deref().is_none_or(|p| p == principal)
                    && rule
                        .route
                        .as_deref()
                        .is_none_or(|r| r == "operator_control")
            });
            if rule.map_or(&policy.default_effect, |r| &r.effect) != &AgentPolicyEffect::Allow {
                return Ok(None);
            }
            let status = if remote.reply.is_some() {
                "replied"
            } else if record.state == AgentMessageDeliveryState::Failed {
                "failed"
            } else {
                "pending"
            };
            Ok(Some(
                json!({"invocation_id":id,"message_id":record.message_id,
                "target_agent_id":record.target_agent_id,"status":status,"reply":remote.reply}),
            ))
        })
    }

    pub(crate) fn reply_remote(
        &self,
        agent_id: &str,
        turn_id: &str,
        selector: Option<&str>,
        reply: String,
    ) -> Result<Value> {
        self.db.transaction(|tx| {
            let registry = load_reply_routes_tx(tx, agent_id, Some(turn_id))?
                .ok_or_else(|| invalid_reply_context("no live execution"))?;
            if selector.is_none() && registry.remote.len() + registry.routes.len() > 1 {
                return Err(RuntimeError::policy(
                    "agent_reply_context_ambiguous",
                    "multiple admitted routes; set reply_context_id to the original message ID",
                )
                .into());
            }
            let mut record = registry
                .remote
                .into_iter()
                .find(|r| selector.is_none() || r.message_id.as_deref() == selector)
                .ok_or_else(|| invalid_reply_context("no matching admitted remote invocation"))?;
            if !current_target(tx, &record)? {
                return Err(invalid_reply_context("stale invocation target"));
            }
            let remote = record.remote.as_mut().context("missing remote binding")?;
            if remote.reply.is_some() {
                return Err(invalid_reply_context("remote invocation already answered"));
            }
            remote.reply = Some(reply.clone());
            record.state_version += 1;
            record.updated_at = Utc::now();
            replace_delivery_tx(tx, &record)?;
            Ok(json!({"replied":true,"reply_context_id":record.message_id}))
        })
    }
}
