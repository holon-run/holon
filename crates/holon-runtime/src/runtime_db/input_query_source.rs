//! Scan canonical survivors in the original birth interval; qualify bodies separately.
use super::*;
use crate::runtime::resident_input_evidence::{
    InputQueryCoverage, InputQueryError, InputQuerySelection,
};

pub(super) struct PreparedInputQuery {
    pub coverage: InputQueryCoverage,
    pub guards: Vec<Arc<crate::runtime::input_evidence_budget::BudgetViewGuard>>,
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
            " AS record_id FROM ",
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

pub(super) fn prepare_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selection: &InputQuerySelection,
    ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    limits: (usize, usize),
) -> Result<PreparedInputQuery> {
    ensure!(
        native_birth::installed(tx)?,
        InputQueryError::NeedsPreparation
    );
    let mut material = read_material::InputReadMaterial::new(scope, ledger, limits, None)?;
    let cursor = native_birth::cursor_tx(tx, scope)?.unwrap_or(0);
    let (rows, raw): (usize, usize) = if let Some(after) = selection.birth_after {
        ensure!(after <= cursor, InputQueryError::FrontierNotPrepared);
        tx.query_row(
            &format!(
                "SELECT COUNT(*),COALESCE(SUM(length(CAST(family AS BLOB))+
                 length(CAST(record_id AS BLOB))),0) FROM ({BIRTH_ROWS})"
            ),
            params![scope.agent_id, scope.identity_incarnation, after, cursor],
            |row| Ok((row.get::<_, usize>(0)?, row.get::<_, usize>(1)?)),
        )?
    } else {
        (0, 0)
    };
    let selected_bytes = crate::runtime::input_evidence_budget::serialized_bytes(selection)?;
    let selected_nodes = selection
        .required_keys
        .len()
        .checked_mul(3)
        .and_then(|n| n.checked_add(4))
        .context("Input query selection nodes overflow")?;
    let nodes = rows
        .checked_add(selected_nodes)
        .and_then(|n| n.checked_add(16))
        .and_then(|n| n.checked_mul(8))
        .context("Input query metadata nodes overflow")?;
    let bytes = usize::try_from(selected_bytes)?
        .checked_add(raw)
        .and_then(|n| n.checked_add(1024))
        .and_then(|n| n.checked_mul(8))
        .and_then(|n| n.checked_add(nodes.checked_mul(256)?))
        .context("Input query metadata bytes overflow")?;
    crate::diagnostics::resource_io::admit_owned_metadata(u64::try_from(bytes)?, nodes)?;
    material.observe_native_footprint(bytes, nodes)?;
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
            ensure!(born.len() < rows, InputQueryError::Incomplete);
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
    // Both passes share the same SQLite snapshot; the count is of surviving
    // canonical members, not every number ever allocated in this scope.
    ensure!(born.len() == rows, InputQueryError::Incomplete);
    let coverage = InputQueryCoverage::from_canonical_scan(selection, cursor, born)?;
    coverage.validate_selection(selection)?;
    let (_, _, guards) = material.retain();
    Ok(PreparedInputQuery { coverage, guards })
}
