//! Atomic in-place promotion of a supervised subagent to an independent persistent agent (#5572).

use anyhow::{anyhow, ensure, Result};
use chrono::{DateTime, Utc};
use holon_storage::agent_registry::relations::AgentRelations;
use rusqlite::{params, OptionalExtension, Transaction};

use super::agent_relations::canonical_relations_from_connection;
use super::context_inputs::{ContextDurableRead, ContextScopeFacts};
use super::current_query::SchedulerEventFacts;
use super::evidence::{append_audit_event_tx, upsert_agent_identity_tx};
use super::RuntimeDb;
use crate::host::PublicAgentError;
use crate::types::{
    normalize_agent_name, AgentCanonicalDurability, AgentCanonicalRelationsProjection,
    AgentCanonicalResolution, AgentCanonicalValueSource, AgentDurability, AgentDurabilityRecord,
    AgentIdentityRecord, AgentLifecycleAttachment, AgentLifecycleAttachmentRecord,
    AgentMessagePolicyRule, AgentMessagePrincipalKind, AgentOwnership, AgentPolicyEffect,
    AgentRegistryStatus, AgentState, AgentStatus, AgentSupervisionCloseReason,
    AgentSupervisionState, AuditEvent,
};

const RELATIONS: AgentRelations = AgentRelations;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromoteBlocker {
    pub(crate) code: &'static str,
    pub(crate) reason: &'static str,
}

/// Checks durable execution, in-flight invocation, and unsettled result state for
/// target promotion admission.
///
/// Explicitly does NOT block on:
/// - settled historical tasks;
/// - supervised children owned by the target (descendant responsibility stays with target);
/// - open work items, timers, workspace occupancies, or protected artifacts.
pub(crate) fn promote_admission_blocker_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<PromoteBlocker>> {
    let state_payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(state_payload) = state_payload else {
        return Ok(Some(PromoteBlocker {
            code: "unknown_runtime_state",
            reason: "target agent runtime state is missing",
        }));
    };
    let state: AgentState = serde_json::from_str(&state_payload)?;
    if !matches!(
        state.status,
        AgentStatus::AwakeIdle | AgentStatus::Asleep | AgentStatus::Stopped
    ) || state.current_run_id.is_some()
        || state.sleeping_until.is_some()
        || state.has_pending_wake()
    {
        return Ok(Some(PromoteBlocker {
            code: "runtime_execution_or_wake",
            reason: "target agent is currently executing or has a pending wake",
        }));
    }

    const BLOCKERS: &[(&str, &str, &str)] = &[
        (
            "open_execution",
            "target agent has an open execution attempt",
            "SELECT EXISTS(SELECT 1 FROM execution_protocol_attempts WHERE agent_id = ?1 AND lifecycle_state = 'open')",
        ),
        (
            "inbound_invocation",
            "target agent has an in-flight inbound invocation task",
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE child_agent_id = ?1 AND status IN ('queued','running','cancelling'))",
        ),
        (
            "accepted_delivery",
            "target agent has an accepted message delivery still in flight",
            "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE target_agent_id = ?1 AND state IN ('queued','dispatched'))",
        ),
        (
            "queued_or_claimed_input",
            "target agent has queued or in-progress input",
            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id = ?1 AND status IN ('queued','dequeued','interrupted'))",
        ),
        (
            "pending_result_settlement",
            "target agent has a task result that is not yet settled",
            "SELECT EXISTS(SELECT 1 FROM task_result_settlements WHERE agent_id = ?1 AND state != 'settled')
                 OR EXISTS(
                     SELECT 1
                     FROM task_result_settlements s
                     JOIN tasks t ON t.task_id = s.task_id
                     WHERE t.child_agent_id = ?1 AND s.state != 'settled'
                 )",
        ),
        (
            "active_task",
            "target agent owns an active task",
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id = ?1 AND status IN ('queued','running','cancelling'))",
        ),
        (
            "wait",
            "target agent has an active wait condition",
            "SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id = ?1 AND status IN ('active','triggered'))",
        ),
    ];

    for (code, reason, sql) in BLOCKERS {
        if tx.query_row(sql, [agent_id], |row| row.get::<_, bool>(0))? {
            return Ok(Some(PromoteBlocker { code, reason }));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedPromoteBinding {
    pub(crate) incarnation: u64,
    pub(crate) supervision_id: String,
    pub(crate) already_promoted: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct CompletedPromotionReceipt {
    pub(crate) identity: AgentIdentityRecord,
    pub(crate) supervision_id: String,
    pub(crate) supervisor_agent_id: String,
    pub(crate) supervisor_incarnation: Option<u64>,
    pub(crate) closed_at: DateTime<Utc>,
}

pub(crate) struct IdentityPromoteFacts {
    pub(crate) scope: ContextScopeFacts,
    pub(crate) scheduler_events: SchedulerEventFacts,
}

pub(crate) struct PromoteAgentCommitParams<'a> {
    pub(crate) agent_id: &'a str,
    pub(crate) requested_name: Option<&'a str>,
    pub(crate) expected_incarnation: u64,
    pub(crate) expected_supervision_id: &'a str,
    pub(crate) actor: &'a str,
    pub(crate) declared_caller: Option<&'a str>,
    pub(crate) operation_id: &'a str,
    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) fail_before_commit: bool,
}

pub(crate) enum PromoteAgentDbOutcome {
    Promoted {
        facts: IdentityPromoteFacts,
        supervision_id: String,
        supervisor_agent_id: String,
        supervisor_incarnation: Option<u64>,
        closed_at: DateTime<Utc>,
    },
    AlreadyPromoted(CompletedPromotionReceipt),
    Rejected(PublicAgentError),
}

fn completed_promotion_receipt(
    identity: &AgentIdentityRecord,
    relations: &AgentCanonicalRelationsProjection,
    expected_supervision_id: &str,
) -> Option<CompletedPromotionReceipt> {
    if identity.status != AgentRegistryStatus::Active
        || identity.ownership() != AgentOwnership::SelfOwned
        || relations.resolution != AgentCanonicalResolution::Resolved
        || !relations
            .durability
            .as_ref()
            .is_some_and(|d| d.durability == AgentCanonicalDurability::Persistent)
        || !relations
            .lifecycle_attachment
            .as_ref()
            .is_some_and(|a| a.attachment == AgentLifecycleAttachment::Independent)
    {
        return None;
    }
    let supervision = relations.supervision.as_ref()?;
    if supervision.supervision_id != expected_supervision_id
        || supervision.state != AgentSupervisionState::Closed
        || supervision.close_reason != Some(AgentSupervisionCloseReason::Promoted)
        || supervision.child_incarnation != Some(identity.incarnation)
    {
        return None;
    }
    Some(CompletedPromotionReceipt {
        identity: identity.clone(),
        supervision_id: supervision.supervision_id.clone(),
        supervisor_agent_id: supervision.supervisor_agent_id.clone(),
        supervisor_incarnation: supervision.supervisor_incarnation,
        closed_at: supervision.closed_at.unwrap_or(supervision.updated_at),
    })
}

fn has_active_deletion_job_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM agent_deletion_jobs
            WHERE agent_id = ?1 AND status NOT IN ('completed', 'abandoned')
        )",
        [agent_id],
        |row| row.get(0),
    )?)
}

fn is_derived_supervising_parent_grant(
    rule: &AgentMessagePolicyRule,
    supervisor_agent_id: &str,
) -> bool {
    rule.principal_kind == AgentMessagePrincipalKind::SupervisingParent
        && rule.principal_id.as_deref() == Some(supervisor_agent_id)
        && rule.route.as_deref() == Some("supervision_follow_up")
        && rule.effect == AgentPolicyEffect::Allow
}

fn clear_stale_reclamation_state_tx(
    tx: &Transaction<'_>,
    child_agent_id: &str,
    supervisor_agent_id: &str,
) -> Result<()> {
    let notice_id: Option<String> = tx
        .query_row(
            "SELECT notice_id FROM subagent_cleanup_observations WHERE child_agent_id = ?1",
            [child_agent_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if let Some(notice_id) = notice_id {
        tx.execute(
            "UPDATE subagent_cleanup_outbox SET state = 'settled'
             WHERE message_id = ?1 AND state = 'pending'",
            [notice_id],
        )?;
    }
    tx.execute(
        "DELETE FROM subagent_cleanup_observations WHERE child_agent_id = ?1",
        [child_agent_id],
    )?;

    let pending_outbox: Option<(String, String)> = tx
        .query_row(
            "SELECT message_id, candidates_json FROM subagent_cleanup_outbox
             WHERE parent_agent_id = ?1 AND state = 'pending'",
            [supervisor_agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((message_id, candidates_json)) = pending_outbox {
        let references_child = serde_json::from_str::<Vec<serde_json::Value>>(&candidates_json)
            .ok()
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.get("child").and_then(|v| v.as_str()) == Some(child_agent_id))
            });
        if references_child {
            tx.execute(
                "UPDATE subagent_cleanup_outbox SET state = 'settled'
                 WHERE message_id = ?1 AND state = 'pending'",
                [message_id],
            )?;
        }
    }
    Ok(())
}

impl RuntimeDb {
    /// Resolves and binds the target's incarnation and supervision edge before
    /// acquiring the promotion commit boundary.
    pub(crate) fn resolve_promote_binding(
        &self,
        agent_id: &str,
        expected_incarnation: Option<u64>,
        expected_supervision_id: Option<&str>,
    ) -> std::result::Result<ResolvedPromoteBinding, PublicAgentError> {
        self.read_for_preparation(|tx| {
            let Some(identity) = holon_storage::agent_registry::agent_identity_on(tx, agent_id)?
            else {
                return Ok(Err(PublicAgentError::NotFound {
                    agent_id: agent_id.to_owned(),
                }));
            };
            match identity.status {
                AgentRegistryStatus::Deleting => {
                    return Ok(Err(PublicAgentError::Deleting {
                        agent_id: agent_id.to_owned(),
                    }));
                }
                AgentRegistryStatus::Deleted => {
                    return Ok(Err(PublicAgentError::Deleted {
                        agent_id: agent_id.to_owned(),
                    }));
                }
                AgentRegistryStatus::Active => {}
            }
            if has_active_deletion_job_tx(tx, agent_id)? {
                return Ok(Err(PublicAgentError::Deleting {
                    agent_id: agent_id.to_owned(),
                }));
            }
            if let Some(expected) = expected_incarnation {
                if identity.incarnation != expected {
                    return Ok(Err(PublicAgentError::PromoteForbidden {
                        agent_id: agent_id.to_owned(),
                        reason: format!(
                            "target incarnation mismatch: expected {expected}, current {}",
                            identity.incarnation
                        ),
                    }));
                }
            }
            let Some(relations) = canonical_relations_from_connection(tx, agent_id)? else {
                return Ok(Err(PublicAgentError::PromoteForbidden {
                    agent_id: agent_id.to_owned(),
                    reason: "canonical relations are missing for target agent".into(),
                }));
            };
            if relations.resolution != AgentCanonicalResolution::Resolved {
                return Ok(Err(PublicAgentError::PromoteForbidden {
                    agent_id: agent_id.to_owned(),
                    reason: format!(
                        "canonical relations are unresolved ({:?}); refusing to promote",
                        relations.resolution
                    ),
                }));
            }
            let Some(supervision) = relations.supervision.as_ref() else {
                return Ok(Err(PublicAgentError::PromoteForbidden {
                    agent_id: agent_id.to_owned(),
                    reason: "agent is not a supervised subagent".into(),
                }));
            };
            if let Some(expected) = expected_supervision_id {
                if supervision.supervision_id != expected {
                    return Ok(Err(PublicAgentError::PromoteForbidden {
                        agent_id: agent_id.to_owned(),
                        reason: format!(
                            "supervision relation mismatch: expected {expected}, current {}",
                            supervision.supervision_id
                        ),
                    }));
                }
            }
            if completed_promotion_receipt(&identity, &relations, &supervision.supervision_id)
                .is_some()
            {
                return Ok(Ok(ResolvedPromoteBinding {
                    incarnation: identity.incarnation,
                    supervision_id: supervision.supervision_id.clone(),
                    already_promoted: true,
                }));
            }
            if identity.ownership() != AgentOwnership::ParentSupervised
                || !relations
                    .durability
                    .as_ref()
                    .is_some_and(|d| d.durability == AgentCanonicalDurability::Ephemeral)
                || !relations
                    .lifecycle_attachment
                    .as_ref()
                    .is_some_and(|a| a.attachment == AgentLifecycleAttachment::SupervisionAttached)
                || !matches!(
                    supervision.state,
                    AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                )
            {
                return Ok(Err(PublicAgentError::PromoteForbidden {
                    agent_id: agent_id.to_owned(),
                    reason: "agent does not have an active supervised lifecycle to promote".into(),
                }));
            }
            Ok(Ok(ResolvedPromoteBinding {
                incarnation: identity.incarnation,
                supervision_id: supervision.supervision_id.clone(),
                already_promoted: false,
            }))
        })
        .map_err(PublicAgentError::Runtime)?
    }

    /// Read-only idempotent replay check under the agent mutation reservation.
    pub(crate) fn check_completed_promotion(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
        expected_supervision_id: &str,
    ) -> Result<Option<CompletedPromotionReceipt>> {
        self.read_for_preparation(|tx| {
            let Some(identity) = holon_storage::agent_registry::agent_identity_on(tx, agent_id)?
            else {
                return Ok(None);
            };
            if identity.incarnation != expected_incarnation
                || identity.status != AgentRegistryStatus::Active
                || has_active_deletion_job_tx(tx, agent_id)?
            {
                return Ok(None);
            }
            let Some(relations) = canonical_relations_from_connection(tx, agent_id)? else {
                return Ok(None);
            };
            Ok(completed_promotion_receipt(
                &identity,
                &relations,
                expected_supervision_id,
            ))
        })
    }

    /// Atomically promotes a supervised subagent to `SelfOwned + Persistent + Independent`
    /// in a single SQLite transaction, closing its active supervision edge with full
    /// traceability and removing derived supervision-parent authority.
    pub(crate) fn promote_agent(
        &self,
        params: &PromoteAgentCommitParams<'_>,
    ) -> Result<PromoteAgentDbOutcome> {
        let normalized_name = params
            .requested_name
            .map(normalize_agent_name)
            .transpose()?;
        self.transaction(|tx| {
            let agent_id = params.agent_id;
            let Some(mut identity) =
                holon_storage::agent_registry::agent_identity_on(tx, agent_id)?
            else {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::NotFound {
                        agent_id: agent_id.to_owned(),
                    },
                ));
            };
            match identity.status {
                AgentRegistryStatus::Deleting => {
                    return Ok(PromoteAgentDbOutcome::Rejected(
                        PublicAgentError::Deleting {
                            agent_id: agent_id.to_owned(),
                        },
                    ));
                }
                AgentRegistryStatus::Deleted => {
                    return Ok(PromoteAgentDbOutcome::Rejected(PublicAgentError::Deleted {
                        agent_id: agent_id.to_owned(),
                    }));
                }
                AgentRegistryStatus::Active => {}
            }
            if has_active_deletion_job_tx(tx, agent_id)? {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::Deleting {
                        agent_id: agent_id.to_owned(),
                    },
                ));
            }
            if identity.incarnation != params.expected_incarnation {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::PromoteForbidden {
                        agent_id: agent_id.to_owned(),
                        reason: format!(
                            "target incarnation changed before commit: expected {}, current {}",
                            params.expected_incarnation, identity.incarnation
                        ),
                    },
                ));
            }
            let Some(relations) = canonical_relations_from_connection(tx, agent_id)? else {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::PromoteForbidden {
                        agent_id: agent_id.to_owned(),
                        reason: "canonical relations are missing for target agent".into(),
                    },
                ));
            };
            if relations.resolution != AgentCanonicalResolution::Resolved {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::PromoteForbidden {
                        agent_id: agent_id.to_owned(),
                        reason: format!(
                            "canonical relations are unresolved ({:?}); refusing to promote",
                            relations.resolution
                        ),
                    },
                ));
            }

            if let Some(receipt) =
                completed_promotion_receipt(&identity, &relations, params.expected_supervision_id)
            {
                return Ok(PromoteAgentDbOutcome::AlreadyPromoted(receipt));
            }

            let Some(supervision) = relations.supervision.as_ref() else {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::PromoteForbidden {
                        agent_id: agent_id.to_owned(),
                        reason: "agent is not a supervised subagent".into(),
                    },
                ));
            };
            if supervision.supervision_id != params.expected_supervision_id {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::PromoteForbidden {
                        agent_id: agent_id.to_owned(),
                        reason: format!(
                            "supervision relation changed before commit: expected {}, current {}",
                            params.expected_supervision_id, supervision.supervision_id
                        ),
                    },
                ));
            }
            if identity.ownership() != AgentOwnership::ParentSupervised
                || !relations
                    .durability
                    .as_ref()
                    .is_some_and(|d| d.durability == AgentCanonicalDurability::Ephemeral)
                || !relations
                    .lifecycle_attachment
                    .as_ref()
                    .is_some_and(|a| a.attachment == AgentLifecycleAttachment::SupervisionAttached)
                || supervision.child_agent_id != agent_id
                || !matches!(
                    supervision.state,
                    AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                )
            {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::PromoteForbidden {
                        agent_id: agent_id.to_owned(),
                        reason: "agent does not have an active supervised lifecycle to promote"
                            .into(),
                    },
                ));
            }

            if let Some(blocker) = promote_admission_blocker_tx(tx, agent_id)? {
                return Ok(PromoteAgentDbOutcome::Rejected(
                    PublicAgentError::PromoteBlocked {
                        agent_id: agent_id.to_owned(),
                        blocker: blocker.code.to_owned(),
                        reason: blocker.reason.to_owned(),
                    },
                ));
            }

            let supervisor_incarnation: Option<u64> = tx
                .query_row(
                    "SELECT COALESCE(json_extract(payload_json, '$.incarnation'), 1)
                     FROM agent_identities WHERE agent_id = ?1",
                    [&supervision.supervisor_agent_id],
                    |row| row.get(0),
                )
                .optional()?;

            let now = std::cmp::max(
                Utc::now(),
                std::cmp::max(identity.updated_at, supervision.updated_at)
                    + chrono::Duration::nanoseconds(1),
            );

            // 1. Materialize canonical lineage and capability policy if they were legacy-only,
            // so clearing active supervision fields preserves lineage and never expands capabilities.
            if relations.sources.lineage == Some(AgentCanonicalValueSource::Legacy) {
                if let Some(lineage) = relations.lineage.as_ref() {
                    RELATIONS.upsert_lineage_tx(tx, lineage)?;
                }
            }
            if relations.sources.capability_policy == Some(AgentCanonicalValueSource::Legacy) {
                if let Some(capability_policy) = relations.capability_policy.as_ref() {
                    RELATIONS.upsert_capability_policy_tx(tx, capability_policy)?;
                }
            }

            // 2. Update AgentIdentityRecord in place (same agent_id, incarnation, visibility, preset).
            let previous_name = identity.name.clone();
            if let Some(name) = normalized_name.as_ref() {
                identity.name = Some(name.clone());
            }
            if identity.lineage_parent_agent_id.is_none() {
                identity.lineage_parent_agent_id = relations
                    .lineage
                    .as_ref()
                    .map(|l| l.parent_agent_id.clone())
                    .or_else(|| identity.parent_agent_id.clone());
            }
            identity.ownership = Some(AgentOwnership::SelfOwned);
            identity.durability = Some(AgentDurability::Persistent);
            identity.parent_agent_id = None;
            identity.delegated_from_task_id = None;
            identity.revision = identity.revision.saturating_add(1);
            identity.updated_at = now;
            upsert_agent_identity_tx(tx, &identity)?;

            // 3. Close the active supervision edge with full traceability.
            let mut closed_supervision = supervision.clone();
            closed_supervision.state = AgentSupervisionState::Closed;
            closed_supervision.revision = supervision.revision.saturating_add(1);
            closed_supervision.updated_at = now;
            closed_supervision.closed_at = Some(now);
            closed_supervision.close_reason = Some(AgentSupervisionCloseReason::Promoted);
            closed_supervision.supervisor_incarnation = supervisor_incarnation;
            closed_supervision.child_incarnation = Some(identity.incarnation);
            RELATIONS.upsert_supervision_tx(tx, &closed_supervision)?;

            // 4. Write new canonical durability (Persistent) and lifecycle attachment (Independent).
            let durability_revision = relations
                .durability
                .as_ref()
                .map_or(identity.revision, |d| {
                    std::cmp::max(d.revision.saturating_add(1), identity.revision)
                });
            RELATIONS.upsert_durability(
                tx,
                &AgentDurabilityRecord {
                    agent_id: agent_id.to_owned(),
                    durability: AgentCanonicalDurability::Persistent,
                    revision: durability_revision,
                    created_at: now,
                },
            )?;

            let attachment_revision = relations
                .lifecycle_attachment
                .as_ref()
                .map_or(identity.revision, |a| {
                    std::cmp::max(a.revision.saturating_add(1), identity.revision)
                });
            RELATIONS.upsert_lifecycle_attachment(
                tx,
                &AgentLifecycleAttachmentRecord {
                    agent_id: agent_id.to_owned(),
                    attachment: AgentLifecycleAttachment::Independent,
                    revision: attachment_revision,
                    created_at: now,
                },
            )?;

            // 5. Remove the derived supervising-parent send grant while preserving all other rules.
            if let Some(mut message_policy) = relations.message_policy.clone() {
                message_policy.rules.retain(|rule| {
                    !is_derived_supervising_parent_grant(rule, &supervision.supervisor_agent_id)
                });
                message_policy.revision =
                    std::cmp::max(message_policy.revision.saturating_add(1), identity.revision);
                message_policy.created_at = now;
                RELATIONS.upsert_message_policy_tx(tx, &message_policy)?;
            }

            // 6. Clear stale reclamation observations and settle pending reminders referencing B.
            clear_stale_reclamation_state_tx(tx, agent_id, &supervision.supervisor_agent_id)?;

            // 7. Append promotion audit event atomically in the same transaction.
            let mut event = AuditEvent::legacy(
                "agent_promoted",
                serde_json::json!({
                    "agent_id": agent_id,
                    "incarnation": identity.incarnation,
                    "supervisor_agent_id": supervision.supervisor_agent_id,
                    "supervisor_incarnation": supervisor_incarnation,
                    "supervision_id": supervision.supervision_id,
                    "previous_supervision_revision": supervision.revision,
                    "closed_supervision_revision": closed_supervision.revision,
                    "closed_at": now,
                    "close_reason": AgentSupervisionCloseReason::Promoted,
                    "previous_name": previous_name,
                    "name": identity.name,
                    "actor": params.actor,
                    "caller": params.declared_caller,
                }),
            );
            event.id = params.operation_id.to_owned();
            append_audit_event_tx(tx, Some(agent_id), &event)?;

            #[cfg(any(test, feature = "http-test-support"))]
            if params.fail_before_commit {
                return Err(anyhow!(
                    "injected pre-commit failure during agent promotion"
                ));
            }

            let post_relations = canonical_relations_from_connection(tx, agent_id)?
                .ok_or_else(|| anyhow!("promoted canonical relations missing on readback"))?;
            ensure!(
                post_relations.resolution == AgentCanonicalResolution::Resolved,
                "promoted canonical relations unresolved on readback: {:?}",
                post_relations.issues
            );

            let facts = ContextDurableRead::new(tx, agent_id).scope_facts()?;
            ensure!(
                facts.identity.as_ref() == Some(&identity),
                "promote readback differs from the written identity"
            );
            Ok(PromoteAgentDbOutcome::Promoted {
                facts: IdentityPromoteFacts {
                    scope: facts,
                    scheduler_events: SchedulerEventFacts::read(tx, agent_id)?,
                },
                supervision_id: closed_supervision.supervision_id,
                supervisor_agent_id: closed_supervision.supervisor_agent_id,
                supervisor_incarnation,
                closed_at: now,
            })
        })
    }
}
