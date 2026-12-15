use super::validate_member_for_load;
use super::*;
use crate::runtime_db::task_result_settlement::{
    TaskResultSettlementRecord, TaskResultSettlementState,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum TaskLoadMode {
    LoadOnly,
    Preflight,
    Publish,
}

#[cfg(test)]
pub(crate) fn prepare_task_domain_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
) -> Result<TaskBootstrapSnapshot> {
    load(
        tx,
        scope,
        request,
        TaskLoadMode::Publish,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        None,
    )
}
#[cfg(test)]
pub(crate) fn load_task_domain_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
) -> Result<TaskBootstrapSnapshot> {
    load(
        tx,
        scope,
        request,
        TaskLoadMode::LoadOnly,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        None,
    )
}
pub(super) fn preflight_original(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
) -> Result<TaskBootstrapSnapshot> {
    load(tx, scope, request, TaskLoadMode::Preflight, liveness, None)
}

pub(super) fn publish_original(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
) -> Result<TaskBootstrapSnapshot> {
    load(tx, scope, request, TaskLoadMode::Publish, liveness, None)
}

/// The original writer preflights the same namespace without writing aliases.
pub(super) fn preflight_original_with_budget(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<TaskBootstrapSnapshot> {
    load_selected(
        tx,
        scope,
        request,
        TaskLoadMode::Preflight,
        liveness,
        Some(budget),
        None,
        None,
    )
}

/// Production read-preparation.
pub(crate) fn prepare_task_domain_snapshot_with_budget_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<TaskBootstrapSnapshot> {
    load(
        tx,
        scope,
        request,
        TaskLoadMode::Publish,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        Some(budget),
    )
}

#[cfg(test)]
pub(crate) fn load_task_domain_snapshot_with_budget_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<TaskBootstrapSnapshot> {
    load(
        tx,
        scope,
        request,
        TaskLoadMode::LoadOnly,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        Some(budget),
    )
}

/// A finite read reuses its unchanged transaction's already qualified scope
/// without replacing published coverage.
pub(crate) fn preflight_named_task_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    read: &super::super::context_inputs::ContextScopeRead<'_>,
) -> Result<TaskBootstrapSnapshot> {
    load_selected_with_scope(
        tx,
        scope,
        request,
        TaskLoadMode::Preflight,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        Some(budget),
        None,
        None,
        Some(read),
        None,
    )
}

/// The original positive receipt / admitted owner preserves its Deleting scope.
pub(crate) fn prepare_original_task_recovery_snapshot_with_budget_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<TaskBootstrapSnapshot> {
    load(
        tx,
        scope,
        request,
        TaskLoadMode::Publish,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOrDeletingRecovery,
        Some(budget),
    )
}

fn load(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    mode: TaskLoadMode,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    budget: Option<&crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger>,
) -> Result<TaskBootstrapSnapshot> {
    load_selected(tx, scope, request, mode, liveness, budget, None, None)
}

pub(super) fn publish_with_stop_result_observation(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    budget: Option<&crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger>,
    inserted: Option<&crate::runtime_db::task_stop::TaskStopInsertedObservation<'_, '_>>,
    result: Option<&crate::runtime_db::task_stop::TaskStopResultObservation<'_, '_>>,
) -> Result<TaskBootstrapSnapshot> {
    load_selected(
        tx,
        scope,
        request,
        TaskLoadMode::Publish,
        liveness,
        budget,
        inserted,
        result,
    )
}

/// Compatibility name for focused selector tests; current policy always observes heads.
#[cfg(test)]
pub(crate) fn prepare_task_output_snapshot_with_budget_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<TaskBootstrapSnapshot> {
    prepare_task_domain_snapshot_with_budget_tx(tx, scope, request, budget)
}

#[allow(clippy::too_many_arguments)]
fn load_selected(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    mode: TaskLoadMode,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    budget: Option<&crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger>,
    inserted: Option<&crate::runtime_db::task_stop::TaskStopInsertedObservation<'_, '_>>,
    result: Option<&crate::runtime_db::task_stop::TaskStopResultObservation<'_, '_>>,
) -> Result<TaskBootstrapSnapshot> {
    load_selected_with_scope(
        tx, scope, request, mode, liveness, budget, inserted, result, None, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn load_selected_with_scope(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    mode: TaskLoadMode,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    budget: Option<&crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger>,
    inserted: Option<&crate::runtime_db::task_stop::TaskStopInsertedObservation<'_, '_>>,
    result: Option<&crate::runtime_db::task_stop::TaskStopResultObservation<'_, '_>>,
    read: Option<&super::super::context_inputs::ContextScopeRead<'_>>,
    mut qualification: Option<&mut super::preparation::CandidateQualification>,
) -> Result<TaskBootstrapSnapshot> {
    #[cfg(all(test, holon_lib_test_shard = "a"))]
    super::test_probe::record_load();
    let _load = crate::diagnostics::attribution::TASK_DOMAIN_LOAD.start();
    let facts = match read {
        Some(read) => {
            read.validate(tx, scope)?;
            ensure!(
                read.facts()
                    .identity
                    .as_ref()
                    .is_some_and(|identity| identity.status == AgentRegistryStatus::Active),
                "Task observation retired"
            );
            Some(read.facts().clone())
        }
        None => scope_facts(tx, scope, liveness)?,
    };
    let Some(facts) = facts else {
        return Ok(TaskBootstrapSnapshot::Retired {
            scope: scope.clone(),
        });
    };
    ensure!(
        request.capture.terminal_limit <= TASK_TERMINAL_WINDOW,
        "Task terminal request exceeds fixed maximum"
    );
    let seed = binding(tx, scope)?;
    let mut previous = current_coverage(tx, scope)?;
    let revision = previous.as_ref().map_or(1, |c| c.revision);
    // Named reads never publish coverage; only load their requested namespaces.
    // Bootstrap and finalization still install complete current metadata.
    let active_complete = read.is_none() || request.capture.include_active;
    let unsettled_complete = read.is_none() || request.capture.include_unsettled;
    let active = if active_complete {
        namespace_ids(
            tx,
            scope,
            TaskFamily::Task,
            "c.status IN ('queued','running','cancelling')",
            None,
        )?
    } else {
        Vec::new()
    };
    // CallerAdmitted + still Open is part of complete metadata, not omitted here.
    let unsettled = if unsettled_complete {
        namespace_ids(
            tx,
            scope,
            TaskFamily::ResultSettlement,
            "c.state!='settled'",
            None,
        )?
    } else {
        Vec::new()
    };
    let mut terminal = namespace_ids(
        tx,
        scope,
        TaskFamily::Task,
        "c.status NOT IN ('queued','running','cancelling')",
        Some(request.capture.terminal_limit + 1),
    )?;
    let exhaustive = terminal.len() <= request.capture.terminal_limit;
    terminal.truncate(request.capture.terminal_limit);
    let query_coverage = query_relations::observe_tx(tx, scope, &request.query)?;
    let mut keys = request.capture.required_keys.clone();
    keys.extend(
        query_coverage
            .all_selected_task_ids()
            .map(|id| TaskKey::new(TaskFamily::Task, id)),
    );
    keys.extend(active.iter().map(|id| TaskKey::new(TaskFamily::Task, id)));
    keys.extend(
        unsettled
            .iter()
            .map(|id| TaskKey::new(TaskFamily::ResultSettlement, id)),
    );
    keys.extend(terminal.iter().map(|id| TaskKey::new(TaskFamily::Task, id)));
    let mut stored = BTreeMap::new();
    let mut observations = BTreeMap::new();
    let mut result_dependencies = BTreeMap::new();
    let mut pending: Vec<_> = keys.iter().cloned().collect();
    while let Some(key) = pending.pop() {
        if observations.contains_key(&key) {
            continue;
        }
        let observed = publication(tx, scope, &key)?;
        let item = if observed.is_some_and(|p| p.availability == TaskAvailability::Present) {
            let stored = stored_on(tx, &scope.agent_id, &key).map_err(|error| {
                if key.family == TaskFamily::Task
                    && error.downcast_ref::<TaskProjectionConflict>().is_some()
                {
                    use crate::runtime_db::input_evidence_snapshot::{
                        ConstructorQuarantineSource, ScopedConstructorFailure,
                    };
                    // Present above proved exact publication in this snapshot.
                    error.context(ScopedConstructorFailure::for_scope(
                        scope,
                        ConstructorQuarantineSource::TaskProjectionConflict,
                    ))
                } else {
                    error
                }
            })?;
            Some(stored.context("qualified Task body missing")?)
        } else {
            None
        };
        match item {
            Some(item) => {
                validate_member_for_load(tx, scope, seed.as_deref(), &key, &item)?;
                let related_task = if matches!(item.fact, CanonicalTaskFact::ResultSettlement(_)) {
                    let observation = result_relation::observe_result_dependency_tx(
                        tx,
                        scope,
                        seed.as_deref(),
                        &item,
                        true,
                    )?;
                    let related = match &observation.relation {
                        TaskResultDependencyRelation::QualifiedCurrent { task } => {
                            Some(task.key.clone())
                        }
                        TaskResultDependencyRelation::Invalid { .. } => None,
                    };
                    result_dependencies.insert(key.id.clone(), observation);
                    related
                } else {
                    None
                };
                if let Some(related) = related_task {
                    if keys.insert(related.clone()) {
                        pending.push(related);
                    }
                }
                // A qualified Task's finite result reverse index includes every qualified state.
                if key.family == TaskFamily::Task {
                    for id in namespace_ids(
                        tx,
                        scope,
                        TaskFamily::ResultSettlement,
                        &format!("c.task_id={}", sql_text(&key.id)),
                        None,
                    )? {
                        let related = TaskKey::new(TaskFamily::ResultSettlement, id);
                        if keys.insert(related.clone()) {
                            pending.push(related);
                        }
                    }
                }
                observations.insert(key.clone(), TaskAvailability::Present);
                stored.insert(key, item);
            }
            None => {
                if let Some(current) = observed {
                    observations.insert(key, current.availability);
                } else {
                    if known_anywhere(tx, &key)? {
                        // Keep the preparation diagnostic for an unpublished local
                        // row without reading its body or granting it a generation.
                        if is_raw_owned_address(tx, &scope.agent_id, &key)? {
                            return Err(TaskSnapshotError::NeedsPreparation(key).into());
                        }
                        // Named reads must preserve the typed foreign error without reading
                        // an unqualified body. A tombstone or a different incarnation of
                        // the same agent is not evidence that the physical owner is foreign.
                        let (table, id, owner) = family_table(key.family);
                        let foreign: bool = tx.query_row(
                            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {id}=?1 AND {owner}<>?2)"),
                            params![key.id, scope.agent_id],
                            |row| row.get(0),
                        )?;
                        if foreign {
                            return Err(TaskSnapshotError::ForeignRecord(key).into());
                        }
                        anyhow::bail!("Task address is not owned by this scope");
                    }
                    observations.insert(key, TaskAvailability::Absent);
                }
            }
        }
    }
    let mut coverage = TaskCoverage {
        revision,
        stop: TaskStopCoverage::default(),
        output: TaskOutputCoverage::default(),
        status: Default::default(),
        query: query_coverage,
        running: Default::default(),
        active_complete,
        unsettled_complete,
        active_task_ids: active.into_iter().collect(),
        unsettled_result_ids: unsettled.into_iter().collect(),
        task_metadata: BTreeMap::new(),
        result_metadata: BTreeMap::new(),
        result_dependencies,
        task_result_ids: BTreeMap::new(),
        activation_result_ids: BTreeMap::new(),
        reply_result_ids: BTreeMap::new(),
        recovery_sources: BTreeMap::new(),
        recovery_at: None,
        required_keys: request.capture.required_keys.clone(),
        observations,
        terminal: TaskHistoryCoverage {
            limit: request.capture.terminal_limit,
            keys: terminal
                .into_iter()
                .map(|id| TaskKey::new(TaskFamily::Task, id))
                .collect(),
            is_exhaustive: exhaustive,
        },
    };
    let mut input_roots = BTreeSet::new();
    let mut work_roots = BTreeSet::new();
    for item in stored.values() {
        match &item.fact {
            CanonicalTaskFact::Task(task) => {
                if task
                    .detail
                    .as_ref()
                    .and_then(|d| d.get("command_creation_id"))
                    .is_some()
                {
                    task.rejoin_fence().map_err(anyhow::Error::msg)?;
                }
                coverage
                    .task_metadata
                    .insert(task.id.clone(), TaskMetadata::from_record(task));
                coverage.task_result_ids.entry(task.id.clone()).or_default();
                if let Some(id) = &task.work_item_id {
                    work_roots.insert(id.clone());
                }
                if let Some(id) = &task.parent_message_id {
                    input_roots.insert(InputEvidenceKey::new(InputEvidenceFamily::Message, id));
                }
                if let Ok(fence) = task.rejoin_fence() {
                    crate::runtime_db::command_task_creation::validate_source_tx(
                        tx,
                        scope,
                        &task.id,
                        fence.generation,
                        &fence.source,
                        task.work_item_id.as_deref(),
                        Some(task),
                    )?;
                    if let Some(parent) = fence.source.parent_turn_id() {
                        input_roots
                            .insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, parent));
                    }
                }
            }
            CanonicalTaskFact::ResultSettlement(result) => {
                let metadata = result_metadata(tx, scope, result)?;
                coverage
                    .task_result_ids
                    .entry(result.task_id.clone())
                    .or_default()
                    .insert(result.result_identity.clone());
                if result.state == TaskResultSettlementState::CallerAdmitted {
                    let id = result
                        .activation_id
                        .as_ref()
                        .context("admitted Task result has no activation")?;
                    coverage
                        .activation_result_ids
                        .entry(id.clone())
                        .or_default()
                        .insert(result.result_identity.clone());
                }
                if let Some(id) = &metadata.reply_message_id {
                    coverage
                        .reply_result_ids
                        .entry(id.clone())
                        .or_default()
                        .insert(result.result_identity.clone());
                    input_roots.insert(InputEvidenceKey::new(InputEvidenceFamily::Message, id));
                }
                coverage
                    .result_metadata
                    .insert(result.result_identity.clone(), metadata);
                if result.state != TaskResultSettlementState::Settled {
                    input_roots.insert(InputEvidenceKey::new(
                        InputEvidenceFamily::Message,
                        &result.message_id,
                    ));
                    if matches!(
                        coverage.result_dependencies[&result.result_identity].relation,
                        TaskResultDependencyRelation::QualifiedCurrent { .. }
                    ) {
                        if let Some(parent) = result.source.parent_turn_id() {
                            input_roots
                                .insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, parent));
                        }
                        if let Some(id) = &result.work_item_id {
                            work_roots.insert(id.clone());
                        }
                    }
                }
            }
        }
    }
    let mut records = Vec::new();
    for (key, item) in &stored {
        let r = validate_member_for_load(tx, scope, seed.as_deref(), key, item)?;
        records.push(item.qualified(scope, r)?);
        if let Some(qualification) = qualification.as_deref_mut() {
            qualification
                .present
                .push(super::preparation::CandidateRecordDependency {
                    canonical_observation: canonical_observation_on(tx, key)?
                        .context("qualified Task canonical row disappeared")?,
                    revision: r,
                    key: key.clone(),
                });
        }
    }
    let (stop_coverage, stop_records) =
        stop_observation::observe_with_result(tx, scope, &records, inserted, result)?;
    coverage.stop = stop_coverage;
    let task_locators = records
        .iter()
        .filter(|record| record.locator.key.family == TaskFamily::Task)
        .map(|record| &record.locator)
        .collect::<Vec<_>>();
    coverage.output = query_sources::observe_output_heads_tx(tx, scope, &task_locators)?;
    coverage.running = running_sources::observe_tx(tx, scope, seed.as_deref(), &[])?;
    coverage.status = status_observation::observe_with_reused_heads_tx(
        tx,
        scope,
        &records,
        if mode != TaskLoadMode::LoadOnly {
            previous.as_mut().map(|old| &mut old.status)
        } else {
            None
        },
    )?;
    coverage.recovery_sources = recovery_sources::observe_tx(tx, scope, request, &records)?;
    if !request.capture.recovery_source_ids.is_empty() {
        coverage.recovery_at = request.recovery_at;
    }
    if let Some(previous) = &previous {
        if mode == TaskLoadMode::LoadOnly && previous != &coverage {
            // A changed selector/metadata view at the same revision needs
            // named preparation; it is not the concurrent-revision retry case.
            return Err(TaskSnapshotError::CoverageNeedsPreparation.into());
        }
    }
    if let Some(qualification) = qualification.as_deref_mut() {
        for (key, availability) in &coverage.observations {
            if *availability != TaskAvailability::Present {
                qualification
                    .absent
                    .push(super::preparation::CandidateAbsenceDependency {
                        key: key.clone(),
                        publication: publication(tx, scope, key)?,
                    });
            }
        }
    }
    if mode == TaskLoadMode::Publish {
        sync_child_observers_tx(tx, scope, &records)?;
    }
    if let Some(qualification) = qualification {
        qualification.records = records.clone();
    }
    let resident = ResidentTaskDomain::bootstrap_with_stops(
        scope.clone(),
        coverage.clone(),
        records,
        stop_records,
        request.record_limit,
        request.byte_limit,
    )?;
    let resident = match budget {
        Some(budget) => resident.with_budget(budget.clone())?,
        None => resident,
    };
    if mode == TaskLoadMode::Publish {
        persist_coverage(tx, scope, &coverage)?;
    }
    Ok(TaskBootstrapSnapshot::Current(Box::new(
        TaskCurrentSnapshot {
            facts,
            resident,
            input_roots,
            #[cfg(test)]
            turnless_parent_turns: BTreeSet::new(),
            work_roots,
        },
    )))
}

/// Named preparation owns all decode material until its original writer ACK.
pub(super) fn load_preparation_candidate_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    qualification: &mut super::preparation::CandidateQualification,
) -> Result<TaskCurrentSnapshot> {
    load_selected_with_scope(
        tx,
        scope,
        request,
        TaskLoadMode::Preflight,
        liveness,
        Some(budget),
        None,
        None,
        None,
        Some(qualification),
    )?
    .require_current()
}

fn sql_text(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}
fn namespace_ids_sql(family: TaskFamily, predicate: &str, limit: Option<usize>) -> String {
    let (table, id, owner) = family_table(family);
    let order = if limit.is_some() {
        format!("c.updated_at DESC,c.created_at DESC,c.{id} ASC")
    } else {
        format!("c.{id} ASC")
    };
    format!("SELECT c.{id} FROM {table} c WHERE c.{owner}=?1
        AND c.identity_incarnation=?2 AND ({predicate})
        AND NOT EXISTS (SELECT 1 FROM task_prune_tombstones p WHERE p.family=?3 AND p.record_id=c.{id})
        ORDER BY {order} LIMIT ?4")
}
pub(super) fn namespace_ids(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    family: TaskFamily,
    predicate: &str,
    limit: Option<usize>,
) -> Result<Vec<String>> {
    let sql = namespace_ids_sql(family, predicate, limit);
    let query_limit = limit.map(i64::try_from).transpose()?.unwrap_or(-1);
    let query_values = params![
        scope.agent_id,
        scope.identity_incarnation,
        family_name(family),
        query_limit
    ];
    let mut q = tx.prepare(&sql)?;
    let out = q
        .query_map(query_values, |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}
pub(super) fn result_metadata(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    x: &TaskResultSettlementRecord,
) -> Result<TaskResultMetadata> {
    let activation_open = if x.state == TaskResultSettlementState::CallerAdmitted {
        let row:Option<(String,String,String,String,String)>=tx.query_row(
            "SELECT agent_id,attempt_id,lifecycle_state,json_extract(payload_json,'$.agent_id'),json_extract(payload_json,'$.state') FROM execution_protocol_attempts WHERE agent_id=?1 AND attempt_id=?2",
            params![scope.agent_id,x.activation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
        match row {
            None => false,
            Some((agent, id, status, payload_agent, payload_status)) => {
                ensure!(
                    agent == scope.agent_id
                        && Some(id.as_str()) == x.activation_id.as_deref()
                        && payload_agent == agent
                        && payload_status == status,
                    "Task activation projection mismatch"
                );
                status == "open"
            }
        }
    } else {
        false
    };
    let reply_message_id = if x.state != TaskResultSettlementState::Settled {
        let raw: Option<(String, String)> = tx
            .query_row(
                "SELECT agent_id,payload_json FROM messages WHERE message_id=?1",
                [&x.message_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (agent, payload) = raw.context("unsettled Task result canonical Message missing")?;
        let message = repositories::decode_message_payload(&payload)?;
        ensure!(
            agent == scope.agent_id
                && message.agent_id == agent
                && message.id == x.message_id
                && message.task_id.as_deref() == Some(x.task_id.as_str()),
            "Task result Message identity mismatch"
        );
        crate::wake_contract::agent_message_reply_reference(&message).map(str::to_owned)
    } else {
        None
    };
    Ok(TaskResultMetadata {
        result_identity: x.result_identity.clone(),
        task_id: x.task_id.clone(),
        message_id: x.message_id.clone(),
        work_item_id: x.work_item_id.clone(),
        rejoin_generation: x.rejoin_generation,
        source: x.source.clone(),
        state: x.state,
        activation_id: x.activation_id.clone(),
        activation_open,
        reply_message_id,
        created_at: x.created_at,
        next_recheck_at: x.next_recheck_at,
    })
}
pub(super) fn current_revision(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<Option<u64>> {
    Ok(tx
        .query_row(
            "SELECT revision FROM task_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",
            params![scope.agent_id, scope.identity_incarnation],
            |row| row.get(0),
        )
        .optional()?)
}

pub(super) fn current_coverage(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<Option<TaskCoverage>> {
    let row: Option<(u64, String)> = tx
        .query_row(
            "SELECT revision,coverage_json FROM task_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",
            params![scope.agent_id, scope.identity_incarnation],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((revision, raw)) = row else {
        return Ok(None);
    };
    let coverage: TaskCoverage = serde_json::from_str(&raw)?;
    ensure!(
        coverage.revision == revision,
        "Task coverage revision projection mismatch"
    );
    Ok(Some(coverage))
}
pub(super) fn persist_coverage(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    coverage: &TaskCoverage,
) -> Result<()> {
    let raw = serde_json::to_string(coverage)?;
    tx.execute("INSERT INTO task_domain_current(agent_id,identity_incarnation,revision,coverage_json) VALUES(?1,?2,?3,?4) ON CONFLICT(agent_id,identity_incarnation) DO UPDATE SET revision=excluded.revision,coverage_json=excluded.coverage_json",params![scope.agent_id,scope.identity_incarnation,coverage.revision,raw])?;
    Ok(())
}
#[cfg(test)]
pub(crate) fn validate_task_domain_observation_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    revision: u64,
) -> Result<()> {
    ensure!(
        scope_facts(
            tx,
            scope,
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        )?
        .is_some(),
        "Task observation retired"
    );
    validate_task_observation_revision_tx(tx, scope, revision)
}

pub(crate) fn validate_task_domain_observation_with_scope_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    revision: u64,
    read: &super::super::context_inputs::ContextScopeRead<'_>,
) -> Result<()> {
    read.validate(tx, scope)?;
    ensure!(
        read.facts()
            .identity
            .as_ref()
            .is_some_and(|identity| identity.status == AgentRegistryStatus::Active),
        "Task observation retired"
    );
    validate_task_observation_revision_tx(tx, scope, revision)
}

fn validate_task_observation_revision_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    revision: u64,
) -> Result<()> {
    let actual = current_coverage(tx, scope)?.map(|c| c.revision);
    if actual != Some(revision) {
        return Err(TaskSnapshotError::RevisionMismatch {
            expected: revision,
            actual,
        }
        .into());
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod status_loader_tests {
    use super::*;
    use crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger;
    use crate::types::{
        TaskKind, TaskRecord, TaskStatus, WorkItemDelegationRecord, WorkItemDelegationState,
    };

    fn write(tx: &Transaction<'_>, task: &TaskRecord) -> Result<CommittedTaskFacts> {
        let scope = super::super::tests::scope();
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
        let proof = prepare_task_write_tx(tx, &scope, &keys)?;
        repositories::upsert_task_tx(tx, task)?;
        register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &AgentState::new(&scope.agent_id),
            &super::super::tests::request(),
        )
    }

    #[test]
    fn original_task_ack_contains_exact_status_and_child_index_without_canonical_readback(
    ) -> Result<()> {
        let (_home, db) = super::super::tests::fresh()?;
        let scope = super::super::tests::scope();
        let request = super::super::tests::request();
        let before = db
            .transaction(|tx| {
                prepare_task_domain_snapshot_tx(tx, &scope, &request)?.require_current()
            })?
            .resident;
        let mut task = super::super::tests::task("loader-status", TaskStatus::Cancelled);
        task.kind = TaskKind::WorktreeSubagentTask;
        task.detail = Some(
            serde_json::json!({"child_agent_id":"loader-child","worktree":{"path":"/original","branch":"original"}}),
        );
        let delegation = WorkItemDelegationRecord {
            delegation_id: "loader-delegation".into(),
            parent_agent_id: "global-parent".into(),
            parent_work_item_id: "global-parent-work".into(),
            child_agent_id: "loader-child".into(),
            child_work_item_id: "global-child-work".into(),
            state: WorkItemDelegationState::Open,
            result_summary: None,
            created_at: task.created_at,
            updated_at: task.updated_at,
        };
        db.work_item_delegations().upsert(&delegation)?;
        let facts = db.transaction(|tx| write(tx, &task))?;
        let locator = &facts.delta.coverage.status.heads[&task.id].task;
        let index: (String, u64, String, String) = db.connection()?.query_row(
            "SELECT child_agent_id,task_revision,content_digest,projection_digest FROM task_status_child_observers WHERE agent_id=?1 AND identity_incarnation=?2 AND task_id=?3",
            params![scope.agent_id,scope.identity_incarnation,task.id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        )?;
        assert_eq!(
            index,
            (
                "loader-child".into(),
                locator.revision,
                locator.content_digest.clone(),
                locator.projection_digest.clone()
            )
        );
        let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
        let resident = before
            .with_committed(&facts.delta)?
            .with_budget(ledger.clone())?;
        db.transaction(|tx| {
            tx.execute_batch("ALTER TABLE tasks RENAME TO status_task_body_forbidden;ALTER TABLE control_cancellation_obligations RENAME TO status_control_body_forbidden;ALTER TABLE work_item_delegations RENAME TO status_delegation_body_forbidden;")?;
            Ok(())
        })?;
        let captured = resident.capture(&request.capture)?;
        let record = captured
            .lookup(&TaskKey::new(TaskFamily::Task, &task.id))?
            .unwrap();
        let status = captured.task_status_projection(&task.id)?;
        assert_eq!(status.task, record.locator);
        let child = status.child_supervision(record)?.unwrap();
        assert_eq!(child.delegation_id.as_deref(), Some("loader-delegation"));
        assert_eq!(
            child.parent_work_item_id.as_deref(),
            Some("global-parent-work")
        );
        Ok(())
    }

    #[test]
    fn actual_task_update_replaces_child_discovery_with_its_new_exact_version() -> Result<()> {
        let (_home, db) = super::super::tests::fresh()?;
        let scope = super::super::tests::scope();
        let mut task = super::super::tests::task("loader-child-update", TaskStatus::Running);
        task.kind = TaskKind::ChildAgentTask;
        task.detail = Some(serde_json::json!({"child_agent_id":"before-child"}));
        let before = db.transaction(|tx| write(tx, &task))?;
        task.updated_at += chrono::Duration::seconds(1);
        task.detail = Some(serde_json::json!({"child_agent_id":"after-child"}));
        let after = db.transaction(|tx| write(tx, &task))?;
        let previous = &before.delta.coverage.status.heads[&task.id];
        let next = &after.delta.coverage.status.heads[&task.id];
        assert_ne!(previous.task, next.task);
        let rows: Vec<(String,u64)> = db.connection()?.prepare(
            "SELECT child_agent_id,task_revision FROM task_status_child_observers WHERE agent_id=?1 AND identity_incarnation=?2 ORDER BY task_id",
        )?.query_map(params![scope.agent_id,scope.identity_incarnation], |row| Ok((row.get(0)?,row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        assert_eq!(rows, vec![("after-child".into(), next.task.revision)]);
        Ok(())
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "result_reverse_index_tests.rs"]
mod result_reverse_index_tests;
