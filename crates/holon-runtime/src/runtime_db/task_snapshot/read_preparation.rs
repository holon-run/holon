//! Existing observation selectors for named Task preparation.
use super::*;

/// Historical receipt selectors name observations, not Task admission. An
/// existing tombstone stays strict; a raw or another-incarnation row is omitted.
pub(crate) fn qualified_task_recovery_selectors_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<TaskKey>,
) -> Result<BTreeSet<TaskKey>> {
    ensure!(
        scope_facts(
            tx,
            scope,
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOrDeletingRecovery,
        )?
        .is_some(),
        TaskSnapshotError::RetiredScope
    );
    binding(tx, scope)?;
    let mut qualified = BTreeSet::new();
    for key in keys {
        match publication(tx, scope, key)? {
            Some(value) if value.availability == TaskAvailability::Present => {
                qualified.insert(key.clone());
            }
            Some(value) if value.availability == TaskAvailability::Pruned => {
                return Err(TaskSnapshotError::NeedsPreparation(key.clone()).into());
            }
            Some(_) | None => {}
        }
    }
    Ok(qualified)
}
