use super::*;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "selector_budget_tests.rs"]
mod selector_budget_tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "scope_read_tests.rs"]
mod scope_read_tests;

/// How a load decides scheduling membership without the retired shadow alias
/// (#4708). The published `coverage_json` is the only acknowledged-membership
/// record: loads trust it, bootstrap publications rebuild it once, and
/// registering transactions rebuild it from their acknowledged actual writes
/// plus the published members and own the explicit current upsert.
pub(super) enum SchedulingLoadMode<'a> {
    /// The published coverage decides membership. Unpublished canonical rows
    /// never gain authority, and the rebuilt view must equal the publication.
    LoadOnly,
    /// Rebuild and publish the resulting coverage as the scope's current
    /// publication. A cold scope with no published coverage discovers
    /// canonical live rows exactly once before its first publication.
    Publish,
    /// Rebuild from the acknowledged actual writes of a registering
    /// transaction without publishing here; the caller owns the explicit
    /// current upsert and the revision CAS.
    Register { keys: &'a BTreeSet<SchedulingKey> },
}

/// Read-only hydration from canonical tables; no sidecar writes (#4708).
pub(crate) fn load_scheduling_domain_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<SchedulingBootstrapSnapshot> {
    load(
        tx,
        scope,
        request,
        ledger,
        false,
        SchedulingLoadMode::LoadOnly,
    )
}

/// Rebuild the published coverage for a registering transaction (#4708).
/// The acknowledged `keys` join the published members, and a cold scope with
/// no published coverage discovers canonical live rows exactly once before
/// its first publication; unlisted rows never gain membership here.
pub(crate) fn prepare_scheduling_domain_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<SchedulingBootstrapSnapshot> {
    load(
        tx,
        scope,
        request,
        ledger,
        false,
        SchedulingLoadMode::Publish,
    )
}

/// Borrow the canonical decode only while its original transaction is unchanged.
pub(crate) fn load_scheduling_with_context_scope_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    original_recovery: bool,
    read: &super::super::context_inputs::ContextScopeRead<'_>,
) -> Result<SchedulingBootstrapSnapshot> {
    scheduling_with_context_scope_tx(
        tx,
        scope,
        request,
        ledger,
        original_recovery,
        SchedulingLoadMode::LoadOnly,
        read,
    )
}

/// Publish variant of the context-scope load (#4708): bootstrap-style input
/// preparation rebuilds and publishes coverage for the prepared scope.
pub(crate) fn prepare_scheduling_with_context_scope_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    original_recovery: bool,
    read: &super::super::context_inputs::ContextScopeRead<'_>,
) -> Result<SchedulingBootstrapSnapshot> {
    scheduling_with_context_scope_tx(
        tx,
        scope,
        request,
        ledger,
        original_recovery,
        SchedulingLoadMode::Publish,
        read,
    )
}

fn scheduling_with_context_scope_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    original_recovery: bool,
    mode: SchedulingLoadMode<'_>,
    read: &super::super::context_inputs::ContextScopeRead<'_>,
) -> Result<SchedulingBootstrapSnapshot> {
    read.validate(tx, scope)?;
    let facts = read.facts();
    ensure!(
        facts.identity.as_ref().is_some_and(|identity| {
            identity.status == AgentRegistryStatus::Active
                || (original_recovery && identity.status == AgentRegistryStatus::Deleting)
        }),
        SchedulingSnapshotError::RetiredScope
    );
    crate::diagnostics::resource_io::admit_typed_cloned_value(&(
        &facts.identity,
        facts.control_revision,
    ))?;
    let read = SchedulingScopeRead {
        tx,
        facts: facts.clone(),
        original_recovery,
        fingerprint: scope_fingerprint(tx, scope)?,
    };
    load_with_revision(
        tx,
        scope,
        request,
        ledger,
        original_recovery,
        mode,
        None,
        None,
        None,
        Some(read),
    )
}

/// Existing original-scope positive recovery only; this grants no business admission.
pub(crate) fn prepare_original_scheduling_recovery_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<SchedulingBootstrapSnapshot> {
    load(
        tx,
        scope,
        request,
        ledger,
        true,
        SchedulingLoadMode::Publish,
    )
}
pub(super) fn scope_identity(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    material: &mut Material<'_, '_>,
    original_recovery: bool,
) -> Result<Option<crate::types::AgentIdentityRecord>> {
    ensure!(
        !scope.agent_id.is_empty() && scope.identity_incarnation > 0,
        "invalid Scheduling scope"
    );
    let bytes:Option<usize>=tx.query_row("SELECT length(CAST(agent_id AS BLOB))+length(CAST(status AS BLOB))+length(CAST(payload_json AS BLOB)) FROM agent_identities WHERE agent_id=?1",[&scope.agent_id],|r|r.get(0)).optional()?;
    let Some(bytes) = bytes else { return Ok(None) };
    material.charge(bytes, 1)?;
    let (id, status, raw): (String, String, String) = tx.query_row(
        "SELECT agent_id,status,payload_json FROM agent_identities WHERE agent_id=?1",
        [&scope.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let identity = repositories::decode_agent_identity_payload(&raw)?;
    ensure!(
        identity.agent_id == id
            && id == scope.agent_id
            && identity.incarnation > 0
            && serde_json::to_value(&identity.status)?.as_str() == Some(status.as_str()),
        "Scheduling identity projection differs"
    );
    if identity.incarnation != scope.identity_incarnation
        || !(identity.status == AgentRegistryStatus::Active
            || (original_recovery && identity.status == AgentRegistryStatus::Deleting))
    {
        return Ok(None);
    }
    Ok(Some(identity))
}

pub(super) fn scope_facts(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    material: &mut Material<'_, '_>,
    original_recovery: bool,
) -> Result<Option<ContextScopeFacts>> {
    let Some(identity) = scope_identity(tx, scope, material, original_recovery)? else {
        return Ok(None);
    };
    let bytes: Option<usize> = tx
        .query_row(
            "SELECT length(CAST(payload_json AS BLOB))+256 FROM agent_states WHERE agent_id=?1",
            [&scope.agent_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(bytes) = bytes else { return Ok(None) };
    material.charge(bytes, 1)?;
    // The raw guard precedes SQLite JSON traversal; the node guard precedes
    // WorkingMemory/State collection allocation in the canonical decoder.
    let mut statement =
        tx.prepare("SELECT payload_json,control_revision FROM agent_states WHERE agent_id=?1")?;
    let mut rows = statement.query([&scope.agent_id])?;
    let row = rows.next()?.context("Scheduling State disappeared")?;
    let payload = repositories::borrowed_payload(row)?;
    let revision: i64 = row.get(1)?;
    let nodes: usize = match tx.query_row(
        "SELECT COUNT(*) FROM json_tree((SELECT payload_json FROM agent_states WHERE agent_id=?1))",
        [&scope.agent_id],
        |row| row.get(0),
    ) {
        Ok(nodes) => nodes,
        Err(error) => {
            // Preserve the canonical decoder's exact error, including field
            // errors before the syntax fault. Admit its fallback envelope first.
            crate::diagnostics::resource_io::admit_json_payload(payload)?;
            repositories::decode_agent_state_payload(payload)?;
            return Err(error.into());
        }
    };
    material.charge(
        nodes
            .checked_mul(std::mem::size_of::<serde_json::Value>())
            .context("Scheduling State node bytes overflow")?,
        nodes,
    )?;
    // Identity and State are already admitted by this Material. Decode the
    // canonical State once, without a second generic scope/JSON acquisition.
    let pending = super::super::current_query::pending_queue_count(tx, &scope.agent_id)?;
    let state = repositories::decode_agent_state_projection(payload, pending)?;
    ensure!(
        state.id == scope.agent_id,
        "Scheduling canonical scope/State differs"
    );
    Ok(Some(ContextScopeFacts {
        identity: Some(identity),
        state: Some(state.into()),
        control_revision: Some(u64::try_from(revision)?),
    }))
}

/// Already validated facts, transferable only within the original transaction.
pub(super) struct SchedulingScopeRead<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    facts: ContextScopeFacts,
    original_recovery: bool,
    fingerprint: [u8; 32],
}

impl SchedulingScopeRead<'_, '_> {
    pub(super) fn facts(&self) -> &ContextScopeFacts {
        &self.facts
    }

    fn into_facts(
        self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        original_recovery: bool,
    ) -> Result<ContextScopeFacts> {
        ensure!(
            std::ptr::eq(tx, self.tx)
                && self.original_recovery == original_recovery
                && self
                    .facts
                    .identity
                    .as_ref()
                    .is_some_and(|identity| identity.agent_id == scope.agent_id
                        && identity.incarnation == scope.identity_incarnation)
                && self
                    .facts
                    .state
                    .as_ref()
                    .is_some_and(|state| state.id == scope.agent_id),
            "Scheduling scope read belongs to another transaction or scope"
        );
        ensure!(
            scope_fingerprint(tx, scope)? == self.fingerprint,
            "Scheduling scope changed after its validated read"
        );
        if let Some(state) = self.facts.state.as_ref() {
            ensure!(
                super::super::current_query::pending_queue_count(tx, &scope.agent_id)?
                    == state.pending,
                "Scheduling pending Queue changed after its validated read"
            );
        }
        Ok(self.facts)
    }
}

pub(super) fn read_scope_facts<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    material: &mut Material<'_, '_>,
    original_recovery: bool,
) -> Result<SchedulingScopeRead<'tx, 'conn>> {
    let facts = scope_facts(tx, scope, material, original_recovery)?
        .context(SchedulingSnapshotError::RetiredScope)?;
    let fingerprint = scope_fingerprint(tx, scope)?;
    Ok(SchedulingScopeRead {
        tx,
        facts,
        original_recovery,
        fingerprint,
    })
}

fn scope_fingerprint(tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<[u8; 32]> {
    Ok(tx.query_row(
        "SELECT i.payload_json,i.status,s.payload_json,s.control_revision
         FROM agent_identities i JOIN agent_states s ON s.agent_id=i.agent_id
         WHERE i.agent_id=?1",
        [&scope.agent_id],
        |row| {
            let mut hash = Sha256::new();
            for index in 0..3 {
                let value = row.get_ref(index)?.as_str()?;
                hash.update(value.len().to_le_bytes());
                hash.update(value.as_bytes());
            }
            hash.update(row.get::<_, i64>(3)?.to_le_bytes());
            Ok(hash.finalize().into())
        },
    )?)
}

pub(super) fn current(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    material: &mut Material<'_, '_>,
) -> Result<Option<SchedulingCoverage>> {
    let size:Option<usize>=tx.query_row("SELECT length(CAST(coverage_json AS BLOB))+32 FROM scheduling_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",params![scope.agent_id,scope.identity_incarnation],|r|r.get(0)).optional()?;
    let Some(size) = size else { return Ok(None) };
    material.charge(size, 1)?;
    // Admit every saved collection before Serde allocates its sets/maps. Count
    // array entries before deduplication, including each family's history keys.
    let records: usize = tx.query_row(
        "SELECT
            (SELECT COUNT(*) FROM json_each(d.coverage_json,'$.active_timers')) +
            (SELECT COUNT(*) FROM json_each(d.coverage_json,'$.pending_wakes')) +
            (SELECT COUNT(*) FROM json_each(d.coverage_json,'$.active_triggers')) +
            (SELECT COUNT(*) FROM json_each(d.coverage_json,'$.required_keys')) +
            (SELECT COUNT(*) FROM json_each(d.coverage_json,'$.observations')) +
            (SELECT COUNT(*) FROM json_each(d.coverage_json,'$.history')) +
            COALESCE((SELECT SUM(COALESCE(json_array_length(h.value,'$.keys'),0)+COALESCE(json_array_length(h.value,'$.loaded_keys'),0))
                FROM json_each(d.coverage_json,'$.history') h),0)
         FROM scheduling_domain_current d
         WHERE d.agent_id=?1 AND d.identity_incarnation=?2",
        params![scope.agent_id, scope.identity_incarnation],
        |row| row.get(0),
    )?;
    material.charge(
        records
            .checked_mul(128)
            .context("saved Scheduling collection metadata overflow")?,
        records,
    )?;
    let (revision,raw):(u64,String)=tx.query_row("SELECT revision,coverage_json FROM scheduling_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",params![scope.agent_id,scope.identity_incarnation],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let coverage: SchedulingCoverage = serde_json::from_str(&raw)?;
    ensure!(
        coverage.revision == revision,
        "Scheduling coverage revision differs"
    );
    Ok(Some(coverage))
}
const IDS_AGGREGATE_PREFIX: &str =
    "SELECT COUNT(*),COALESCE(SUM(length(CAST(selected_id AS BLOB))+64),0) FROM (";

fn id_selector(
    family: SchedulingFamily,
    live: bool,
    limit: Option<usize>,
    material: &mut Material<'_, '_>,
) -> Result<String> {
    use super::selector_sql::{borrowed_fragment, format_selector, Limit};
    let (from, id, owner, predicate, sort) = stored::source(family);
    // Canonical status decides both windows: live rows pass the predicate,
    // history rows fail it (#4708: no shadow or fixed-member gating).
    let selected = borrowed_fragment(|f| {
        if live {
            write!(f, "SELECT {id} AS selected_id FROM {from} WHERE {owner}=?1 AND ({predicate}) ORDER BY {sort} DESC,c.created_at DESC,{id} ASC{}", Limit(limit))
        } else {
            write!(f, "SELECT {id} AS selected_id FROM {from} WHERE {owner}=?1 AND NOT ({predicate}) ORDER BY {sort} DESC,c.created_at DESC,{id} ASC{}", Limit(limit))
        }
    });
    format_selector(material, format_args!("{IDS_AGGREGATE_PREFIX}{selected})"))
}
fn ids(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    family: SchedulingFamily,
    live: bool,
    limit: Option<usize>,
    material: &mut Material<'_, '_>,
) -> Result<Vec<SchedulingKey>> {
    let sql = id_selector(family, live, limit, material)?;
    let (count, bytes): (usize, usize) = tx.query_row(&sql, params![scope.agent_id], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    material.charge(bytes, count)?;
    // Both executions borrow the single admitted allocation; the wrapper is ASCII.
    let selected = &sql[IDS_AGGREGATE_PREFIX.len()..sql.len() - 1];
    let mut statement = tx.prepare(selected)?;
    let read = |r: &rusqlite::Row<'_>| r.get::<_, String>(0);
    let values: Vec<String> = statement
        .query_map(params![scope.agent_id], read)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(values
        .into_iter()
        .map(|id| SchedulingKey::new(family, id))
        .collect())
}
pub(super) fn member_revision(revision: u64) -> u64 {
    revision
}
fn load(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    original_recovery: bool,
    mode: SchedulingLoadMode<'_>,
) -> Result<SchedulingBootstrapSnapshot> {
    load_with_revision(
        tx,
        scope,
        request,
        ledger,
        original_recovery,
        mode,
        None,
        None,
        None,
        None,
    )
}
pub(super) fn load_with_revision(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    original_recovery: bool,
    mode: SchedulingLoadMode<'_>,
    revision_override: Option<u64>,
    prior_material: Option<(usize, usize)>,
    memory_budget: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
    scope_read: Option<SchedulingScopeRead<'_, '_>>,
) -> Result<SchedulingBootstrapSnapshot> {
    observe_material(0, 0, request)?;
    ensure!(
        request.capture.history_limit <= SCHEDULING_HISTORY_WINDOW,
        "Scheduling history policy exceeded"
    );
    let mut material = Material::new(scope, request, ledger);
    material.memory_budget = memory_budget;
    if let Some((bytes, records)) = prior_material {
        material.bytes = bytes;
        material.records = records;
    }
    material.charge(usize::try_from(serialized_bytes(scope)?)?, 1)?;
    let facts = match scope_read {
        Some(read) => Some(read.into_facts(tx, scope, original_recovery)?),
        None => scope_facts(tx, scope, &mut material, original_recovery)?,
    };
    let Some(facts) = facts else {
        return Ok(SchedulingBootstrapSnapshot::Retired {
            _scope: scope.clone(),
            _read_material: material.guards,
        });
    };
    let previous = current(tx, scope, &mut material)?;
    let revision = revision_override.unwrap_or_else(|| previous.as_ref().map_or(1, |c| c.revision));
    ensure!(
        revision >= previous.as_ref().map_or(1, |c| c.revision),
        "Scheduling final revision went backwards"
    );
    let mut coverage = SchedulingCoverage::empty(revision);
    let selector_bytes = usize::try_from(serialized_bytes(&request.capture.required_keys)?)?;
    material.charge(selector_bytes, request.capture.required_keys.len())?;
    crate::diagnostics::resource_io::admit_typed_cloned_value(&request.capture.required_keys)?;
    coverage.required_keys = request.capture.required_keys.clone();
    crate::diagnostics::resource_io::admit_typed_cloned_value(&request.capture.required_keys)?;
    // (#4708) The published coverage is the only acknowledged-membership
    // record. Loads trust it; registering transactions rebuild it from the
    // published members plus their acknowledged actual writes. Only a cold
    // scope with no publication discovers canonical live rows directly.
    let rebuild_keys = match &mode {
        SchedulingLoadMode::LoadOnly => None,
        SchedulingLoadMode::Publish => None,
        SchedulingLoadMode::Register { keys } => Some(*keys),
    };
    let unpublished = previous.as_ref().filter(|c| unpublished_history(c));
    let cold_discovery = !matches!(mode, SchedulingLoadMode::LoadOnly)
        && (previous.is_none() || unpublished.is_some());
    let mut live_candidates: BTreeSet<SchedulingKey> = BTreeSet::new();
    if let Some(previous) = &previous {
        live_candidates.extend(
            previous
                .active_timers
                .iter()
                .chain(&previous.pending_wakes)
                .chain(&previous.active_triggers)
                .cloned(),
        );
    }
    let mut next_history: BTreeMap<SchedulingFamily, SchedulingHistory> = BTreeMap::new();
    let mut selected = request.capture.required_keys.clone();
    // Other incarnations' published coverage owns their observed keys, and
    // global fixed members belong to seed continuities: a fresh incarnation
    // never inherits either through discovery (#4708 replaces the retired
    // global alias exclusion with coverage and seed checks).
    let mut foreign_keys: BTreeSet<SchedulingKey> = BTreeSet::new();
    let foreign_bytes: usize = tx.query_row(
        "SELECT COALESCE(SUM(length(CAST(coverage_json AS BLOB))+64),0) FROM scheduling_domain_current WHERE agent_id=?1 AND identity_incarnation<>?2",
        params![scope.agent_id, scope.identity_incarnation],
        |row| row.get(0),
    )?;
    material.charge(foreign_bytes, 1)?;
    {
        let mut statement = tx.prepare(
            "SELECT coverage_json FROM scheduling_domain_current WHERE agent_id=?1 AND identity_incarnation<>?2",
        )?;
        let mut rows = statement.query(params![scope.agent_id, scope.identity_incarnation])?;
        while let Some(row) = rows.next()? {
            let raw: String = row.get(0)?;
            let published: SchedulingCoverage = serde_json::from_str(&raw)?;
            foreign_keys.extend(
                published
                    .active_timers
                    .into_iter()
                    .chain(published.pending_wakes)
                    .chain(published.active_triggers),
            );
            for history in published.history.values() {
                foreign_keys.extend(history.keys.iter().chain(&history.loaded_keys).cloned());
            }
            foreign_keys.extend(
                published
                    .observations
                    .into_iter()
                    .map(|observation| observation.key),
            );
        }
    }
    let fixed_bytes: usize = tx.query_row(
        "SELECT COALESCE(SUM(length(CAST(family AS BLOB))+length(CAST(record_id AS BLOB))+64),0) FROM scheduling_fixed_members",
        [],
        |row| row.get(0),
    )?;
    material.charge(fixed_bytes, 1)?;
    {
        let mut statement = tx.prepare("SELECT family,record_id FROM scheduling_fixed_members")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let family: String = row.get(0)?;
            let family = match family.as_str() {
                "timer" => SchedulingFamily::Timer,
                "timer_wake" => SchedulingFamily::TimerWake,
                "external_trigger" => SchedulingFamily::ExternalTrigger,
                _ => anyhow::bail!("invalid fixed Scheduling family"),
            };
            foreign_keys.insert(SchedulingKey::new(family, row.get::<_, String>(1)?));
        }
    }
    if cold_discovery {
        let seed_checkpoints = qualification::manifests(tx, scope, &mut material)?;
        // Registering transactions authorize their declared keys up front
        // (the retired reserve alias wrote the same proof); fixed seed
        // members are the only other qualification joining the live set
        // before discovery checks any remaining canonical row (#4708).
        if let Some(keys) = rebuild_keys {
            for key in keys {
                live_candidates.insert(key.clone());
            }
        }
        let fixed = fixed_live_keys(tx, &seed_checkpoints, &mut material)?;
        if !fixed.is_empty() {
            crate::diagnostics::resource_io::admit_typed_cloned_value(&fixed)?;
        }
        live_candidates.extend(fixed);
        for family in [
            SchedulingFamily::Timer,
            SchedulingFamily::TimerWake,
            SchedulingFamily::ExternalTrigger,
        ] {
            let live = ids(tx, scope, family, true, None, &mut material)?;
            // Cold discovery never adopts on its own: only the fixed seed
            // grants cross-incarnation membership, and any remaining
            // discovered row fails loudly instead of joining the domain
            // silently (#4708 replaces the retired alias-present proof).
            for key in live {
                if live_candidates.contains(&key) {
                    continue;
                }
                if let Some(coverage) = unpublished {
                    if legacy_present_member(tx, &key, None, coverage.revision, &mut material)? {
                        live_candidates.insert(key);
                        continue;
                    }
                }
                if !foreign_keys.contains(&key) {
                    return Err(SchedulingSnapshotError::NeedsPreparation(key).into());
                }
            }
            // Cold history seeds only from the fixed manifest heads the
            // retained seed checkpoint system granted: a raw canonical tail
            // never enters the window without qualification (#4708).
            let mut history: Vec<SchedulingKey> = Vec::new();
            {
                use super::selector_sql::{Inventories, Ranks};
                let (key_family, family) = (family, family_name(family));
                let (from, id, _, _, _) = stored::source(key_family);
                let payload_created = match key_family {
                    SchedulingFamily::Timer | SchedulingFamily::ExternalTrigger => {
                        "CASE WHEN json_valid(c.payload_json) THEN json_extract(c.payload_json,'$.created_at') END"
                    }
                    SchedulingFamily::TimerWake => "c.created_at",
                };
                let inventories = Inventories(&seed_checkpoints);
                let ranks = Ranks(&seed_checkpoints);
                // The loaded window orders by the canonical row's created_at
                // (full precision, including sub-millisecond ties) with the
                // frozen seed values as fallback (#4708 preserves the retired
                // loaded-heads observation order).
                let mut statement = tx.prepare(&format!(
                    "SELECT f.record_id FROM scheduling_fixed_members f LEFT JOIN (SELECT {id} AS join_id, {payload_created} AS canonical_created FROM {from}) k ON k.join_id=f.record_id WHERE f.family='{family}' AND f.inventory_id IN ({inventories}) \
                     AND NOT ((f.family='timer' AND f.status IN ('active','scheduled','paused')) OR (f.family='timer_wake' AND f.status='pending') OR (f.family='external_trigger' AND f.status='active')) \
                     AND NOT EXISTS(SELECT 1 FROM scheduling_fixed_members newer WHERE newer.family=f.family \
                      AND newer.record_id=f.record_id AND newer.inventory_id IN ({inventories}) AND CASE newer.inventory_id {ranks} ELSE -1 END>CASE f.inventory_id {ranks} ELSE -1 END) \
                     ORDER BY COALESCE(k.canonical_created,f.created_at) DESC,f.sort_at DESC,f.created_at DESC,f.record_id ASC"
                ))?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    history.push(SchedulingKey::new(key_family, row.get::<_, String>(0)?));
                }
            }
            if !history.is_empty() {
                crate::diagnostics::resource_io::admit_typed_cloned_value(&history)?;
            }
            // The declared window truncates in natural key order (the
            // retired accepted-heads enumeration), while the loaded window
            // keeps the canonical payload observation order it selected in
            // (#4708 preserves both published orders and both windows).
            let mut loaded_history = history;
            let mut history: Vec<SchedulingKey> = loaded_history.clone();
            history.sort();
            let exhaustive = loaded_history.len() <= request.capture.history_limit
                && history.len() <= request.capture.history_limit;
            history.truncate(request.capture.history_limit);
            loaded_history.truncate(request.capture.history_limit);
            for key in history.iter().chain(&loaded_history) {
                include_missing_key(&mut selected, key)?;
            }
            next_history.insert(
                family,
                SchedulingHistory {
                    keys: history,
                    loaded_keys: loaded_history,
                    is_exhaustive: exhaustive,
                },
            );
        }
    } else if let Some(previous) = &previous {
        // The legacy-import seal gates every publication, not only cold
        // discovery: a pending import blocks warm rebuilds identically
        // (#4708 keeps the retired unconditional gate).
        qualification::ensure_sealed_tx(tx, scope, &mut material)?;
        if let Some(keys) = rebuild_keys {
            for key in keys {
                live_candidates.insert(key.clone());
            }
        }
        // A canonical live row that no publication acknowledged and no
        // registering transaction declared fails loudly: unregistered writes
        // never wait silently beside the published domain (#4708 keeps the
        // retired NeedsPreparation refusal, proven by coverage instead).
        for family in [
            SchedulingFamily::Timer,
            SchedulingFamily::TimerWake,
            SchedulingFamily::ExternalTrigger,
        ] {
            let discovered = ids(tx, scope, family, true, None, &mut material)?;
            for key in discovered {
                if foreign_keys.contains(&key) && !acknowledged_member(previous, &key) {
                    continue;
                }
                if !live_candidates.contains(&key) {
                    return Err(SchedulingSnapshotError::NeedsPreparation(key).into());
                }
            }
        }
        for family in [
            SchedulingFamily::Timer,
            SchedulingFamily::TimerWake,
            SchedulingFamily::ExternalTrigger,
        ] {
            let history = previous
                .history
                .get(&family)
                .cloned()
                .unwrap_or(SchedulingHistory {
                    keys: Vec::new(),
                    loaded_keys: Vec::new(),
                    is_exhaustive: true,
                });
            for key in history.keys.iter().chain(&history.loaded_keys) {
                include_missing_key(&mut selected, key)?;
            }
            next_history.insert(family, history);
        }
    } else {
        // LoadOnly on a cold scope: nothing is published yet, so nothing can
        // hold scheduling authority until a registering transaction runs.
        return Err(SchedulingReadError::IncompleteLive.into());
    }
    // A required key must already be acknowledged: a raw canonical row that no
    // registering transaction ever published never gains observation authority
    // through a load (#4708 replaces the retired alias-present proof with the
    // published coverage plus the retained seed-checkpoint qualification).
    let seed_manifests = if request.capture.required_keys.is_empty() {
        Vec::new()
    } else {
        qualification::manifests(tx, scope, &mut material)?
    };
    let mut acknowledged_keys = live_candidates.clone();
    if let Some(previous) = &previous {
        for key in previous
            .history
            .values()
            .flat_map(|history| history.keys.iter().chain(&history.loaded_keys))
        {
            acknowledged_keys.insert(key.clone());
        }
    }
    for key in live_candidates.iter() {
        include_missing_key(&mut selected, key)?;
    }
    // History-declared keys (seed heads or inherited windows) count as
    // acknowledged membership even when their canonical row is gone.
    let declared_keys: BTreeSet<SchedulingKey> = next_history
        .values()
        .flat_map(|history| history.keys.iter().chain(&history.loaded_keys))
        .cloned()
        .collect();
    crate::diagnostics::resource_io::admit_typed_cloned_value(&selected)?;
    let mut core = selected.clone();
    let mut records = BTreeMap::new();
    let mut observations = BTreeMap::new();
    crate::diagnostics::resource_io::admit_typed_cloned_value(&selected)?;
    let mut pending: Vec<_> = selected.iter().cloned().collect();
    let mut inputs = BTreeSet::new();
    while let Some(key) = pending.pop() {
        if observations.contains_key(&key) {
            continue;
        }
        // A declared history head whose same-id canonical successor is
        // foreign keeps its retired-member observation without reading that
        // successor body (#4708 preserves the retired pruned-alias guard).
        if declared_keys.contains(&key) && stored::has_foreign_owner(tx, &key, &scope.agent_id)? {
            observations.insert(key.clone(), SchedulingAvailability::Pruned);
            continue;
        }
        // Track pruned observations so the loaded window drops retired
        // members it can no longer observe, while the declared keys stay.
        // A foreign normalized owner is a refusal, never adoption authority.
        // Check its scalar relation before any foreign body read (#4708:
        // the canonical row alone decides membership and revision).
        ensure!(
            !stored::has_foreign_owner(tx, &key, &scope.agent_id)?,
            SchedulingSnapshotError::ForeignRecord(key.clone())
        );
        // A required observation of an unpublished row is a refusal made
        // before any body decode: qualification comes from the published
        // coverage or the retained seed checkpoints alone (#4708).
        if request.capture.required_keys.contains(&key) && !acknowledged_keys.contains(&key) {
            let mut seed_qualified = false;
            for manifest in seed_manifests.iter().rev() {
                if qualification::fixed_digest(tx, manifest, &key)?.is_some() {
                    seed_qualified = true;
                    break;
                }
            }
            // The refusal applies only when a same-name row exists anywhere:
            // a missing row observes plain absence (or a historical gap)
            // instead of demanding preparation (#4708 keeps the retired
            // exists_global distinction).
            if !seed_qualified && stored::exists_global(tx, &key)? {
                return Err(SchedulingSnapshotError::NeedsPreparation(key.clone()).into());
            }
        }
        if let Some(stored) = stored::read_stored(tx, &key, &scope.agent_id, Some(&mut material))? {
            let member_revision = revision;
            let value = stored.qualified(scope, member_revision)?;
            let acknowledged_live = live_candidates.contains(&key);
            let canonical_live = stored.is_live();
            if acknowledged_live {
                match key.family {
                    SchedulingFamily::Timer if canonical_live => {
                        coverage.active_timers.insert(key.clone());
                    }
                    SchedulingFamily::TimerWake if canonical_live => {
                        coverage.pending_wakes.insert(key.clone());
                    }
                    SchedulingFamily::ExternalTrigger if canonical_live => {
                        coverage.active_triggers.insert(key.clone());
                    }
                    _ => {
                        // Loads never rewrite the publication; a drift that
                        // moves a live member off its live predicate surfaces
                        // as IncompleteLive at the publication equality check.
                        if matches!(
                            mode,
                            SchedulingLoadMode::Publish | SchedulingLoadMode::Register { .. }
                        ) {
                            demote_history_key(
                                tx,
                                &mut next_history,
                                &key,
                                &stored,
                                &scope.agent_id,
                                &mut material,
                                request.capture.history_limit,
                            )?;
                        }
                    }
                }
            }
            if core.contains(&key) {
                if let CanonicalSchedulingFact::TimerWake(w) = &value.fact {
                    include_wake_parent(&mut core, &mut selected, &mut pending, &w.timer_id)?;
                    if w.status == SchedulingWakeStatus::Pending {
                        crate::diagnostics::resource_io::admit_typed_cloned_value(&w.message_id)?;
                        inputs.insert(InputEvidenceKey::new(
                            InputEvidenceFamily::Message,
                            &w.message_id,
                        ));
                    }
                }
            }
            observations.insert(key.clone(), SchedulingAvailability::Present);
            records.insert(key, value);
        } else {
            // A published live member losing its canonical row mid-flight is
            // drift: maintenance must register the removal; loads never
            // silently demote acknowledged authority into absence (#4708).
            ensure!(
                !live_candidates.contains(&key),
                SchedulingSnapshotError::CanonicalChanged(key.clone())
            );
            // No canonical row: a previously observed member keeps its
            // Pruned observation so callers distinguish a retired member
            // from a never-observed key; seed-era gaps stay historical, and
            // everything else records plain absence (#4708).
            // Only member observations (Present or the retired Pruned) make
            // the key a former member; a prior Absent observation must stay
            // Absent instead of escalating into a retired-member view.
            let was_member = declared_keys.contains(&key)
                || previous.as_ref().is_some_and(|prev| {
                    prev.observations.iter().any(|observation| {
                        observation.key == key
                            && matches!(
                                observation.availability,
                                SchedulingAvailability::Present | SchedulingAvailability::Pruned
                            )
                    })
                });
            let unavailable = !seed_manifests.is_empty()
                && seed_manifests
                    .iter()
                    .all(|manifest| !manifest.observed_tables.contains(&key.family));
            observations.insert(
                key,
                if was_member {
                    SchedulingAvailability::Pruned
                } else if unavailable {
                    SchedulingAvailability::HistoricalUnavailable
                } else {
                    SchedulingAvailability::Absent
                },
            );
        }
    }
    // Retired members keep their declared keys; their loaded slot survives
    // only when the previous publication still proves its observation order
    // (#4708 keeps the retired pruned loaded-drops distinction for scopes
    // without a prior loaded window).
    coverage.history = next_history;
    for (key, availability) in observations.iter() {
        if *availability == SchedulingAvailability::Pruned {
            let inherited = previous.as_ref().is_some_and(|prev| {
                prev.history
                    .get(&key.family)
                    .is_some_and(|history| history.loaded_keys.contains(key))
            });
            if !inherited {
                if let Some(family_history) = coverage.history.get_mut(&key.family) {
                    family_history.loaded_keys.retain(|loaded| loaded != key);
                }
            }
        }
    }
    records.retain(|key, _| core.contains(key));
    observations.retain(|key, _| core.contains(key));
    coverage.observations = observations
        .into_iter()
        .map(|(key, availability)| SchedulingObservation { key, availability })
        .collect();
    let metadata = usize::try_from(serialized_bytes(&coverage)?)?;
    material.charge(metadata, 1)?;
    let resident = ResidentSchedulingDomain::bootstrap_from_map(
        scope.clone(),
        coverage,
        records,
        request.record_limit,
        request.byte_limit,
    )?
    .with_budget(ledger.clone())?
    .with_context_material(crate::diagnostics::resource_io::ResourceReadMaterial::active_guard()?);
    if matches!(mode, SchedulingLoadMode::LoadOnly) {
        // A load-only view must equal its publication: canonical rows that
        // moved without a registering transaction stay invisible until one
        // rebuilds the coverage (#4708).
        ensure!(
            previous.as_ref() == Some(resident.coverage()),
            SchedulingReadError::IncompleteLive
        );
    }
    if matches!(mode, SchedulingLoadMode::Publish) {
        // Bootstrap publications own the only non-register current upsert:
        // the rebuilt coverage becomes the scope's acknowledged membership
        // record, so loads can trust it afterwards (#4708).
        tx.execute(
            "INSERT INTO scheduling_domain_current(agent_id,identity_incarnation,revision,coverage_json) VALUES(?1,?2,?3,?4) ON CONFLICT(agent_id,identity_incarnation) DO UPDATE SET revision=excluded.revision,coverage_json=excluded.coverage_json",
            params![
                scope.agent_id,
                scope.identity_incarnation,
                revision,
                serde_json::to_string(resident.coverage())?
            ],
        )?;
    }
    // Owned decode guards stay until the resident's actual shared allocation views exist.
    let material_usage = (material.bytes, material.records);
    let guards = material.guards;
    Ok(SchedulingBootstrapSnapshot::Current(Box::new(
        SchedulingCurrentSnapshot {
            facts,
            resident,
            input_roots: inputs,
            material_usage,
            _read_material: guards,
        },
    )))
}

/// A published live member whose canonical row left the live predicate keeps
/// its observation slot: registering transactions move it into the history
/// window in canonical sort order instead of dropping a previously observed
/// key below the cutoff (#4708).
fn demote_history_key(
    tx: &Transaction<'_>,
    history: &mut BTreeMap<SchedulingFamily, SchedulingHistory>,
    key: &SchedulingKey,
    stored: &stored::StoredScheduling,
    agent_id: &str,
    material: &mut Material<'_, '_>,
    limit: usize,
) -> Result<()> {
    let entry = history
        .entry(key.family)
        .or_insert_with(|| SchedulingHistory {
            keys: Vec::new(),
            loaded_keys: Vec::new(),
            is_exhaustive: true,
        });
    if entry.keys.iter().any(|existing| existing == key) {
        return Ok(());
    }
    // The window is sorted by (sort_at, created_at) descending; a missing row
    // is older evidence than any readable row and never blocks the insert.
    let mut position = 0;
    while position < entry.keys.len() {
        let existing = &entry.keys[position];
        let newer =
            stored::read_stored(tx, existing, agent_id, Some(material))?.is_some_and(|row| {
                (&row.sort_at, &row.created_at) > (&stored.sort_at, &stored.created_at)
                    || (&row.sort_at, &row.created_at) == (&stored.sort_at, &stored.created_at)
                        && row.fact.key().id < key.id
            });
        if !newer {
            break;
        }
        position += 1;
    }
    entry.keys.insert(position, key.clone());
    entry
        .loaded_keys
        .insert(position.min(entry.loaded_keys.len()), key.clone());
    let admit = crate::diagnostics::resource_io::admit_typed_cloned_value;
    admit(&key)?;
    entry.keys.truncate(limit);
    entry.loaded_keys.truncate(limit);
    Ok(())
}

/// Fixed seed members that still sit on the live side of their stored status:
/// their qualification crosses incarnations, so a cold discovery admits them
/// as live candidates for their canonical rows (#4708 keeps the seed
/// checkpoint system as the only cross-incarnation membership grant).
pub(super) fn acknowledged_member(coverage: &SchedulingCoverage, key: &SchedulingKey) -> bool {
    coverage.active_timers.contains(key)
        || coverage.pending_wakes.contains(key)
        || coverage.active_triggers.contains(key)
        || coverage
            .history
            .get(&key.family)
            .is_some_and(|history| history.keys.contains(key) || history.loaded_keys.contains(key))
        || coverage
            .observations
            .iter()
            .any(|o| &o.key == key && o.availability == SchedulingAvailability::Present)
}

/// Sparse recovery before the first full publication (including the old
/// empty incomplete ACK) has no history window to carry forward.
pub(super) fn unpublished_history(coverage: &SchedulingCoverage) -> bool {
    coverage.revision > 1
        && !coverage.active_timers_complete
        && !coverage.pending_wakes_complete
        && !coverage.active_triggers_complete
        && coverage.history.is_empty()
        && coverage.required_keys.is_empty()
        && coverage.observations.is_empty()
}

/// Read-only bridge for old sparse ACKs. A frozen alias must describe the
/// exact canonical version in this scope and must not postdate its ACK.
pub(super) fn legacy_present_member(
    tx: &Transaction<'_>,
    key: &SchedulingKey,
    known_version: Option<&stored::StoredScheduling>,
    revision: u64,
    material: &mut Material<'_, '_>,
) -> Result<bool> {
    const MATCH: &str = "agent_id=?1 AND identity_incarnation=?2 AND family=?3 AND record_id=?4
        AND revision<=?5 AND availability='present'";
    let scope = material.scope;
    let loaded_version;
    let version = if let Some(version) = known_version {
        version
    } else {
        let exists: bool = tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM scheduling_domain_records WHERE {MATCH})"),
            params![
                scope.agent_id,
                scope.identity_incarnation,
                family_name(key.family),
                key.id,
                revision
            ],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(false);
        }
        loaded_version = stored::read_stored(tx, key, &scope.agent_id, Some(material))?;
        let Some(version) = loaded_version.as_ref() else {
            return Ok(false);
        };
        version
    };
    Ok(tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM scheduling_domain_records WHERE {MATCH}
            AND content_digest=?6 AND projection_digest=?7 AND status=?8 AND sort_at=?9 AND created_at=?10)"),
        params![scope.agent_id, scope.identity_incarnation, family_name(key.family), key.id, revision,
            version.content, version.projection, version.status, version.sort_at, version.created_at],
        |r| r.get(0),
    )?)
}

fn fixed_live_keys(
    tx: &Transaction<'_>,
    checkpoints: &[SchedulingContinuityCheckpoint],
    material: &mut Material<'_, '_>,
) -> Result<BTreeSet<SchedulingKey>> {
    let mut keys = BTreeSet::new();
    for checkpoint in checkpoints {
        let predicate = "((family='timer' AND status IN ('active','scheduled','paused')) OR (family='timer_wake' AND status='pending') OR (family='external_trigger' AND status='active'))";
        let (count, bytes): (usize, usize) = tx.query_row(
            &format!("SELECT COUNT(*),COALESCE(SUM(length(CAST(family AS BLOB))+length(CAST(record_id AS BLOB))+64),0) FROM scheduling_fixed_members WHERE inventory_id=?1 AND {predicate}"),
            [&checkpoint.inventory_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        material.charge(bytes, count)?;
        let mut statement = tx.prepare(&format!(
            "SELECT family,record_id FROM scheduling_fixed_members WHERE inventory_id=?1 AND {predicate} ORDER BY family,record_id"
        ))?;
        let mut rows = statement.query([&checkpoint.inventory_id])?;
        while let Some(row) = rows.next()? {
            let family: String = row.get(0)?;
            let family = match family.as_str() {
                "timer" => SchedulingFamily::Timer,
                "timer_wake" => SchedulingFamily::TimerWake,
                "external_trigger" => SchedulingFamily::ExternalTrigger,
                _ => anyhow::bail!("invalid fixed Scheduling family"),
            };
            keys.insert(SchedulingKey::new(family, row.get::<_, String>(1)?));
        }
    }
    Ok(keys)
}

fn include_missing_key(selected: &mut BTreeSet<SchedulingKey>, key: &SchedulingKey) -> Result<()> {
    if !selected.contains(key) {
        crate::diagnostics::resource_io::admit_typed_cloned_value(key)?;
        selected.insert(key.clone());
    }
    Ok(())
}

// Keep the current closure separate from prior heads checked only for drift.
// Existing Timer parents need no discarded String or key clones.
fn include_wake_parent(
    core: &mut BTreeSet<SchedulingKey>,
    selected: &mut BTreeSet<SchedulingKey>,
    pending: &mut Vec<SchedulingKey>,
    timer_id: &str,
) -> Result<()> {
    let has_parent = |keys: &BTreeSet<SchedulingKey>| {
        keys.iter()
            .any(|key| key.family == SchedulingFamily::Timer && key.id == timer_id)
    };
    let add_core = !has_parent(core);
    let add_selected = !has_parent(selected);
    if !add_core && !add_selected {
        return Ok(());
    }
    crate::diagnostics::resource_io::admit_typed_cloned_value(&timer_id)?;
    let parent = SchedulingKey::new(SchedulingFamily::Timer, timer_id);
    if add_selected {
        if add_core {
            crate::diagnostics::resource_io::admit_typed_cloned_value(&parent)?;
            core.insert(parent.clone());
        }
        crate::diagnostics::resource_io::admit_typed_cloned_value(&parent)?;
        selected.insert(parent.clone());
        pending.push(parent);
    } else {
        core.insert(parent);
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "parent_budget_tests.rs"]
mod parent_budget_tests;
