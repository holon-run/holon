//! Scan canonical survivors in the original birth interval; qualify bodies separately.
use super::*;
use crate::runtime::resident_input_evidence::{
    InputQueryCoverage, InputQueryError, InputQuerySelection,
};

pub(super) struct PreparedInputQuery {
    pub coverage: InputQueryCoverage,
}

// Query in the original sequence order across the eight owned record families.
// The predicate is applied per table so each arm uses its scoped birth index.
macro_rules! birth_rows {
    ($table:literal, $id:literal, $family:literal) => {
        concat!(
            "SELECT input_evidence_birth_seq AS birth_seq, '",
            $family,
            "' AS family, ",
            $id,
            " AS record_id, input_evidence_revision AS revision FROM ",
            $table,
            " WHERE agent_id=?1 AND identity_incarnation=?2",
            " AND input_evidence_birth_seq>?3 AND input_evidence_birth_seq<=?4"
        )
    };
}

const BIRTH_ROWS: &str = concat!(
    birth_rows!("messages", "evidence_id", "message"),
    " UNION ALL ",
    birth_rows!("turn_records", "turn_id", "turn"),
    " UNION ALL ",
    birth_rows!("tool_executions", "evidence_id", "tool_execution"),
    " UNION ALL ",
    birth_rows!("briefs", "evidence_id", "brief"),
    " UNION ALL ",
    birth_rows!("transcript_entries", "evidence_id", "transcript"),
    " UNION ALL ",
    birth_rows!("execution_protocol_attempts", "attempt_id", "attempt"),
    " UNION ALL ",
    birth_rows!("execution_protocol_outcomes", "outcome_id", "outcome"),
    " UNION ALL ",
    birth_rows!(
        "execution_protocol_work_items",
        "work_item_id",
        "work_execution"
    ),
);

/// Every native birth consumes one mutation. Revisions and prunes also
/// consume mutations, but never allocate a birth. The counters alone don't
/// identify families, so require a complete interval of live first revisions.
pub(super) fn birth_only_families_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    after: u64,
    cursor: u64,
    mutation_delta: u64,
) -> Result<Option<BTreeSet<Family>>> {
    if cursor.checked_sub(after) != Some(mutation_delta)
        || mutation_delta == 0
        || mutation_delta > INPUT_PREPARE_PREFETCH_BATCH_SIZE as u64
    {
        return Ok(None);
    }
    let mut statement = tx.prepare_cached(&format!(
        "SELECT b.birth_seq, b.family FROM ({BIRTH_ROWS}) b
         WHERE b.revision=1 AND NOT EXISTS(
           SELECT 1 FROM input_evidence_prune_tombstones t
           WHERE t.agent_id=?1 AND t.identity_incarnation=?2
             AND t.family=b.family AND t.record_id=b.record_id)
         ORDER BY b.birth_seq"
    ))?;
    let mut rows = statement.query(params![
        scope.agent_id,
        scope.identity_incarnation,
        after,
        cursor
    ])?;
    let mut seen = after;
    let mut changed = BTreeSet::new();
    while let Some(row) = rows.next()? {
        seen += 1;
        if row.get::<_, u64>(0)? != seen {
            return Ok(None);
        }
        changed.insert(Family::from_str(&row.get::<_, String>(1)?)?);
    }
    Ok((seen == cursor).then_some(changed))
}

pub(super) fn prepare_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selection: &InputQuerySelection,
) -> Result<PreparedInputQuery> {
    ensure!(
        native_birth::installed(tx)?,
        InputQueryError::NeedsPreparation
    );
    let cursor = native_birth::cursor_tx(tx, scope)?.unwrap_or(0);
    if let Some(after) = selection.birth_after {
        ensure!(after <= cursor, InputQueryError::FrontierNotPrepared);
    }
    let mut born = BTreeMap::new();
    if let Some(after) = selection.birth_after {
        let mut statement = tx.prepare(&format!("{BIRTH_ROWS} ORDER BY birth_seq"))?;
        let mut selected = statement.query(params![
            scope.agent_id,
            scope.identity_incarnation,
            after,
            cursor
        ])?;
        while let Some(row) = selected.next()? {
            let seq = row.get::<_, u64>(0)?;
            let family = row.get::<_, String>(1)?;
            let id = row.get::<_, String>(2)?;
            ensure!(
                born.insert(seq, Key::new(Family::from_str(&family)?, id))
                    .is_none(),
                InputQueryError::Incomplete
            );
        }
    }
    let coverage = InputQueryCoverage::from_canonical_scan(selection, cursor, born)?;
    coverage.validate_selection(selection)?;
    Ok(PreparedInputQuery { coverage })
}
