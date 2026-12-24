//! Metadata for an explicit Task output recall, never ordinary Input admission.
use super::*;
use crate::runtime_db::episode_snapshot::task_checkpoint::queries::FixedOutputInputCapture;

/// The opaque facet is minted only by the original fixed Task query actor.
/// Rows stream to the durable inventory; no all-history resident map exists.
pub(in crate::runtime_db) fn capture_fixed_task_output_inputs_on(
    connection: &rusqlite::Connection,
    authority: &FixedOutputInputCapture<'_>,
) -> Result<()> {
    authority.validate(connection)?;
    for family in [
        Family::Turn,
        Family::ToolExecution,
        Family::Brief,
        Family::Transcript,
        Family::Attempt,
        Family::Outcome,
        Family::WorkExecution,
    ] {
        let (table, id) = table(family);
        if !authority.table_available(table) {
            continue;
        }
        let mut query = connection.prepare(&format!(
            "SELECT length(CAST({id} AS BLOB)),{id} FROM {table} WHERE agent_id=?1 ORDER BY {id}"
        ))?;
        let mut rows = query.query([authority.agent()])?;
        while let Some(row) = rows.next()? {
            let key = Key::new(family, row.get::<_, String>(1)?);
            let (raw, related_turn) =
                freeze_input_fingerprint(connection, authority.agent(), &key)?;
            connection.execute("INSERT INTO task_query_fixed_input_members(inventory_id,family,record_id,related_turn_id,fingerprint_json) VALUES(?1,?2,?3,?4,?5)",params![authority.inventory(),family.as_str(),key.id,related_turn,raw])?;
        }
    }
    Ok(())
}
fn freeze_input_fingerprint(
    connection: &rusqlite::Connection,
    agent: &str,
    key: &Key,
) -> Result<(String, Option<String>)> {
    if key.family == Family::Message {
        unreachable!("Message fingerprints are already in the original fixed inventory")
    }
    let mut fingerprint =
        fingerprint_on(connection, agent, key)?.context("fixed Output Input disappeared")?;
    if requires_frozen_body_digest(key, &fingerprint) {
        let raw =
            payload_on(connection, agent, key)?.context("fixed Output Input body disappeared")?;
        fingerprint.frozen_payload_digest = Some(bytes_digest(raw.as_bytes()));
    }
    let encoded = serde_json::to_string(&fingerprint)?;
    Ok((encoded, fingerprint.related_turn_id))
}

use crate::runtime::resident_task::TaskFactLocator;
use crate::runtime_db::task_snapshot::{TaskInputReadAuthorization, TaskOutputReadAuthorization};

/// Only this read actor constructs a recall. Locators carry accepted read
/// versions; no corresponding generic D3 alias is created by this path.
pub(crate) struct TaskOutputInputRecall {
    domain: ResidentInputEvidence,
    task: TaskFactLocator,
    ledger: Option<crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger>,
}

impl TaskOutputInputRecall {
    pub(in crate::runtime_db) fn with_ledger(
        mut self,
        ledger: crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Self {
        self.ledger = Some(ledger);
        self
    }
    pub(crate) fn into_parts(
        self,
    ) -> Result<(
        ResidentInputEvidence,
        TaskFactLocator,
        crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    )> {
        Ok((
            self.domain,
            self.task,
            self.ledger
                .context("Output recall lacks actual SQL ledger")?,
        ))
    }
}

/// Historical v88 backfill only. Online recall uses the canonical relation.
// v88 migration only.
fn register_current_input_relation_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
    revision: u64,
    related_turn: Option<&str>,
) -> Result<()> {
    let ready: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='task_output_current_input_relations')", [], |row| row.get(0))?;
    if !ready {
        let migrations: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations')", [], |row|row.get(0))?;
        if migrations {
            let installed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=?1)",
                [super::super::task_snapshot::TASK_DOMAIN_VERSION],
                |row| row.get(0),
            )?;
            ensure!(
                !installed,
                "installed Task domain lost its Input relation companion"
            );
        }
        return Ok(());
    }
    tx.execute("INSERT INTO task_output_current_input_relations(agent_id,identity_incarnation,family,record_id,revision,related_turn_id) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(agent_id,identity_incarnation,family,record_id) DO UPDATE SET revision=excluded.revision,related_turn_id=excluded.related_turn_id",params![scope.agent_id,scope.identity_incarnation,key.family.as_str(),key.id,revision,related_turn])?;
    Ok(())
}

/// v88 can copy only already-qualified D4 metadata, never raw historical rows.
/// Streamed bounded fingerprints make this once-only migration independent of
/// the ordinary resident history window and the total history size.
pub(in crate::runtime_db) fn initialize_output_input_relations_tx(
    tx: &Transaction<'_>,
) -> Result<()> {
    let mut query = tx.prepare("SELECT length(CAST(agent_id AS BLOB))+length(CAST(family AS BLOB))+length(CAST(record_id AS BLOB))+length(CAST(fingerprint_json AS BLOB)),agent_id,identity_incarnation,family,record_id,revision,fingerprint_json FROM input_evidence_current ORDER BY agent_id,identity_incarnation,family,record_id")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let scope = InputEvidenceScope {
            agent_id: row.get(1)?,
            identity_incarnation: row.get(2)?,
        };
        let key = Key::new(
            Family::from_str(&row.get::<_, String>(3)?)?,
            row.get::<_, String>(4)?,
        );
        let fingerprint: Fingerprint = serde_json::from_str(&row.get::<_, String>(6)?)?;
        register_current_input_relation_tx(
            tx,
            &scope,
            &key,
            row.get(5)?,
            fingerprint.related_turn_id.as_deref(),
        )?;
    }
    Ok(())
}

pub(in crate::runtime_db) fn prepare_authorized_task_output_inputs_tx(
    tx: &Transaction<'_>,
    authorization: &mut TaskOutputReadAuthorization<'_, '_, '_, '_>,
    record_limit: usize,
    byte_limit: usize,
) -> Result<TaskOutputInputRecall> {
    let domain =
        prepare_authorized_task_output_domain_tx(tx, authorization, record_limit, byte_limit)?;
    Ok(TaskOutputInputRecall {
        domain,
        task: authorization
            .task()
            .context("Single output recall requires one Task")?
            .clone(),
        ledger: None,
    })
}

pub(in crate::runtime_db) fn prepare_authorized_task_output_domain_tx(
    tx: &Transaction<'_>,
    authorization: &mut TaskOutputReadAuthorization<'_, '_, '_, '_>,
    record_limit: usize,
    byte_limit: usize,
) -> Result<ResidentInputEvidence> {
    authorization.read().validates_tx(tx)?;

    let scope = authorization.scope().clone();
    let roots = authorization.roots().clone();
    let mut pending: VecDeque<_> = roots
        .iter()
        .cloned()
        .map(|key| (key, 0usize, Some(OutputEdge::Owned)))
        .collect();
    let mut records = BTreeMap::<Key, Arc<QualifiedInputEvidence>>::new();
    let mut assignments = BTreeMap::new();
    let mut transcripts = BTreeMap::new();
    while let Some((key, depth, edge)) = pending.pop_front() {
        if records.contains_key(&key) {
            continue;
        }
        ensure!(
            depth <= MAX_DEPTH,
            InputEvidenceSnapshotError::ResourceExhausted("Task output owning closure depth")
        );
        let (record, fingerprint) =
            read_task_output_member_tx(tx, authorization, &key, false, edge.as_ref())?
                .context("Output owning body disappeared")?;
        for source in authorization.sources(&key) {
            ensure!(
                record.locator.scope == source.scope
                    && record.locator.key == source.key
                    && record.locator.revision == source.revision,
                "Output Source locator differs from its original accepted version"
            );
            if record.locator.content_digest != source.content_digest {
                observed_projection_drift(&key.id);
            }
        }
        let mut refs: BTreeMap<_, _> = record
            .references()
            .into_iter()
            .map(|key| (key, None))
            .collect();
        if let PreparedInputEvidence::Message(message) = &record.record {
            if let Some(turn) = &fingerprint.related_turn_id {
                refs.insert(
                    Key::new(Family::Turn, turn),
                    Some(OutputEdge::AssignedTurn(message.id.clone())),
                );
            }
            if let Some(work) = &message.work_item_id {
                let key = Key::new(Family::WorkExecution, work);
                if observed_related_key(tx, &scope, &key)?
                    || unversioned_output_address_tx(tx, authorization, &key)?
                {
                    refs.insert(key, Some(OutputEdge::Owned));
                }
            }
            assignments.insert(message.id.clone(), fingerprint.related_turn_id.clone());
        }
        if let PreparedInputEvidence::Turn(turn) = &record.record {
            let keys = output_turn_transcripts(tx, authorization, &turn.turn_id)?;
            refs.extend(
                keys.iter()
                    .cloned()
                    .map(|key| (key, Some(OutputEdge::Owned))),
            );
            refs.extend(
                turn.produced_brief_ids
                    .iter()
                    .map(|id| (Key::new(Family::Brief, id), Some(OutputEdge::Owned))),
            );
            transcripts.insert(turn.turn_id.clone(), keys);
        }
        for (child, edge) in refs {
            pending.push_back((child, depth + 1, edge));
        }
        records.insert(key, record);
    }
    for (turn, keys) in &transcripts {
        for key in keys {
            ensure!(records.get(key).is_some_and(|record| matches!(&record.record,PreparedInputEvidence::Transcript(entry) if entry.data.get("turn_id").and_then(serde_json::Value::as_str)==Some(turn.as_str()))), "Output Transcript relation differs from its canonical accepted version");
        }
    }
    ResidentInputEvidence::bootstrap(
        scope,
        records.into_values().collect(),
        InputEvidenceCoverage {
            selected_completion_brief_ids: BTreeSet::new(),
            completion_source_observations: Vec::new(),
            recovery_source_absences: BTreeMap::new(),
            replay_source_absences: BTreeMap::new(),
            recovery_lineage_messages: BTreeSet::new(),
            execution: Default::default(),
            windows: Vec::new(),
            mandatory_roots: roots,
            turn_transcript_keys: transcripts,
            message_turn_keys: assignments,
            unavailable: BTreeSet::new(),
            record_limit,
            byte_limit,
        },
    )
}

pub(in crate::runtime_db) fn read_authorized_task_input_tx(
    tx: &Transaction<'_>,
    authorization: &mut TaskInputReadAuthorization<'_, '_, '_>,
    key: &Key,
    allow_global_absent: bool,
) -> Result<Option<Arc<QualifiedInputEvidence>>> {
    read_authorized_task_input_with_fingerprint_tx(
        tx,
        authorization,
        key,
        allow_global_absent,
        None,
    )
    .map(|record| record.map(|(record, _)| record))
}

enum OutputEdge {
    Owned,
    AssignedTurn(String),
}

fn read_task_output_member_tx(
    tx: &Transaction<'_>,
    authorization: &mut TaskOutputReadAuthorization<'_, '_, '_, '_>,
    key: &Key,
    allow_global_absent: bool,
    edge: Option<&OutputEdge>,
) -> Result<Option<(Arc<QualifiedInputEvidence>, Fingerprint)>> {
    authorization.read().validates_tx(tx)?;
    let unversioned = if edge.is_some()
        && canonical_input::revision_on(tx, authorization.scope(), key)?.is_none()
        && canonical_input::prune_revision_on(tx, authorization.scope(), key)?.is_none()
    {
        let unversioned = unversioned_output_address_tx(tx, authorization, key)?;
        if unversioned && key.family == Family::WorkExecution {
            // The execution row alone does not establish Work ownership.
            // Require the independent canonical Work address, not a retired
            // Task inventory fingerprint or an unbound historical Work row.
            let scope = authorization.scope();
            let owner: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_items
                    WHERE work_item_id=?1 AND agent_id=?2 AND identity_incarnation=?3
                      AND work_publication_revision>0)
                 AND NOT EXISTS(SELECT 1 FROM work_prune_tombstones
                    WHERE family='work' AND record_id=?1)",
                params![key.id, scope.agent_id, scope.identity_incarnation],
                |row| row.get(0),
            )?;
            ensure!(
                owner,
                InputEvidenceSnapshotError::needs_preparation(scope, &key.id)
            );
        }
        unversioned
    } else {
        false
    };
    read_authorized_task_input_with_fingerprint_tx(
        tx,
        authorization.read(),
        key,
        allow_global_absent,
        edge.filter(|_| unversioned),
    )
}

// An unbound canonical row has no generation tag. An exact owning edge,
// together with the live registry's first incarnation, disambiguates it;
// an identical agent ID in a successor cannot prove its ownership.
fn unversioned_output_address_tx(
    tx: &Transaction<'_>,
    authorization: &mut TaskOutputReadAuthorization<'_, '_, '_, '_>,
    key: &Key,
) -> Result<bool> {
    authorization.read().validates_tx(tx)?;
    let scope = authorization.scope();
    if scope.identity_incarnation != 1
        || !matches!(
            key.family,
            Family::Message
                | Family::Turn
                | Family::Brief
                | Family::Transcript
                | Family::WorkExecution
        )
    {
        return Ok(false);
    }
    let (table, id) = table(key.family);
    let live = if key.family == Family::Turn {
        "AND content_deleted_at IS NULL"
    } else {
        ""
    };
    Ok(tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM {table}
          WHERE {id}=?1 AND agent_id=?2 AND identity_incarnation IS NULL
            AND input_evidence_revision IS NULL {live})"
        ),
        params![key.id, scope.agent_id],
        |row| row.get(0),
    )?)
}

pub(in crate::runtime_db) fn read_authorized_result_parent_members_tx(
    tx: &Transaction<'_>,
    authorization: &mut TaskOutputReadAuthorization<'_, '_, '_, '_>,
    parent_key: &Key,
) -> Result<(
    Option<Arc<QualifiedInputEvidence>>,
    Vec<Arc<QualifiedInputEvidence>>,
)> {
    let edge = authorization
        .roots()
        .contains(parent_key)
        .then_some(OutputEdge::Owned);
    let parent = read_task_output_member_tx(tx, authorization, parent_key, true, edge.as_ref())?
        .map(|(record, _)| record);
    let mut briefs = Vec::new();
    if let Some(record) = &parent {
        let PreparedInputEvidence::Turn(turn) = &record.record else {
            anyhow::bail!("TaskResult parent family differs")
        };
        ensure!(
            turn.agent_id == authorization.scope().agent_id && turn.turn_id == parent_key.id,
            "TaskResult parent normalized identity differs"
        );
        for id in &turn.produced_brief_ids {
            if let Some((brief, _)) = read_task_output_member_tx(
                tx,
                authorization,
                &Key::new(Family::Brief, id),
                true,
                edge.as_ref(),
            )? {
                let PreparedInputEvidence::Brief(value) = &brief.record else {
                    anyhow::bail!("TaskResult produced Brief family differs")
                };
                ensure!(
                    value.agent_id == authorization.scope().agent_id && value.id == *id,
                    "TaskResult produced Brief identity differs"
                );
                briefs.push(brief);
            }
        }
    }
    Ok((parent, briefs))
}

/// Only an Output facet can supply an unversioned owning edge.
fn read_authorized_task_input_with_fingerprint_tx(
    tx: &Transaction<'_>,
    authorization: &mut TaskInputReadAuthorization<'_, '_, '_>,
    key: &Key,
    allow_global_absent: bool,
    unversioned: Option<&OutputEdge>,
) -> Result<Option<(Arc<QualifiedInputEvidence>, Fingerprint)>> {
    authorization.validates_tx(tx)?;
    let scope = authorization.scope().clone();
    ensure!(
        canonical_input::prune_revision_on(tx, &scope, key)?.is_none(),
        InputEvidenceSnapshotError::needs_preparation(
            &scope,
            format!("pruned {}:{}", key.family.as_str(), key.id),
        )
    );
    let revision = canonical_input::revision_on(tx, &scope, key)?;
    ensure!(
        revision != Some(0),
        "invalid canonical InputEvidence revision"
    );
    let Some(revision) = revision.or_else(|| unversioned.map(|_| 1)) else {
        // Raw/foreign bodies may deny absence, but never confer ownership.
        ensure!(
            allow_global_absent && !canonical_input::known_on(tx, key)?,
            InputEvidenceSnapshotError::needs_preparation(&scope, &key.id)
        );
        return Ok(None);
    };
    let fingerprint =
        fingerprint_on(tx, &scope.agent_id, key)?.context("Output owning metadata disappeared")?;
    let payload = if key.family == Family::ToolExecution {
        None
    } else {
        Some(payload_on(tx, &scope.agent_id, key)?.context("Output owning body disappeared")?)
    };
    let digest = match &payload {
        Some(payload) => bytes_digest(payload.as_bytes()),
        None => normalized_payload_digest(
            fingerprint
                .content_hash
                .as_deref()
                .context("Output Tool needs its normalized canonical hash")?,
        )?,
    };
    if validate_canonical_payload_digest(&scope, key, &fingerprint, &digest).is_err() {
        ensure!(
            unversioned.is_none(),
            "Unversioned Output canonical hash differs"
        );
        observed_projection_drift(&key.id);
    }
    let canonical = payload
        .as_ref()
        .map(|payload| decode_canonical_on(tx, &scope.agent_id, key, payload))
        .transpose()?;
    if let Some(OutputEdge::AssignedTurn(source)) = unversioned {
        ensure!(
            matches!(&canonical, Some(CanonicalInputEvidence::Turn(turn))
                if turn.input_message_ids.iter().any(|id| id == source)
                    || turn.trigger.as_ref().and_then(|trigger| trigger.message_id.as_ref()) == Some(source)),
            "Unversioned Output Turn does not own its assigned source"
        );
    }
    let attempt_proof = match canonical.as_ref() {
        Some(CanonicalInputEvidence::Attempt(attempt)) => {
            let mut turns = BTreeSet::new();
            if let Some(turn) = attempt.turn_id.as_deref() {
                let key = Key::new(Family::Turn, turn);
                if observed_related_key(tx, &scope, &key)? {
                    turns.insert(key);
                }
            }
            // A started Attempt without a usable hint can still own the
            // Turn assigned to its source. Claim-only predecessors must not
            // acquire their successor's later assignment.
            if turns.is_empty() && attempt.run_id.is_some() {
                if let Some(source) = attempt.source_message_id.as_deref() {
                    if let Some(turn) = output_assigned_turn(tx, authorization, source)? {
                        turns.insert(turn);
                    }
                }
            }
            Some(AttemptTurnProof::for_output(attempt, turns))
        }
        _ => None,
    };
    let record = prepare_record_on(tx, &scope.agent_id, key, canonical)?;
    // Qualification checks normalized Transcript linkage too. Keep this
    // diagnostic at the Task Output boundary, before building a resident fact.
    if let PreparedInputEvidence::Transcript(entry) = &record {
        ensure!(
            entry
                .data
                .get("turn_id")
                .and_then(serde_json::Value::as_str)
                == fingerprint.related_turn_id.as_deref(),
            "Output Transcript relation differs from its canonical accepted version"
        );
    }
    let record = Arc::new(qualified(
        &scope,
        key.clone(),
        revision,
        digest,
        fingerprint.clone(),
        record,
        attempt_proof,
    )?);
    Ok(Some((record, fingerprint)))
}

fn output_turn_transcripts(
    tx: &Transaction<'_>,
    authorization: &mut TaskOutputReadAuthorization<'_, '_, '_, '_>,
    turn: &str,
) -> Result<BTreeSet<Key>> {
    let scope = authorization.scope();
    let sql = "SELECT t.evidence_id AS record_id FROM transcript_entries t
        WHERE t.agent_id=?1 AND t.identity_incarnation=?2 AND t.turn_id=?3
          AND t.input_evidence_revision>0
          AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones p
            WHERE p.agent_id=t.agent_id AND p.identity_incarnation=t.identity_incarnation
              AND p.family='transcript' AND p.record_id=t.evidence_id)
        UNION ALL
        SELECT t.evidence_id FROM transcript_entries t
        WHERE t.agent_id=?1 AND ?2=1 AND t.identity_incarnation IS NULL AND t.turn_id=?3
        UNION SELECT p.record_id FROM input_evidence_prune_tombstones p
        WHERE p.agent_id=?1 AND p.identity_incarnation=?2
          AND p.family='transcript' AND p.related_turn_id=?3";
    let mut query = tx.prepare(&format!("{sql} ORDER BY record_id"))?;
    let rows = query.query_map(
        params![scope.agent_id, scope.identity_incarnation, turn],
        |row| row.get::<_, String>(0),
    )?;
    rows.map(|id| Ok(Key::new(Family::Transcript, id?)))
        .collect::<Result<BTreeSet<_>>>()
}

fn output_assigned_turn(
    tx: &Transaction<'_>,
    authorization: &mut TaskInputReadAuthorization<'_, '_, '_>,
    source: &str,
) -> Result<Option<Key>> {
    let scope = authorization.scope().clone();
    const ASSIGNMENT: &str =
        "FROM conversation_input_assignments a WHERE a.agent_id=?1 AND a.message_id=?2";
    let turn_id: Option<String> = tx
        .query_row(
            &format!("SELECT a.turn_id {ASSIGNMENT}"),
            params![scope.agent_id, source],
            |row| row.get(0),
        )
        .optional()?;
    let Some(turn_id) = turn_id else {
        return Ok(None);
    };
    let key = Key::new(Family::Turn, turn_id);
    ensure!(
        canonical_input::revision_on(tx, &scope, &key)?.is_some()
            || canonical_input::prune_revision_on(tx, &scope, &key)?.is_some(),
        InputEvidenceSnapshotError::needs_preparation(&scope, &key.id)
    );
    Ok(Some(key))
}

fn observed_related_key(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<bool> {
    Ok(canonical_input::revision_on(tx, scope, key)?.is_some()
        || canonical_input::prune_revision_on(tx, scope, key)?.is_some())
}

/// Denial-only cache observation, minted by the original actual prune actor.
/// It carries neither a body locator nor mutation/Ready authority.
#[derive(Debug, Clone)]
pub(crate) struct OutputRecallInvalidation {
    scope: InputEvidenceScope,
}
impl OutputRecallInvalidation {
    pub(crate) fn belongs_to(&self, scope: &InputEvidenceScope) -> bool {
        &self.scope == scope
    }
    pub(crate) fn merge(&self, other: &Self) -> Result<()> {
        ensure!(
            self.scope == other.scope,
            "mixed Output recall invalidation scopes"
        );
        Ok(())
    }
}
pub(super) fn register_pruned_focused_input_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<Option<OutputRecallInvalidation>> {
    ensure!(
        canonical_input::prune_revision_on(tx, scope, key)?.is_some()
            && canonical_input::revision_on(tx, scope, key)?.is_none(),
        "Output recall invalidation requires a canonical InputEvidence tombstone"
    );
    Ok(Some(OutputRecallInvalidation {
        scope: scope.clone(),
    }))
}
