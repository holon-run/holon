//! Read-only D4 closure observations from the existing D3 qualified namespace.

use super::*;

/// Uses the same scoped RecentBriefs selector as preparation without expanding
/// the source closure.
pub(crate) fn qualified_dispatch_briefs_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    limit: usize,
    _byte_limit: usize,
) -> Result<Vec<BriefRecord>> {
    require_original_input_recovery_scope(tx, scope)?;
    let binding = binding_on(tx, scope)?;
    let keys = qualified_window_keys(
        tx,
        scope,
        &binding,
        &InputWindowSelector::RecentBriefs,
        limit,
    )?;
    let mut result = Vec::with_capacity(keys.len());
    for key in keys {
        let payload = payload_on(tx, &scope.agent_id, &key)?
            .context("qualified dispatch Brief payload disappeared")?;
        let record = prepare_record_on(
            tx,
            &scope.agent_id,
            &key,
            Some(decode_canonical_on(tx, &scope.agent_id, &key, &payload)?),
        )?;
        let PreparedInputEvidence::Brief(brief) = record else {
            anyhow::bail!("dispatch Brief selector returned another family")
        };
        result.push(brief);
    }
    // Match read_recent_briefs: chronological order among the selected tail.
    result.reverse();
    Ok(result)
}

/// Metadata-only sizing of the exact scoped selector used by the body reader.
pub(crate) fn qualified_dispatch_brief_material_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    limit: usize,
) -> Result<(usize, usize)> {
    require_original_input_recovery_scope(tx, scope)?;
    let binding = binding_on(tx, scope)?;
    let keys = qualified_window_keys(
        tx,
        scope,
        &binding,
        &InputWindowSelector::RecentBriefs,
        limit,
    )?;
    let mut bytes = 0usize;
    for key in &keys {
        let fingerprint = fingerprint_on(tx, &scope.agent_id, key)?
            .context("qualified dispatch Brief disappeared")?;
        bytes = bytes.checked_add(fingerprint.payload_bytes).context(
            InputEvidenceSnapshotError::ResourceExhausted("dispatch Brief body bytes"),
        )?;
    }
    Ok((keys.len(), bytes))
}

/// Loads the lightweight [`crate::runtime::resident_state::SchedulerObserverFacts`]
/// (`RecentBriefs(SCHEDULER_BRIEF_LIMIT)` + canonical `WorkItemExecutionRecord`s)
/// from one coherent SQLite transaction without hydrating a closed-world
/// `ResidentInputEvidence` graph (`#6049`, Stage 7).
pub(crate) fn load_scheduler_observer_facts_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<crate::runtime::resident_state::SchedulerObserverFacts> {
    let briefs = qualified_dispatch_briefs_tx(
        tx,
        scope,
        crate::runtime::scheduler::SCHEDULER_BRIEF_LIMIT,
        MAX_METADATA_BYTES,
    )?
    .into_iter()
    .map(Arc::new)
    .collect();
    let execution_work_items =
        if holon_storage::execution::partition_exists_on(tx, &scope.agent_id)? {
            Some(
                holon_storage::execution::read_closure_rows_tx(tx, &scope.agent_id)?
                    .into_work_items(&scope.agent_id)?,
            )
        } else {
            None
        };
    Ok(crate::runtime::resident_state::SchedulerObserverFacts::new(
        scope.clone(),
        briefs,
        execution_work_items,
    ))
}
