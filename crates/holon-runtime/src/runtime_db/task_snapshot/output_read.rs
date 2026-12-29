//! A same-transaction read facet for one explicit full/historical Task output.
use super::*;
use crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger;
use crate::runtime::resident_input_evidence::{
    CapturedInputEvidence, EvidenceLocator, InputEvidenceFamily as Family, InputEvidenceKey as Key,
    ValidatedInputEvidenceCut,
};
use crate::runtime_db::input_evidence_snapshot::{InputEvidenceLoadRequest, TaskOutputInputRecall};
use crate::types::{TaskKind, TaskStatus};

/// Neither raw Task/Source DTOs nor a query lease can construct this facet.
/// It grants only strict selected Input reads; it never mints D3 aliases.
pub(in crate::runtime_db) struct TaskOutputReadAuthorization<'a, 'read, 'tx, 'conn> {
    read: &'read mut super::qualified_input_read::TaskInputReadAuthorization<'a, 'tx, 'conn>,
    task: Option<&'a TaskFactLocator>,
    roots: BTreeSet<Key>,
    sources: Vec<&'a EvidenceLocator>,
}

/// One explicit final-product read. The union is private to these exact Task
/// facets and never enters the generic D3 domain or grants writer authority.
pub(crate) struct TaskOutputInputBatch {
    domain: ValidatedInputEvidenceCut,
    facets: BTreeMap<TaskKey, (TaskFactLocator, Option<TaskOutputSourceHead>, BTreeSet<Key>)>,
    ledger: InputEvidenceBudgetLedger,
    record_limit: usize,
    byte_limit: usize,
}

fn require_output_source(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    source: &TaskOutputSourceHead,
) -> Result<()> {
    let message = &source.message;
    ensure!(
        message.scope == *scope && message.key.family == Family::Message,
        "Task output Source crossed its original scope"
    );
    // Deletion can remove the only Message row carrying Task association.
    // Recheck the accepted address itself before reselection can fall back.
    ensure!(
        source.availability == TaskOutputSourceAvailability::Present
            && crate::runtime_db::input_evidence_snapshot::canonical_input::prune_revision_on(
                tx,
                scope,
                &message.key,
            )?
            .is_none(),
        "Task output Source is unavailable"
    );
    Ok(())
}

impl TaskOutputInputBatch {
    pub(crate) fn capture(
        &mut self,
        task: &TaskFactLocator,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<(Option<TaskOutputSourceHead>, CapturedInputEvidence)> {
        let (accepted, source_head, roots) = self
            .facets
            .get(&task.key)
            .context("Output batch Task not selected")?;
        ensure!(accepted == task, "Output batch Task version differs");
        ensure!(
            self.ledger.same_ledger(ledger),
            "Output batch crossed its actual SQL ledger"
        );
        let inputs = self.domain.capture_for_request(&InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: roots.clone(),
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit: self.record_limit,
            byte_limit: self.byte_limit,
        })?;
        Ok((source_head.clone(), inputs))
    }
}

/// Ensures a `RunOnceRead` cut cannot stitch an older `CapturedBirthInputs` /
/// `CapturedTasks` publication with a newer message ACK or prune committed on
/// another connection after message writes stopped advancing `TaskCoverage.revision`.
pub(crate) fn validate_run_once_input_cut_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    inputs: &crate::runtime::resident_input_evidence::CapturedBirthInputs,
) -> Result<()> {
    if let Some(actual_birth_cursor) =
        crate::runtime_db::input_evidence_snapshot::native_birth::installed_cursor_tx(tx, scope)?
    {
        ensure!(
            actual_birth_cursor == inputs.query.birth_cursor,
            "RunOnce Input birth frontier advanced from its original publication (expected {}, actual {})",
            inputs.query.birth_cursor,
            actual_birth_cursor
        );
    }
    for record in &inputs.records {
        ensure!(
            record.locator.scope == *scope
                && crate::runtime_db::input_evidence_snapshot::canonical_input::prune_revision_on(
                    tx,
                    scope,
                    &record.locator.key,
                )?
                .is_none()
                && crate::runtime_db::input_evidence_snapshot::canonical_input::revision_on(
                    tx,
                    scope,
                    &record.locator.key,
                )? == Some(record.locator.revision),
            "RunOnce Input record changed or was pruned after its original publication"
        );
    }
    Ok(())
}

/// Read-time metadata-only output-head observation in the same snapshot as the
/// validated Task records.
pub(crate) fn observe_authorized_task_output_heads_tx(
    tx: &Transaction<'_>,
    expected_state: &AgentState,
    tasks: &CapturedTasks,
    ids: &[&str],
    request: &TaskDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<TaskOutputCoverage> {
    let Some(first) = ids.first() else {
        return Ok(TaskOutputCoverage {
            window: Some(crate::runtime::resident_task::TaskOutputWindowObservation {
                message_ids: Vec::new(),
                is_exhaustive: true,
            }),
            heads: BTreeMap::new(),
        });
    };
    let first_key = TaskKey::new(TaskFamily::Task, *first);
    let first_task = tasks
        .lookup(&first_key)?
        .context("Output head Task absent")?;
    let mut read = super::qualified_input_read::prepare_task_input_read_base_tx(
        tx,
        &tasks.scope,
        expected_state,
        tasks.revision,
        &first_key,
        Some(first_task),
        None,
        request,
        ledger,
    )?;
    let mut locators = Vec::with_capacity(ids.len());
    for (index, id) in ids.iter().enumerate() {
        let key = TaskKey::new(TaskFamily::Task, *id);
        let task = tasks.lookup(&key)?.context("Output head Task absent")?;
        if index != 0 {
            read.validate_target(tx, &key, Some(task))?;
        }
        locators.push(&task.locator);
    }
    let actual = query_sources::observe_output_heads_tx(tx, &tasks.scope, &locators)?;
    for locator in &locators {
        if let Some(source) = actual.head(locator)? {
            require_output_source(tx, &tasks.scope, source)?;
        }
    }
    Ok(actual)
}

/// Every target, Source head, and Input body comes from one consistent read
/// snapshot. The shared scope and closure are read once in this transaction.
pub(crate) fn prepare_task_output_input_batch_tx(
    tx: &Transaction<'_>,
    expected_state: &AgentState,
    tasks: &CapturedTasks,
    ids: &[&str],
    request: &TaskDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<Option<TaskOutputInputBatch>> {
    let Some(first) = ids.first() else {
        return Ok(None);
    };
    let first_key = TaskKey::new(TaskFamily::Task, *first);
    let first_task = tasks
        .lookup(&first_key)?
        .context("Output batch Task absent")?;
    let mut read = super::qualified_input_read::prepare_task_input_read_base_tx(
        tx,
        &tasks.scope,
        expected_state,
        tasks.revision,
        &first_key,
        Some(first_task),
        None,
        request,
        ledger,
    )?;
    let mut validated_tasks = Vec::with_capacity(ids.len());
    let mut locators = Vec::with_capacity(ids.len());
    for (index, id) in ids.iter().enumerate() {
        let key = TaskKey::new(TaskFamily::Task, *id);
        let task = tasks.lookup(&key)?.context("Output batch Task absent")?;
        if index != 0 {
            read.validate_target(tx, &key, Some(task))?;
        }
        locators.push(&task.locator);
        validated_tasks.push((key, task));
    }
    let actual = query_sources::observe_output_heads_tx(tx, &tasks.scope, &locators)?;
    let mut facets = BTreeMap::new();
    let mut roots = BTreeSet::new();
    let mut source_locators = Vec::new();
    for (key, task) in validated_tasks {
        let mut selected = BTreeSet::new();
        let observed_source = actual.head(&task.locator)?.cloned();
        if let Some(source) = &observed_source {
            require_output_source(tx, &tasks.scope, source)?;
            selected.insert(source.message.key.clone());
            source_locators.push(source.message.clone());
        }
        let CanonicalTaskFact::Task(body) = &task.fact else {
            anyhow::bail!("Output batch target is not a Task");
        };
        if body.kind == TaskKind::AgentMessageWait && body.status == TaskStatus::Completed {
            selected.extend(
                body.detail
                    .as_ref()
                    .and_then(|d| d.get("message_id"))
                    .and_then(serde_json::Value::as_str)
                    .map(|id| Key::new(Family::Message, id)),
            );
        }
        roots.extend(selected.iter().cloned());
        facets.insert(key, (task.locator.clone(), observed_source, selected));
    }
    let sources = source_locators.iter().collect();
    let mut authorization = TaskOutputReadAuthorization {
        read: &mut read,
        task: None,
        roots,
        sources,
    };
    let domain =
        crate::runtime_db::input_evidence_snapshot::prepare_authorized_task_output_domain_tx(
            tx,
            &mut authorization,
            request.record_limit,
            request.byte_limit,
        )?;
    Ok(Some(TaskOutputInputBatch {
        domain: domain.with_budget(ledger.clone())?,
        facets,
        ledger: ledger.clone(),
        record_limit: request.record_limit,
        byte_limit: request.byte_limit,
    }))
}
impl<'a, 'tx, 'conn> TaskOutputReadAuthorization<'a, '_, 'tx, 'conn> {
    /// Mint the parent facet only after the accepted source has been validated.
    /// The unversioned path requires the exact Task's own canonical edge;
    /// a replay with changed detail retains only the original qualified path.
    pub(super) fn for_result_parent<'read>(
        read: &'read mut super::qualified_input_read::TaskInputReadAuthorization<'a, 'tx, 'conn>,
        parent: &Key,
        canonical_parent: Option<&str>,
    ) -> TaskOutputReadAuthorization<'a, 'read, 'tx, 'conn> {
        TaskOutputReadAuthorization {
            read,
            task: None,
            roots: (canonical_parent == Some(parent.id.as_str()))
                .then(|| parent.clone())
                .into_iter()
                .collect(),
            sources: Vec::new(),
        }
    }

    pub(in crate::runtime_db) fn read(
        &mut self,
    ) -> &mut super::qualified_input_read::TaskInputReadAuthorization<'a, 'tx, 'conn> {
        self.read
    }
    pub(in crate::runtime_db) fn scope(&self) -> &InputEvidenceScope {
        self.read.scope()
    }
    pub(in crate::runtime_db) fn task(&self) -> Option<&TaskFactLocator> {
        self.task
    }
    pub(in crate::runtime_db) fn roots(&self) -> &BTreeSet<Key> {
        &self.roots
    }
    pub(in crate::runtime_db) fn sources<'b>(
        &'b self,
        key: &'b Key,
    ) -> impl Iterator<Item = &'b EvidenceLocator> {
        self.sources
            .iter()
            .copied()
            .filter(|source| source.key == *key)
    }
}

/// Read-time single-task output recall in one snapshot transaction.
pub(crate) fn prepare_task_output_input_recall_tx(
    tx: &Transaction<'_>,
    expected_state: &AgentState,
    revision: u64,
    task: &QualifiedTaskFact,
    expected_source: Option<Option<&TaskOutputSourceHead>>,
    request: &TaskDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<(Option<TaskOutputSourceHead>, TaskOutputInputRecall)> {
    let scope = &task.locator.scope;
    ensure!(
        task.locator.key.family == TaskFamily::Task && expected_state.id == scope.agent_id,
        "Task output original scope differs"
    );
    let mut read = super::qualified_input_read::prepare_task_input_read_base_tx(
        tx,
        scope,
        expected_state,
        revision,
        &task.locator.key,
        Some(task),
        None,
        request,
        ledger,
    )?;
    let actual_output = query_sources::observe_output_heads_tx(tx, scope, &[&task.locator])?;
    let observed_source = actual_output.head(&task.locator)?.cloned();
    if let Some(expected) = expected_source {
        if let Some(expected) = expected {
            require_output_source(tx, scope, expected)?;
        }
        ensure!(
            observed_source.as_ref() == expected,
            "Task output Source advanced from its original observation"
        );
    }
    if let Some(source) = &observed_source {
        require_output_source(tx, scope, source)?;
    }
    let mut roots = BTreeSet::new();
    roots.extend(
        observed_source
            .as_ref()
            .map(|head| head.message.key.clone()),
    );
    let CanonicalTaskFact::Task(current) = &task.fact else {
        unreachable!()
    };
    if current.kind == TaskKind::AgentMessageWait && current.status == TaskStatus::Completed {
        roots.extend(
            current
                .detail
                .as_ref()
                .and_then(|detail| detail.get("message_id"))
                .and_then(serde_json::Value::as_str)
                .map(|id| Key::new(Family::Message, id)),
        );
    }
    let sources = observed_source
        .as_ref()
        .map(|head| &head.message)
        .into_iter()
        .collect();
    let mut authorization = TaskOutputReadAuthorization {
        read: &mut read,
        task: Some(&task.locator),
        roots,
        sources,
    };
    let recall = super::super::input_evidence_snapshot::prepare_authorized_task_output_inputs_tx(
        tx,
        &mut authorization,
        request.record_limit,
        request.byte_limit,
    )?;
    Ok((observed_source, recall.with_ledger(ledger.clone())))
}
