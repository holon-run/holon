//! Ownership and revision fences carried by the canonical InputEvidence rows.
use super::{table, InputEvidenceScope, Key};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(in crate::runtime_db) fn revision_on(
    db: &Connection,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<Option<u64>> {
    let (table, id) = table(key.family);
    Ok(db
        .query_row(
            &format!(
                "SELECT input_evidence_revision FROM {table}
                 WHERE agent_id=?1 AND identity_incarnation=?2 AND {id}=?3"
            ),
            params![scope.agent_id, scope.identity_incarnation, key.id],
            |row| row.get(0),
        )
        .optional()?)
}

pub(in crate::runtime_db) fn prune_revision_on(
    db: &Connection,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<Option<u64>> {
    Ok(db
        .query_row(
            "SELECT prune_revision FROM input_evidence_prune_tombstones
             WHERE agent_id=?1 AND identity_incarnation=?2 AND family=?3 AND record_id=?4",
            params![
                scope.agent_id,
                scope.identity_incarnation,
                key.family.as_str(),
                key.id,
            ],
            |row| row.get(0),
        )
        .optional()?)
}

pub(in crate::runtime_db) fn known_on(db: &Connection, key: &Key) -> Result<bool> {
    let (table, id) = table(key.family);
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM {table} WHERE {id}=?2)
                 OR EXISTS(SELECT 1 FROM input_evidence_prune_tombstones
                           WHERE family=?1 AND record_id=?2)"
        ),
        params![key.family.as_str(), key.id],
        |row| row.get(0),
    )?)
}

pub(super) fn write_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<(u64, bool)> {
    ensure!(
        prune_revision_on(tx, scope, key)?.is_none(),
        "pruned InputEvidence cannot be registered again"
    );
    let (table, id) = table(key.family);
    let previous = revision_on(tx, scope, key)?;
    let revision = previous
        .unwrap_or(0)
        .checked_add(1)
        .context("InputEvidence revision overflow")?;
    let count = tx.execute(
        &format!(
            "UPDATE {table} SET identity_incarnation=?2,input_evidence_revision=?4
             WHERE agent_id=?1 AND {id}=?3
               AND (identity_incarnation IS NULL OR identity_incarnation=?2)"
        ),
        params![scope.agent_id, scope.identity_incarnation, key.id, revision],
    )?;
    ensure!(
        count == 1,
        "canonical InputEvidence write is not owned by its scope"
    );
    Ok((revision, previous.is_some()))
}
