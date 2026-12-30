//! Owner-held joint recovery prepares only the original qualified Task namespace.
//! Old receipt selectors select current Task facts; they never authorize adoption.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{ensure, Context, Result};
use rusqlite::{OptionalExtension, Transaction};

use super::{context_inputs::ContextDurableRead, task_snapshot};
use crate::{
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey, InputEvidenceScope},
        resident_task::{
            CanonicalTaskFact, CapturedTasks, ResidentTaskDomain, TaskCaptureRequest, TaskFamily,
            TaskKey, TaskResultDependencyRelation,
        },
    },
    types::{AgentState, MessageEnvelope, MessageKind, MessageOrigin},
};

pub(crate) struct PreparedTaskDomains {
    pub resident: Arc<ResidentTaskDomain>,
    pub input_roots: BTreeSet<InputEvidenceKey>,
    pub work_roots: BTreeSet<String>,
    _result_dependencies: Vec<task_snapshot::PreparedTaskResultDependency>,
}

/// An advisory reader result, usable only after the original recovery writer
/// rechecks the exact positive receipt and its original attempt.
pub(crate) struct TaskRecoveryCandidate {
    candidate: task_snapshot::preparation::TaskPreparationCandidate,
    qualification: task_snapshot::preparation::TaskRecoveryQualification,
    request: task_snapshot::TaskDomainLoadRequest,
    current_task_keys: BTreeSet<TaskKey>,
    result_sources: BTreeMap<String, Option<String>>,
    result_dependencies: Vec<task_snapshot::PreparedTaskResultDependency>,
}

struct RecoveryRequest {
    request: task_snapshot::TaskDomainLoadRequest,
    current_task_keys: BTreeSet<TaskKey>,
    result_sources: BTreeMap<String, Option<String>>,
    result_dependencies: Vec<task_snapshot::PreparedTaskResultDependency>,
}

pub(crate) fn prepare_task_recovery_candidate_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    selectors: &TaskCaptureRequest,
    pending: &[MessageEnvelope],
    record_limit: usize,
    byte_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
) -> Result<TaskRecoveryCandidate> {
    let RecoveryRequest {
        request,
        current_task_keys,
        result_sources,
        result_dependencies,
    } = recovery_candidate_request_tx(
        tx,
        scope,
        state,
        selectors,
        pending,
        record_limit,
        byte_limit,
        budget,
        query,
        None,
    )?;
    let candidate =
        task_snapshot::prepare_task_candidate_tx(tx, scope, state, &request, budget)?
            .context("Task receipt recovery reader gate: domain not initialized before Ready")?;
    let qualification = task_snapshot::preparation::prepare_recovery_task_qualification_tx(
        tx, scope, &candidate, &request, budget,
    )?;
    Ok(TaskRecoveryCandidate {
        candidate,
        qualification,
        request,
        current_task_keys,
        result_sources,
        result_dependencies,
    })
}

pub(crate) fn commit_task_recovery_candidate_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    selectors: &TaskCaptureRequest,
    pending: &[MessageEnvelope],
    record_limit: usize,
    byte_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
    candidate: TaskRecoveryCandidate,
) -> Result<PreparedTaskDomains> {
    let RecoveryRequest {
        request,
        current_task_keys,
        result_sources,
        ..
    } = recovery_candidate_request_tx(
        tx,
        scope,
        state,
        selectors,
        pending,
        record_limit,
        byte_limit,
        budget,
        query,
        Some(&candidate),
    )?;
    ensure!(
        request.capture.required_keys == candidate.request.capture.required_keys
            && request.capture.include_active == candidate.request.capture.include_active
            && request.capture.include_unsettled == candidate.request.capture.include_unsettled
            && request.capture.terminal_limit == candidate.request.capture.terminal_limit
            && request.query == candidate.request.query
            && current_task_keys == candidate.current_task_keys
            && result_sources == candidate.result_sources,
        task_snapshot::TaskPreparationCandidateStale("recovery current selectors")
    );
    let snapshot = task_snapshot::preparation::commit_recovery_task_candidate_tx(
        tx,
        scope,
        candidate.candidate,
        candidate.qualification,
        &request,
        budget,
    )?;
    for dependency in &candidate.result_dependencies {
        ensure!(
            snapshot
                .resident
                .coverage()
                .result_dependencies
                .get(&dependency.observation.result.key.id)
                == Some(&dependency.observation),
            task_snapshot::TaskPreparationCandidateStale("recovery pending Result relation")
        );
    }
    let (input_roots, work_roots) = current_dependencies(&snapshot.resident, current_task_keys)?;
    Ok(PreparedTaskDomains {
        resident: Arc::new(snapshot.resident),
        input_roots,
        work_roots,
        _result_dependencies: candidate.result_dependencies,
    })
}

/// Result bodies are acquired only by the reader. The final writer repeats the
/// unique Message/result lookup and retains the reader's qualified relation.
fn recovery_candidate_request_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    selectors: &TaskCaptureRequest,
    pending: &[MessageEnvelope],
    record_limit: usize,
    byte_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
    prepared: Option<&TaskRecoveryCandidate>,
) -> Result<RecoveryRequest> {
    ensure!(
        selectors.recovery_source_ids.is_empty(),
        "Task receipt recovery reader gate: scheduler recovery sources require frozen Wait/replay qualification"
    );
    let mut capture = selectors.clone();
    capture.required_keys = match prepared {
        Some(prepared) => task_snapshot::preparation::qualified_recovery_selectors_tx(
            tx,
            scope,
            &capture.required_keys,
            &prepared.candidate,
        )?,
        None => {
            task_snapshot::qualified_task_recovery_selectors_tx(tx, scope, &capture.required_keys)?
        }
    };
    if let Some(query) = query {
        // Historical cleanup IDs are filtered; a live query is strict even
        // outside active metadata and the bounded terminal window.
        capture
            .required_keys
            .extend(query.required_keys.iter().cloned());
        capture.required_keys.extend(
            query
                .output_task_ids
                .iter()
                .map(|id| TaskKey::new(TaskFamily::Task, id)),
        );
    }
    let mut current = BTreeSet::new();
    let mut result_sources = BTreeMap::new();
    let mut result_dependencies = Vec::new();
    let relation_request = task_snapshot::TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: TaskCaptureRequest::current(),
        record_limit,
        byte_limit,
    };
    for message in pending {
        ensure!(
            message.agent_id == scope.agent_id,
            "Task recovery pending scope differs"
        );
        if matches!(
            message.kind,
            MessageKind::TaskResult | MessageKind::TaskStatus
        ) {
            if let MessageOrigin::Task { task_id } = &message.origin {
                if message.task_id.as_deref() == Some(task_id.as_str()) {
                    let acquired = if message.kind == MessageKind::TaskResult && prepared.is_none()
                    {
                        task_snapshot::prepare_pending_task_result_dependency_tx(
                            tx,
                            scope,
                            &message.id,
                            task_id,
                            &relation_request,
                            budget,
                        )?
                    } else {
                        None
                    };
                    let dependency = if message.kind == MessageKind::TaskResult {
                        if let Some(prepared) = prepared {
                            let result_id = current_result_id_tx(tx, scope, &message.id)?;
                            ensure!(
                                prepared.result_sources.get(&message.id) == Some(&result_id),
                                task_snapshot::TaskPreparationCandidateStale(
                                    "recovery pending Result address"
                                )
                            );
                            result_sources.insert(message.id.clone(), result_id.clone());
                            result_id
                                .as_ref()
                                .map(|id| {
                                    prepared
                                        .result_dependencies
                                        .iter()
                                        .find(|dependency| {
                                            dependency.observation.result.key.id == *id
                                        })
                                        .context("Task recovery Result observation missing")
                                })
                                .transpose()?
                        } else {
                            result_sources.insert(
                                message.id.clone(),
                                acquired
                                    .as_ref()
                                    .map(|dependency| dependency.observation.result.key.id.clone()),
                            );
                            acquired.as_ref()
                        }
                    } else {
                        None
                    };
                    match dependency {
                        Some(dependency) => {
                            current.insert(dependency.observation.result.key.clone());
                            if matches!(
                                &dependency.observation.relation,
                                TaskResultDependencyRelation::QualifiedCurrent { .. }
                            ) {
                                current.insert(TaskKey::new(TaskFamily::Task, task_id));
                            }
                        }
                        None => {
                            current.insert(TaskKey::new(TaskFamily::Task, task_id));
                        }
                    }
                    if let Some(acquired) = acquired {
                        result_dependencies.push(acquired);
                    }
                }
            }
        }
    }
    if let Some(binding) = &state.current_execution_binding {
        if let Some((id, agent, kind, payload_id, payload_agent, task_id, origin_task)) =
            current_source_header_tx(tx, &binding.source_message_id)?
        {
            ensure!(
                id == binding.source_message_id
                    && agent == scope.agent_id
                    && payload_id.as_deref() == Some(id.as_str())
                    && payload_agent.as_deref() == Some(agent.as_str()),
                "current Task binding source normalized scope differs"
            );
            if matches!(kind.as_str(), "task_result" | "task_status") {
                if let Some(task_id) =
                    origin_task.filter(|id| task_id.as_deref() == Some(id.as_str()))
                {
                    current.insert(TaskKey::new(TaskFamily::Task, task_id));
                }
            }
        } else if !is_pruned_deleted_turn_binding_tx(tx, scope, state, binding)? {
            anyhow::bail!("current Task binding source is missing");
        }
    }
    capture.required_keys.extend(current.iter().cloned());
    Ok(RecoveryRequest {
        request: task_snapshot::TaskDomainLoadRequest {
            recovery_at: None,
            query: query.cloned().unwrap_or_default(),
            capture,
            record_limit,
            byte_limit,
        },
        current_task_keys: current,
        result_sources,
        result_dependencies,
    })
}

fn current_result_id_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    source: &str,
) -> Result<Option<String>> {
    tx.query_row(
        "SELECT result_identity FROM task_result_settlements WHERE agent_id=?1 AND message_id=?2",
        rusqlite::params![scope.agent_id, source],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

type TaskSourceHeader = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn current_source_header_tx(
    tx: &Transaction<'_>,
    source_id: &str,
) -> Result<Option<TaskSourceHeader>> {
    tx.query_row(
        "SELECT message_id,agent_id,kind,json_extract(payload_json,'$.id'),json_extract(payload_json,'$.agent_id'),json_extract(payload_json,'$.task_id'),CASE WHEN json_extract(payload_json,'$.origin.kind')='task' THEN json_extract(payload_json,'$.origin.task_id') END FROM messages WHERE message_id=?1",
        [source_id],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)),
    ).optional().map_err(Into::into)
}

/// Canonical proof that an idle terminal binding's source message was removed
/// by turn-content deletion (for pre-fix databases that retained the binding).
fn is_pruned_deleted_turn_binding_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    binding: &crate::types::WorkItemExecutionBinding,
) -> Result<bool> {
    if state.current_run_id.is_some() {
        return Ok(false);
    }
    let deleted_terminal_turn: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM turn_records
            WHERE agent_id = ?1
              AND turn_id = ?2
              AND terminal_kind IS NOT NULL
              AND content_deleted_at IS NOT NULL
         )",
        rusqlite::params![scope.agent_id, binding.turn_id],
        |row| row.get(0),
    )?;
    if !deleted_terminal_turn {
        return Ok(false);
    }
    let pruned_message: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM input_evidence_prune_tombstones
            WHERE agent_id = ?1
              AND identity_incarnation = ?2
              AND family = 'message'
              AND record_id = ?3
         )",
        rusqlite::params![
            scope.agent_id,
            scope.identity_incarnation,
            binding.source_message_id
        ],
        |row| row.get(0),
    )?;
    if !pruned_message {
        return Ok(false);
    }
    let unfinished_checkpoint: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM dispatch_memory_checkpoints
            WHERE agent_id = ?1
              AND identity_incarnation = ?2
              AND turn_id = ?3
              AND state <> 'done'
         )",
        rusqlite::params![scope.agent_id, scope.identity_incarnation, binding.turn_id],
        |row| row.get(0),
    )?;
    Ok(!unfinished_checkpoint)
}

pub(crate) fn prepare_bootstrap_task_domains_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    selectors: &TaskCaptureRequest,
    pending: &[MessageEnvelope],
    record_limit: usize,
    byte_limit: usize,
    budget: &InputEvidenceBudgetLedger,
) -> Result<PreparedTaskDomains> {
    prepare(
        tx,
        scope,
        state,
        selectors,
        pending,
        record_limit,
        byte_limit,
        budget,
        false,
        None,
    )
}

/// Only an original positive receipt or exclusive startup owner calls this entry.
/// The underlying R1 loader accepts same-incarnation Active|Deleting, not new work.
#[cfg(test)]
pub(crate) fn prepare_original_task_domains_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    selectors: &TaskCaptureRequest,
    pending: &[MessageEnvelope],
    record_limit: usize,
    byte_limit: usize,
    budget: &InputEvidenceBudgetLedger,
) -> Result<PreparedTaskDomains> {
    prepare(
        tx,
        scope,
        state,
        selectors,
        pending,
        record_limit,
        byte_limit,
        budget,
        true,
        None,
    )
}

pub(crate) fn prepare_original_task_domains_with_queries_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    selectors: &TaskCaptureRequest,
    pending: &[MessageEnvelope],
    record_limit: usize,
    byte_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
) -> Result<PreparedTaskDomains> {
    prepare(
        tx,
        scope,
        state,
        selectors,
        pending,
        record_limit,
        byte_limit,
        budget,
        true,
        query,
    )
}

fn prepare(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    selectors: &TaskCaptureRequest,
    pending: &[MessageEnvelope],
    record_limit: usize,
    byte_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    original: bool,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
) -> Result<PreparedTaskDomains> {
    let facts = ContextDurableRead::new(tx, &scope.agent_id).scope_facts()?;
    ensure!(
        facts.state.as_deref() == Some(state) && facts.control_revision.is_some(),
        "joint Task preparation State differs from its original view"
    );
    let mut capture = selectors.clone();
    capture.required_keys =
        task_snapshot::qualified_task_recovery_selectors_tx(tx, scope, &capture.required_keys)?;
    let relation_request = task_snapshot::TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: TaskCaptureRequest::current(),
        record_limit,
        byte_limit,
    };
    let mut current_task_keys = BTreeSet::new();
    let mut result_dependencies = Vec::new();
    for message in pending {
        ensure!(
            message.agent_id == scope.agent_id,
            "joint Task pending scope differs"
        );
        if matches!(
            message.kind,
            MessageKind::TaskResult | MessageKind::TaskStatus
        ) {
            if let MessageOrigin::Task { task_id } = &message.origin {
                // Malformed origin/task pairs still reach canonical authority.
                if message.task_id.as_deref() == Some(task_id.as_str()) {
                    let observed = if message.kind == MessageKind::TaskResult {
                        task_snapshot::prepare_pending_task_result_dependency_tx(
                            tx,
                            scope,
                            &message.id,
                            task_id,
                            &relation_request,
                            budget,
                        )?
                    } else {
                        None
                    };
                    match observed {
                        Some(dependency) => {
                            current_task_keys.insert(dependency.observation.result.key.clone());
                            if matches!(
                                &dependency.observation.relation,
                                TaskResultDependencyRelation::QualifiedCurrent { .. }
                            ) {
                                current_task_keys.insert(TaskKey::new(TaskFamily::Task, task_id));
                            }
                            result_dependencies.push(dependency);
                        }
                        // No settlement is not an Invalid relation or Task absence.
                        // Preserve the original independent current Task request.
                        None => {
                            current_task_keys.insert(TaskKey::new(TaskFamily::Task, task_id));
                        }
                    }
                }
            }
        }
    }
    if let Some(binding) = &state.current_execution_binding {
        // Metadata only. Input preparation independently validates the complete
        // original Message/body/assignment and current execution relation.
        if let Some((id, agent, kind, payload_id, payload_agent, task_id, origin_task)) =
            current_source_header_tx(tx, &binding.source_message_id)?
        {
            ensure!(
                id == binding.source_message_id
                    && agent == scope.agent_id
                    && payload_id.as_deref() == Some(id.as_str())
                    && payload_agent.as_deref() == Some(agent.as_str()),
                "current Task binding source normalized scope differs"
            );
            if matches!(kind.as_str(), "task_result" | "task_status") {
                if let Some(origin_task) = origin_task {
                    if task_id.as_deref() == Some(origin_task.as_str()) {
                        current_task_keys.insert(TaskKey::new(TaskFamily::Task, origin_task));
                    }
                }
            }
        } else if !is_pruned_deleted_turn_binding_tx(tx, scope, state, binding)? {
            anyhow::bail!("current Task binding source is missing");
        }
    }
    // The selected Result carries its exact predicate observation. Only a
    // QualifiedCurrent relation follows Task body; an independently bound Task
    // above remains strict regardless of the pending Result's observation.
    capture
        .required_keys
        .extend(current_task_keys.iter().cloned());
    let request = task_snapshot::TaskDomainLoadRequest {
        recovery_at: None,
        query: query.cloned().unwrap_or_default(),
        capture,
        record_limit,
        byte_limit,
    };
    let prepared = if original {
        task_snapshot::prepare_original_task_recovery_snapshot_with_budget_tx(
            tx, scope, &request, budget,
        )?
    } else {
        task_snapshot::prepare_task_domain_snapshot_with_budget_tx(tx, scope, &request, budget)?
    }
    .require_current()?;
    ensure!(
        prepared.facts.identity == facts.identity
            && prepared.facts.state == facts.state
            && prepared.facts.control_revision == facts.control_revision,
        "joint Task domains were prepared from different canonical facts"
    );
    let resident = Arc::new(prepared.resident);
    for dependency in &result_dependencies {
        ensure!(
            resident
                .coverage()
                .result_dependencies
                .get(&dependency.observation.result.key.id)
                == Some(&dependency.observation),
            "joint Result predicate differs from its original view"
        );
    }
    let (input_roots, work_roots) = current_dependencies(&resident, current_task_keys)?;
    Ok(PreparedTaskDomains {
        resident,
        input_roots,
        work_roots,
        _result_dependencies: result_dependencies,
    })
}

#[cfg(all(test, holon_lib_test_shard = "d", unix))]
pub(crate) fn current_input_dependencies_for_published_tasks(
    tasks: &ResidentTaskDomain,
) -> Result<BTreeSet<InputEvidenceKey>> {
    current_dependencies(tasks, Default::default()).map(|(inputs, _)| inputs)
}

fn current_dependencies(
    tasks: &ResidentTaskDomain,
    binding_tasks: BTreeSet<TaskKey>,
) -> Result<(BTreeSet<InputEvidenceKey>, BTreeSet<String>)> {
    let mut request = TaskCaptureRequest::current();
    request.terminal_limit = 0;
    request.required_keys = binding_tasks.clone();
    let current = tasks.capture(&request)?;
    let mut inputs = BTreeSet::new();
    let mut works = BTreeSet::new();
    visit_current_dependencies(&current, &binding_tasks, |family, id| {
        match family {
            Some(family) => {
                inputs.insert(InputEvidenceKey::new(family, id));
            }
            None => {
                works.insert(id.to_owned());
            }
        }
        Ok(())
    })?;
    Ok((inputs, works))
}

fn visit_current_dependencies(
    current: &CapturedTasks,
    binding_tasks: &BTreeSet<TaskKey>,
    mut visit: impl FnMut(Option<InputEvidenceFamily>, &str) -> Result<()>,
) -> Result<()> {
    for record in &current.records {
        match &record.fact {
            CanonicalTaskFact::Task(task)
                if current.coverage.active_task_ids.contains(&task.id)
                    || binding_tasks.contains(&record.locator.key) =>
            {
                if let Some(id) = &task.parent_message_id {
                    visit(Some(InputEvidenceFamily::Message), id)?;
                }
                let metadata = current
                    .coverage
                    .task_metadata
                    .get(&task.id)
                    .context("current Task has no complete metadata")?;
                if let Some(fence) = &metadata.rejoin {
                    if let Some(parent) = fence.source.parent_turn_id() {
                        visit(Some(InputEvidenceFamily::Turn), parent)?;
                    }
                }
                if let Some(id) = task.effective_work_item_id() {
                    visit(None, id)?;
                }
            }
            CanonicalTaskFact::ResultSettlement(result)
                if current
                    .coverage
                    .unsettled_result_ids
                    .contains(&result.result_identity)
                    || binding_tasks.contains(&record.locator.key) =>
            {
                visit(Some(InputEvidenceFamily::Message), &result.message_id)?;
                if matches!(
                    &current.result_dependency(&result.result_identity)?.relation,
                    TaskResultDependencyRelation::QualifiedCurrent { .. }
                ) {
                    if let Some(parent) = result.source.parent_turn_id() {
                        visit(Some(InputEvidenceFamily::Turn), parent)?;
                    }
                    if let Some(id) = &result.work_item_id {
                        visit(None, id)?;
                    }
                }
                let metadata = current
                    .coverage
                    .result_metadata
                    .get(&result.result_identity)
                    .context("current Task result has no complete metadata")?;
                if let Some(id) = &metadata.reply_message_id {
                    visit(Some(InputEvidenceFamily::Message), id)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b"))]
#[cfg(test)]
#[path = "task_recovery_tests.rs"]
mod tests;
