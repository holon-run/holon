//! Shared runtime target validation and read-only preflight for explicit safe
//! cleanup of ephemeral supervision-attached child identities (#5526).
//!
//! Explicit safe cleanup is decoupled from supervision: `DeleteAgent` and
//! control-plane CLI/HTTP safe cleanup share the same runtime target judgment.
//! Caller authorization (capability check for `DeleteAgent`, control-plane auth
//! for CLI/HTTP) stays separate and runs before any target inspection so
//! unauthorized callers never observe target identity or alternative incarnations.

use std::collections::BTreeSet;

use anyhow::Result;
use rusqlite::{params, OptionalExtension, Transaction};

use super::{
    agent_relations::canonical_relations_from_connection,
    evidence::{agent_sequence_scope, MESSAGE_SEQUENCE_DOMAIN},
    initial_input_delivery::{
        evaluate_initial_input_delivery_conn, is_new_subagent_invocation_task,
        InitialInputJudgmentContext,
    },
    reclamation::{parent_cleanup_admission_blocker_tx, CleanupBlocker},
    repositories::{decode_agent_identity_payload, decode_task_payload},
};
use crate::runtime_error::RuntimeErrorDomain;
use crate::tool::ToolError;
use crate::types::{
    AgentCanonicalDurability, AgentCanonicalRelationAxis, AgentCanonicalRelationsProjection,
    AgentCanonicalResolution, AgentCapabilityFamily, AgentCleanupPreflight,
    AgentCleanupPreflightVerdict, AgentDeletionJob, AgentDeletionMode, AgentDeletionStatus,
    AgentDurability, AgentIdentityRecord, AgentKind, AgentLifecycleAttachment, AgentOwnership,
    AgentProfilePreset, AgentRegistryStatus, AgentState, AgentSupervisionState, AgentVisibility,
    InitialInputCommitState, InitialInputDeliveryJudgment, TaskRecord, TaskStatus, TaskTargetKind,
};

/// Result of evaluating whether an explicit `(agent_id, expected_incarnation)`
/// target is eligible for safe cleanup against durable runtime state.
pub(crate) enum SafeCleanupEvaluation {
    /// Target is `Active`, eligible, has sufficient independent evidence, and
    /// has no active database blockers. Host-level Home and live-runtime checks
    /// still apply before admission.
    Eligible,
    /// Target is already `Deleting` or `Deleted` at `expected_incarnation` with
    /// an existing durable deletion job.
    ExistingJob(AgentDeletionJob),
    /// Target is not an eligible private ephemeral supervision-attached child
    /// (including self, default agent, missing identity, or public/persistent/detached).
    NotApplicable {
        reason_code: &'static str,
        message: String,
        unmet_conditions: Vec<String>,
        recovery_hint: String,
    },
    /// Independent cross-table evidence is missing or conflicting; retain target.
    InsufficientEvidence {
        message: String,
        missing_evidence: Vec<String>,
        recovery_hint: String,
    },
    /// Active execution, scheduling, descendant, or protected-artifact blocker.
    Blocked(CleanupBlocker),
    /// Requested incarnation does not match current incarnation or was already
    /// deleted prior to same-ID recreation.
    StaleIncarnation {
        message: String,
        recovery_hint: String,
    },
}

impl SafeCleanupEvaluation {
    /// Convert into a read-only [`AgentCleanupPreflight`] report.
    pub(crate) fn into_preflight(
        self,
        agent_id: &str,
        expected_incarnation: u64,
    ) -> AgentCleanupPreflight {
        match self {
            Self::Eligible => AgentCleanupPreflight {
                agent_id: agent_id.to_owned(),
                expected_incarnation,
                verdict: AgentCleanupPreflightVerdict::Eligible,
                safe_to_submit: true,
                reason_code: "eligible".into(),
                message: "target is eligible for explicit safe cleanup".into(),
                unmet_conditions: Vec::new(),
                missing_evidence: Vec::new(),
                blocker: None,
                recovery_hint: None,
                existing_job: None,
                resources: None,
            },
            Self::ExistingJob(job) => AgentCleanupPreflight {
                agent_id: agent_id.to_owned(),
                expected_incarnation,
                verdict: AgentCleanupPreflightVerdict::ExistingJob,
                safe_to_submit: true,
                reason_code: "existing_deletion_job".into(),
                message: format!(
                    "target already has durable deletion job {} (status: {:?}, phase: {:?})",
                    job.deletion_id, job.status, job.phase
                ),
                unmet_conditions: Vec::new(),
                missing_evidence: Vec::new(),
                blocker: None,
                recovery_hint: Some(
                    "follow the existing deletion job or replay safe cleanup to inspect its status and resource counts"
                        .into(),
                ),
                existing_job: Some(job),
                resources: None,
            },
            Self::NotApplicable {
                reason_code,
                message,
                unmet_conditions,
                recovery_hint,
            } => AgentCleanupPreflight {
                agent_id: agent_id.to_owned(),
                expected_incarnation,
                verdict: AgentCleanupPreflightVerdict::NotApplicable,
                safe_to_submit: false,
                reason_code: reason_code.into(),
                message,
                unmet_conditions,
                missing_evidence: Vec::new(),
                blocker: None,
                recovery_hint: Some(recovery_hint),
                existing_job: None,
                resources: None,
            },
            Self::InsufficientEvidence {
                message,
                missing_evidence,
                recovery_hint,
            } => AgentCleanupPreflight {
                agent_id: agent_id.to_owned(),
                expected_incarnation,
                verdict: AgentCleanupPreflightVerdict::InsufficientEvidence,
                safe_to_submit: false,
                reason_code: "agent_cleanup_insufficient_evidence".into(),
                message,
                unmet_conditions: missing_evidence.clone(),
                missing_evidence,
                blocker: None,
                recovery_hint: Some(recovery_hint),
                existing_job: None,
                resources: None,
            },
            Self::Blocked(blocker) => {
                let reason = blocker.reason().to_owned();
                AgentCleanupPreflight {
                    agent_id: agent_id.to_owned(),
                    expected_incarnation,
                    verdict: AgentCleanupPreflightVerdict::Blocked,
                    safe_to_submit: false,
                    reason_code: "agent_cleanup_blocked".into(),
                    message: format!("agent_cleanup_blocked: {reason}"),
                    unmet_conditions: vec![reason.clone()],
                    missing_evidence: Vec::new(),
                    blocker: Some(reason),
                    recovery_hint: Some(
                        "resolve or wait for the active blocker to clear, then re-run preflight before requesting safe cleanup"
                            .into(),
                    ),
                    existing_job: None,
                    resources: None,
                }
            }
            Self::StaleIncarnation {
                message,
                recovery_hint,
            } => AgentCleanupPreflight {
                agent_id: agent_id.to_owned(),
                expected_incarnation,
                verdict: AgentCleanupPreflightVerdict::StaleIncarnation,
                safe_to_submit: false,
                reason_code: "agent_cleanup_stale_incarnation".into(),
                message,
                unmet_conditions: vec!["stale_target_incarnation".into()],
                missing_evidence: Vec::new(),
                blocker: None,
                recovery_hint: Some(recovery_hint),
                existing_job: None,
                resources: None,
            },
        }
    }

    /// Enforce admission for commit paths (`DeleteAgent` and control-plane
    /// `DELETE /control/agents/{agent_id}` with `expected_incarnation`).
    pub(crate) fn into_admission_result(self, expected_incarnation: u64) -> Result<()> {
        match self {
            Self::Eligible | Self::ExistingJob(_) => Ok(()),
            Self::Blocked(blocker) => Err(blocker.into_admission_error()),
            Self::StaleIncarnation {
                message,
                recovery_hint,
            } => Err(ToolError::new("agent_cleanup_stale_incarnation", message)
                .with_domain(RuntimeErrorDomain::Conflict)
                .with_details(serde_json::json!({
                    "category": "stale_incarnation",
                    "unmet_conditions": ["stale_target_incarnation"],
                    "expected_incarnation": expected_incarnation,
                }))
                .with_recovery_hint(recovery_hint)
                .into()),
            Self::NotApplicable {
                reason_code,
                message,
                unmet_conditions,
                recovery_hint,
            } => Err(ToolError::new(reason_code, message)
                .with_domain(RuntimeErrorDomain::Policy)
                .with_details(serde_json::json!({
                    "category": "not_applicable",
                    "unmet_conditions": unmet_conditions,
                }))
                .with_recovery_hint(recovery_hint)
                .into()),
            Self::InsufficientEvidence {
                message,
                missing_evidence,
                recovery_hint,
            } => Err(
                ToolError::new("agent_cleanup_insufficient_evidence", message)
                    .with_domain(RuntimeErrorDomain::Policy)
                    .with_details(serde_json::json!({
                        "category": "insufficient_evidence",
                        "unmet_conditions": missing_evidence,
                        "missing_evidence": missing_evidence,
                    }))
                    .with_recovery_hint(recovery_hint)
                    .into(),
            ),
        }
    }
}

/// Validate the runtime-bound caller of `DeleteAgent` BEFORE inspecting any
/// target identity, incarnation, or relations.
///
/// Supervision is NOT a permission gate (#5526). Real capability (`AgentCreation`),
/// caller liveness, caller incarnation, and resolved caller relations remain
/// strictly enforced. Failures disclose nothing about the target.
pub(crate) fn validate_agent_cleanup_caller_tx(
    tx: &Transaction<'_>,
    caller_agent_id: &str,
    caller_incarnation: u64,
) -> Result<()> {
    let caller_row: Option<(String, u64)> = tx
        .query_row(
            "SELECT status, COALESCE(json_extract(payload_json, '$.incarnation'), 1)
             FROM agent_identities WHERE agent_id = ?1",
            [caller_agent_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?)),
        )
        .optional()?;
    let Some((status, current_incarnation)) = caller_row else {
        return Err(ToolError::new(
            "agent_cleanup_caller_unavailable",
            "agent_cleanup_caller_unavailable: caller identity is not active",
        )
        .with_domain(RuntimeErrorDomain::Policy)
        .with_details(serde_json::json!({
            "category": "authorization_denied",
            "unmet_conditions": ["caller_identity_unavailable"],
        }))
        .with_recovery_hint("verify the calling agent is active before retrying DeleteAgent")
        .into());
    };
    if status != "active" {
        return Err(ToolError::new(
            "agent_cleanup_caller_unavailable",
            "agent_cleanup_caller_unavailable: caller identity is not active",
        )
        .with_domain(RuntimeErrorDomain::Policy)
        .with_details(serde_json::json!({
            "category": "authorization_denied",
            "unmet_conditions": ["caller_identity_unavailable"],
        }))
        .with_recovery_hint("verify the calling agent is active before retrying DeleteAgent")
        .into());
    }
    if current_incarnation != caller_incarnation {
        return Err(ToolError::new(
            "agent_cleanup_stale_caller_incarnation",
            "agent_cleanup_stale_caller_incarnation: caller runtime incarnation does not match current identity",
        )
        .with_domain(RuntimeErrorDomain::Conflict)
        .with_details(serde_json::json!({
            "category": "authorization_denied",
            "unmet_conditions": ["stale_caller_incarnation"],
        }))
        .with_recovery_hint("reload the calling agent runtime before retrying DeleteAgent")
        .into());
    }
    let Some(caller_relations) = canonical_relations_from_connection(tx, caller_agent_id)? else {
        return Err(ToolError::new(
            "agent_cleanup_capability_denied",
            "agent_cleanup_capability_denied: caller lacks agent_creation capability or resolved caller relations",
        )
        .with_domain(RuntimeErrorDomain::Policy)
        .with_details(serde_json::json!({
            "category": "authorization_denied",
            "unmet_conditions": ["missing_agent_creation_capability"],
        }))
        .with_recovery_hint(
            "caller lacks the agent_creation capability required for explicit safe cleanup; escalate to an authorized operator",
        )
        .into());
    };
    if !(caller_relations.resolution == AgentCanonicalResolution::Resolved
        && caller_relations
            .capability_policy
            .as_ref()
            .is_some_and(|policy| policy.allows(AgentCapabilityFamily::AgentCreation)))
    {
        return Err(ToolError::new(
            "agent_cleanup_capability_denied",
            "agent_cleanup_capability_denied: caller lacks agent_creation capability or resolved caller relations",
        )
        .with_domain(RuntimeErrorDomain::Policy)
        .with_details(serde_json::json!({
            "category": "authorization_denied",
            "unmet_conditions": ["missing_agent_creation_capability"],
        }))
        .with_recovery_hint(
            "caller lacks the agent_creation capability required for explicit safe cleanup; escalate to an authorized operator",
        )
        .into());
    }
    Ok(())
}

/// Shared structured admission error when a caller requests safe cleanup of
/// itself or the default agent. Matches `SafeCleanupEvaluation::NotApplicable`
/// so preflight and commit paths expose the exact same error contract.
pub(crate) fn target_forbidden_admission_error(expected_incarnation: u64) -> anyhow::Error {
    target_forbidden_evaluation()
        .into_admission_result(expected_incarnation)
        .expect_err("target_forbidden evaluation must fail admission")
}

fn target_forbidden_evaluation() -> SafeCleanupEvaluation {
    SafeCleanupEvaluation::NotApplicable {
        reason_code: "agent_cleanup_target_forbidden",
        message: "agent_cleanup_target_forbidden: caller cannot delete itself or the default agent"
            .into(),
        unmet_conditions: vec!["target_forbidden".into()],
        recovery_hint: "explicit safe cleanup applies only to private ephemeral supervision-attached child agents (never self or the default agent)".into(),
    }
}

/// Shared runtime target judgment for explicit safe cleanup (#5526).
///
/// Called by both read-only preflight and atomic commit admission across
/// `DeleteAgent` and control-plane CLI/HTTP safe cleanup. Never writes or wakes.
pub(crate) fn evaluate_safe_cleanup_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    expected_incarnation: u64,
    default_agent_id: Option<&str>,
    caller_self_agent_id: Option<&str>,
) -> Result<SafeCleanupEvaluation> {
    if caller_self_agent_id == Some(agent_id) || default_agent_id == Some(agent_id) {
        return Ok(target_forbidden_evaluation());
    }

    let Some(payload) = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(SafeCleanupEvaluation::NotApplicable {
            reason_code: "agent_cleanup_target_not_found",
            message: "safe cleanup target agent was not found".into(),
            unmet_conditions: vec!["target_not_found".into()],
            recovery_hint:
                "verify the target agent_id and incarnation via GetAgent or holon agent status"
                    .into(),
        });
    };
    let identity = decode_agent_identity_payload(&payload)?;
    let existing_job = tx
        .query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
            [agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|raw| serde_json::from_str::<AgentDeletionJob>(&raw))
        .transpose()?;

    // Completed safe cleanup of the immediately preceding incarnation before
    // same-ID recreation: report stale incarnation without disclosing current
    // identity or alternative incarnation details.
    if identity.status == AgentRegistryStatus::Active
        && expected_incarnation > 0
        && expected_incarnation.checked_add(1) == Some(identity.incarnation)
        && existing_job.as_ref().is_some_and(|job| {
            job.agent_id == agent_id
                && job.status == AgentDeletionStatus::Completed
                && job.mode == AgentDeletionMode::ParentCleanup
        })
    {
        return Ok(SafeCleanupEvaluation::StaleIncarnation {
            message:
                "agent_cleanup_stale_incarnation: the requested incarnation was already deleted"
                    .into(),
            recovery_hint: "do not retry deletion of this incarnation".into(),
        });
    }

    if !(identity.kind == AgentKind::Child
        && identity.visibility == AgentVisibility::Private
        && identity.ownership() == AgentOwnership::ParentSupervised
        && identity.profile_preset != Some(AgentProfilePreset::PublicNamed))
    {
        return Ok(SafeCleanupEvaluation::NotApplicable {
            reason_code: "agent_cleanup_not_supervised_child",
            message: "safe cleanup only applies to private ephemeral supervision-attached child agents"
                .into(),
            unmet_conditions: vec!["not_supervised_child".into()],
            recovery_hint: "only private ephemeral supervision-attached child agents can be removed via safe cleanup; retain this agent or escalate to an authorized operator".into(),
        });
    }

    if identity.incarnation != expected_incarnation {
        return Ok(SafeCleanupEvaluation::StaleIncarnation {
            message: format!(
                "agent_cleanup_stale_incarnation: requested incarnation {} does not match current target incarnation",
                expected_incarnation
            ),
            recovery_hint:
                "re-read current agent identity and incarnation via GetAgent or holon agent status, then retry with the exact current incarnation"
                    .into(),
        });
    }

    if identity.status != AgentRegistryStatus::Active {
        if let Some(job) = existing_job {
            return Ok(SafeCleanupEvaluation::ExistingJob(job));
        }
        return Ok(SafeCleanupEvaluation::InsufficientEvidence {
            message: "agent_cleanup_insufficient_evidence: target identity is non-active without a durable deletion job".into(),
            missing_evidence: vec!["missing_deletion_job_for_non_active_identity".into()],
            recovery_hint:
                "inspect the target via holon agent status and escalate to an authorized operator before retrying"
                    .into(),
        });
    }

    let Some(relations) = canonical_relations_from_connection(tx, agent_id)? else {
        return Ok(SafeCleanupEvaluation::InsufficientEvidence {
            message: "agent_cleanup_insufficient_evidence: canonical relation projection is missing".into(),
            missing_evidence: vec!["canonical_relations_missing".into()],
            recovery_hint: "retain the target and escalate to an authorized operator to inspect missing relation records".into(),
        });
    };

    let mut not_applicable_reasons = Vec::<String>::new();
    if identity.durability == Some(AgentDurability::Persistent)
        || relations
            .durability
            .as_ref()
            .is_some_and(|d| d.durability == AgentCanonicalDurability::Persistent)
    {
        not_applicable_reasons.push("durability_not_ephemeral".into());
    }
    if relations
        .lifecycle_attachment
        .as_ref()
        .is_some_and(|a| a.attachment != AgentLifecycleAttachment::SupervisionAttached)
    {
        not_applicable_reasons.push("lifecycle_not_supervision_attached".into());
    }
    if !not_applicable_reasons.is_empty() {
        let joined = not_applicable_reasons.join(", ");
        return Ok(SafeCleanupEvaluation::NotApplicable {
            reason_code: "agent_cleanup_not_applicable",
            message: format!(
                "safe cleanup only applies to private ephemeral supervision-attached child agents ({joined})"
            ),
            unmet_conditions: not_applicable_reasons,
            recovery_hint: "retained non-ephemeral or detached agents cannot be removed via safe cleanup; keep the agent or escalate to an authorized operator".into(),
        });
    }

    let mut missing_evidence = Vec::<String>::new();
    if relations.durability.is_none() {
        missing_evidence.push("durability_evidence_missing".into());
    }
    if relations.lifecycle_attachment.is_none() {
        missing_evidence.push("lifecycle_attachment_evidence_missing".into());
    }
    for issue in &relations.issues {
        if issue.axis != AgentCanonicalRelationAxis::Supervision {
            missing_evidence.push(format!("{:?}:{:?}", issue.axis, issue.resolution));
        }
    }
    if !missing_evidence.is_empty() {
        let joined = missing_evidence.join(", ");
        return Ok(SafeCleanupEvaluation::InsufficientEvidence {
            message: format!(
                "agent_cleanup_insufficient_evidence: required identity eligibility evidence is missing or conflicting ({joined})"
            ),
            missing_evidence,
            recovery_hint: "retain the target and inspect its durability, lineage, and lifecycle attachment records before retrying".into(),
        });
    }

    if let Some(blocker) = parent_cleanup_admission_blocker_tx(tx, agent_id)? {
        return Ok(SafeCleanupEvaluation::Blocked(blocker));
    }

    // Even if child_agent_id was omitted on the parent task row (historical
    // broken link), an active delegated task still blocks safe cleanup.
    if let Some(blocker) = active_delegated_task_blocker_tx(tx, &identity, &relations)? {
        return Ok(SafeCleanupEvaluation::Blocked(blocker));
    }

    let supervision_has_issue = relations
        .issues
        .iter()
        .any(|issue| issue.axis == AgentCanonicalRelationAxis::Supervision);
    let supervision_active = relations.supervision.as_ref().is_some_and(|s| {
        matches!(
            s.state,
            AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
        )
    });
    let supervision_canonical =
        relations.sources.supervision == Some(crate::types::AgentCanonicalValueSource::Canonical);
    let supervision_normal = relations.resolution == AgentCanonicalResolution::Resolved
        && supervision_canonical
        && supervision_active
        && !supervision_has_issue;

    if !supervision_normal {
        if let Some(rejection) = verify_independent_delegation_evidence_tx(
            tx,
            &identity,
            &relations,
            expected_incarnation,
        )? {
            return Ok(rejection);
        }
    }

    Ok(SafeCleanupEvaluation::Eligible)
}

fn active_delegated_task_blocker_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    relations: &AgentCanonicalRelationsProjection,
) -> Result<Option<CleanupBlocker>> {
    let mut task_ids = BTreeSet::<&str>::new();
    if let Some(id) = identity.delegated_from_task_id.as_deref() {
        task_ids.insert(id);
    }
    if let Some(id) = relations
        .supervision
        .as_ref()
        .and_then(|s| s.delegated_from_task_id.as_deref())
    {
        task_ids.insert(id);
    }
    for task_id in task_ids {
        let active: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM tasks
                WHERE task_id = ?1 AND status IN ('queued','running','cancelling')
            )",
            [task_id],
            |row| row.get(0),
        )?;
        if active {
            return Ok(Some(CleanupBlocker::Other("inbound_invocation")));
        }
    }
    // Guard against any other active task targeting this child only in
    // payload detail when SQL `tasks.child_agent_id` is NULL. Uses idx_tasks_status.
    let active_detail_bound: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM tasks
            WHERE status IN ('queued','running','cancelling')
              AND child_agent_id IS NULL
              AND (
                  json_extract(payload_json, '$.detail.child_agent_id') = ?1
                  OR (
                      json_extract(payload_json, '$.detail.target.kind') = 'child_agent'
                      AND json_extract(payload_json, '$.detail.target.agent_id') = ?1
                  )
              )
        )",
        [&identity.agent_id],
        |row| row.get(0),
    )?;
    if active_detail_bound {
        return Ok(Some(CleanupBlocker::Other("inbound_invocation")));
    }
    Ok(None)
}

/// Cross-check persistent task, initial-input, queue, execution, and settlement
/// evidence by `(agent_id, expected_incarnation)` when canonical supervision is
/// missing, closed, or contradictory (#5526).
///
/// Supervision anomalies neither auto-reject nor auto-allow: safety must be
/// proven independently without treating `Unknown` as `NotCommitted` or
/// inferring disposability from zero turns, idle state, ended task, or
/// `blocker=null`.
fn verify_independent_delegation_evidence_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    relations: &AgentCanonicalRelationsProjection,
    expected_incarnation: u64,
) -> Result<Option<SafeCleanupEvaluation>> {
    let agent_id = &identity.agent_id;
    let insufficient = |evidence: Vec<String>, detail: &str| {
        SafeCleanupEvaluation::InsufficientEvidence {
            message: format!("agent_cleanup_insufficient_evidence: {detail}"),
            missing_evidence: evidence,
            recovery_hint: "retain the target; inspect the original delegated TaskStatus, initial_input_delivery evidence, and agent attribution before requesting cleanup".into(),
        }
    };

    // 1. Unambiguous parent attribution across identity, lineage, and supervision.
    let mut parent_candidates = BTreeSet::<&str>::new();
    if let Some(parent) = identity
        .parent_agent_id
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        parent_candidates.insert(parent);
    }
    if let Some(parent) = identity
        .lineage_parent_agent_id
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        parent_candidates.insert(parent);
    }
    if let Some(lineage) = relations.lineage.as_ref() {
        if !lineage.parent_agent_id.is_empty() {
            parent_candidates.insert(&lineage.parent_agent_id);
        }
    }
    if let Some(supervision) = relations.supervision.as_ref() {
        if !supervision.supervisor_agent_id.is_empty() {
            parent_candidates.insert(&supervision.supervisor_agent_id);
        }
    }
    if parent_candidates.is_empty() {
        return Ok(Some(insufficient(
            vec!["missing_parent_attribution".into()],
            "child identity has no unambiguous parent attribution",
        )));
    }
    if parent_candidates.len() > 1 {
        return Ok(Some(insufficient(
            vec!["conflicting_parent_attribution".into()],
            "parent attribution conflicts across identity, lineage, and supervision records",
        )));
    }
    let expected_parent = *parent_candidates.iter().next().expect("checked non-empty");

    // 2. Unambiguous delegated task ID.
    let mut task_id_candidates = BTreeSet::<String>::new();
    if let Some(id) = identity
        .delegated_from_task_id
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        task_id_candidates.insert(id.to_owned());
    }
    if let Some(id) = relations
        .supervision
        .as_ref()
        .and_then(|s| s.delegated_from_task_id.as_deref())
        .filter(|s| !s.is_empty())
    {
        task_id_candidates.insert(id.to_owned());
    }
    if task_id_candidates.len() > 1 {
        return Ok(Some(insufficient(
            vec!["conflicting_delegated_task_reference".into()],
            "delegated_from_task_id conflicts between identity and supervision records",
        )));
    }
    let delegated_task_id = if let Some(id) = task_id_candidates.into_iter().next() {
        id
    } else {
        let mut stmt = tx.prepare(
            "SELECT payload_json FROM tasks WHERE owner_agent_id = ?1 AND child_agent_id = ?2",
        )?;
        let rows = stmt.query_map(params![expected_parent, agent_id], |row| {
            row.get::<_, String>(0)
        })?;
        let mut found = Vec::new();
        for payload in rows {
            let task = decode_task_payload(&payload?)?;
            if is_new_subagent_invocation_task(&task) {
                found.push(task.id);
            }
        }
        match found.len() {
            0 => {
                return Ok(Some(insufficient(
                    vec!["missing_delegated_task_reference".into()],
                    "no durable delegated task reference exists for this child identity",
                )));
            }
            1 => found.into_iter().next().expect("checked len == 1"),
            _ => {
                return Ok(Some(insufficient(
                    vec!["ambiguous_delegated_task_attribution".into()],
                    "multiple delegated invocation tasks reference this child without a canonical task anchor",
                )));
            }
        }
    };

    // 3. Persistent task row must exist.
    let task_row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT payload_json, child_agent_id FROM tasks WHERE task_id = ?1",
            [&delegated_task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((task_payload, sql_child_agent_id)) = task_row else {
        return Ok(Some(insufficient(
            vec!["delegated_task_missing".into()],
            "persistent delegated task row is missing; cannot independently prove dispatch outcome",
        )));
    };
    let task = decode_task_payload(&task_payload)?;

    // 4. Owner and task kind verification.
    if task.agent_id != expected_parent {
        return Ok(Some(insufficient(
            vec!["conflicting_task_owner_attribution".into()],
            "delegated task owner does not match the child's parent attribution",
        )));
    }
    if !is_new_subagent_invocation_task(&task) {
        return Ok(Some(insufficient(
            vec!["delegated_task_not_child_invocation".into()],
            "delegated task is not a supervised child invocation task",
        )));
    }

    // 5. Task status check.
    if matches!(
        task.status,
        TaskStatus::Queued | TaskStatus::Running | TaskStatus::Cancelling
    ) {
        return Ok(Some(SafeCleanupEvaluation::Blocked(CleanupBlocker::Other(
            "inbound_invocation",
        ))));
    }
    if task.status == TaskStatus::Interrupted {
        return Ok(Some(insufficient(
            vec!["delegated_task_interrupted_unsettled".into()],
            "delegated task ended as interrupted without a settled dispatch outcome",
        )));
    }

    // 6. Uniqueness across identities/supervisions and binding conflict check.
    let mut claiming_children = BTreeSet::<String>::new();
    {
        let mut stmt =
            tx.prepare("SELECT agent_id FROM agent_identities WHERE delegated_from_task_id = ?1")?;
        let rows = stmt.query_map([&delegated_task_id], |row| row.get::<_, String>(0))?;
        for id in rows {
            claiming_children.insert(id?);
        }
    }
    {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT child_agent_id FROM agent_supervisions WHERE delegated_from_task_id = ?1",
        )?;
        let rows = stmt.query_map([&delegated_task_id], |row| row.get::<_, String>(0))?;
        for id in rows {
            claiming_children.insert(id?);
        }
    }
    if claiming_children.iter().any(|id| id != agent_id) {
        return Ok(Some(insufficient(
            vec!["ambiguous_delegated_task_attribution".into()],
            "delegated task is claimed by another child identity",
        )));
    }

    let detail_child_agent_id = task
        .detail
        .as_ref()
        .and_then(|d| d.get("child_agent_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target_child = task
        .target()
        .filter(|target| target.kind == TaskTargetKind::ChildAgent);
    let detail_incarnation = target_child
        .as_ref()
        .and_then(|t| t.incarnation)
        .or_else(|| {
            task.detail
                .as_ref()
                .and_then(|d| d.get("target_identity_incarnation"))
                .and_then(serde_json::Value::as_u64)
        });
    let prior_judgment: Option<InitialInputDeliveryJudgment> = task
        .detail
        .as_ref()
        .and_then(|d| d.get("initial_input_delivery"))
        .and_then(|value| serde_json::from_value(value.clone()).ok());

    for bound_child in [
        sql_child_agent_id.as_deref(),
        detail_child_agent_id,
        target_child.as_ref().map(|t| t.agent_id.as_str()),
        prior_judgment
            .as_ref()
            .and_then(|j| j.child_agent_id.as_deref()),
    ]
    .into_iter()
    .flatten()
    {
        if bound_child != agent_id {
            return Ok(Some(insufficient(
                vec!["conflicting_child_task_binding".into()],
                "delegated task binds a different child identity",
            )));
        }
    }
    for bound_incarnation in [
        detail_incarnation,
        prior_judgment.as_ref().and_then(|j| j.child_incarnation),
    ]
    .into_iter()
    .flatten()
    {
        if bound_incarnation != expected_incarnation {
            return Ok(Some(insufficient(
                vec!["conflicting_child_incarnation_binding".into()],
                "delegated task binds a different child incarnation",
            )));
        }
    }

    // Any other interrupted inbound task targeting this child is unsettled.
    let other_interrupted: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM tasks
            WHERE child_agent_id = ?1 AND task_id != ?2 AND status = 'interrupted'
        )",
        params![agent_id, &delegated_task_id],
        |row| row.get(0),
    )?;
    if other_interrupted {
        return Ok(Some(insufficient(
            vec!["other_inbound_task_interrupted".into()],
            "another inbound task targeting this child ended as interrupted",
        )));
    }

    let task_bound_to_child = sql_child_agent_id.as_deref() == Some(agent_id.as_str())
        || detail_child_agent_id == Some(agent_id.as_str())
        || target_child
            .as_ref()
            .is_some_and(|t| t.agent_id == *agent_id);

    // 7. Cross-check initial input, queue, execution, and settlement evidence.
    let judgment = evaluate_initial_input_delivery_conn(
        tx,
        &task,
        &InitialInputJudgmentContext::for_task_status(&task),
    )?;
    let judgment_matches_target = judgment.child_agent_id.as_deref() == Some(agent_id.as_str())
        && judgment.child_incarnation == Some(expected_incarnation);

    if task_bound_to_child {
        match task.status {
            TaskStatus::Completed => {
                if judgment.state == InitialInputCommitState::Committed && judgment_matches_target {
                    return Ok(None);
                }
                return Ok(Some(insufficient(
                    vec![format!("initial_input_evidence_unconfirmed:{}", judgment.reason)],
                    "completed delegated task lacks confirmed initial-input commit evidence for this child incarnation",
                )));
            }
            TaskStatus::Failed | TaskStatus::Cancelled => {
                if judgment.state == InitialInputCommitState::Committed && judgment_matches_target {
                    return Ok(None);
                }
                if judgment.state == InitialInputCommitState::NotCommitted
                    && judgment_matches_target
                {
                    if prove_no_initial_input_ever_committed_tx(tx, agent_id, &task)? {
                        return Ok(None);
                    }
                    return Ok(Some(insufficient(
                        vec!["initial_input_not_proven_uncommitted".into()],
                        "prior not_committed judgment cannot override subsequent input, turn, or pruned-history evidence",
                    )));
                }
                if judgment.state == InitialInputCommitState::Unknown
                    && prior_judgment.is_none()
                    && judgment.reason == "unconfirmed_not_committed_without_durable_evidence"
                    && prove_no_initial_input_ever_committed_tx(tx, agent_id, &task)?
                {
                    return Ok(None);
                }
                return Ok(Some(insufficient(
                    vec![format!("initial_input_evidence_unconfirmed:{}", judgment.reason)],
                    "failed or cancelled delegated task lacks sufficient durable initial-input evidence",
                )));
            }
            _ => unreachable!("active and interrupted statuses handled above"),
        }
    }

    // Historical unbound delegated task (missing child_agent_id binding):
    // only provably uncommitted failed/cancelled dispatches may pass.
    if task.status == TaskStatus::Completed {
        return Ok(Some(insufficient(
            vec!["delegated_task_missing_child_binding".into()],
            "completed delegated task has no child binding; attribution is incomplete",
        )));
    }
    if prior_judgment
        .as_ref()
        .is_some_and(|prior| prior.state != InitialInputCommitState::NotCommitted)
    {
        return Ok(Some(insufficient(
            vec![format!(
                "initial_input_evidence_unconfirmed:{}",
                judgment.reason
            )],
            "delegated task carries non-negative initial-input evidence without a child binding",
        )));
    }
    let negative_commit_allowed = (judgment.state == InitialInputCommitState::NotCommitted
        && judgment_matches_target)
        || (judgment.state == InitialInputCommitState::Unknown
            && prior_judgment.is_none()
            && judgment.reason == "unconfirmed_not_committed_without_durable_evidence");
    if negative_commit_allowed && prove_no_initial_input_ever_committed_tx(tx, agent_id, &task)? {
        return Ok(None);
    }
    Ok(Some(insufficient(
        vec!["initial_input_not_proven_uncommitted".into()],
        "unbound failed dispatch cannot be independently proven to have never committed initial input",
    )))
}

/// Positive cross-table proof that NO initial input, message, queue entry,
/// turn (including pruned turns), delivery, execution attempt, settlement, or
/// task was ever committed for this active child incarnation.
///
/// Crucially checks monotonic `runtime_sequences(domain='message')` and
/// `turn_records` (including `content_deleted_at IS NOT NULL`) so pruned
/// history can never masquerade as never-committed input.
fn prove_no_initial_input_ever_committed_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    task: &TaskRecord,
) -> Result<bool> {
    let has_bound_source = task.detail.as_ref().is_some_and(|detail| {
        detail
            .get("source_message_id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            || detail
                .get("source_turn_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
    });
    if has_bound_source {
        return Ok(false);
    }

    let Some(state_payload): Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?
    else {
        return Ok(false);
    };
    let state: AgentState = serde_json::from_str(&state_payload)?;
    if state.turn_index != 0 || state.last_turn_terminal.is_some() {
        return Ok(false);
    }

    let message_sequence: Option<i64> = tx
        .query_row(
            "SELECT last_value FROM runtime_sequences WHERE domain = ?1 AND scope_key = ?2",
            params![MESSAGE_SEQUENCE_DOMAIN, agent_sequence_scope(agent_id)],
            |row| row.get(0),
        )
        .optional()?;
    if message_sequence.is_some_and(|seq| seq > 0) {
        return Ok(false);
    }

    for sql in [
        "SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id = ?1)",
        "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id = ?1)",
        "SELECT EXISTS(SELECT 1 FROM turn_records WHERE agent_id = ?1)",
        "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE target_agent_id = ?1)",
        "SELECT EXISTS(SELECT 1 FROM execution_protocol_attempts WHERE agent_id = ?1)",
        "SELECT EXISTS(SELECT 1 FROM task_result_settlements WHERE agent_id = ?1)",
    ] {
        let present: bool = tx.query_row(sql, [agent_id], |row| row.get(0))?;
        if present {
            return Ok(false);
        }
    }
    let other_task_exists: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM tasks
            WHERE (owner_agent_id = ?1 OR child_agent_id = ?1)
              AND task_id != ?2
        )",
        params![agent_id, &task.id],
        |row| row.get(0),
    )?;
    if other_task_exists {
        return Ok(false);
    }
    Ok(true)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
