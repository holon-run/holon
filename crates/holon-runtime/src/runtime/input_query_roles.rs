//! Live Input selectors retain allocations, never their runtime or published root.
use super::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_input_evidence::{InputEvidenceScope, InputQuerySelection},
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
};

#[derive(Default)]
struct RegistryInner {
    next: AtomicU64,
    slots: Mutex<BTreeMap<u64, Slot>>,
}
struct Slot {
    lease: Weak<LeaseInner>,
}
#[derive(Clone, Default)]
pub(super) struct InputQueryRegistry(Arc<RegistryInner>);

struct LeaseInner {
    id: u64,
    scope: InputEvidenceScope,
    owner_epoch: u64,
    selection: InputQuerySelection,
    registry: Weak<RegistryInner>,
    ledger: InputEvidenceBudgetLedger,
}
impl Drop for LeaseInner {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            // A snapshot can release the last upgraded lease under this lock.
            if let Ok(mut slots) = registry.slots.try_lock() {
                slots.remove(&self.id);
            };
        }
    }
}
pub(crate) struct InputQueryLease(Arc<LeaseInner>);
impl InputQueryLease {
    pub(super) fn selection(&self) -> &InputQuerySelection {
        &self.0.selection
    }
}

/// Held through the original writer transaction, not stored in durable coverage.
pub(crate) struct InputQueryRoles {
    pub(super) selection: InputQuerySelection,
    scope: InputEvidenceScope,
    owner_epoch: u64,
    _leases: Vec<Arc<LeaseInner>>,
    ledger: InputEvidenceBudgetLedger,
}
impl std::fmt::Debug for InputQueryRoles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputQueryRoles")
            .field("selection", &self.selection)
            .field("owner_epoch", &self.owner_epoch)
            .finish_non_exhaustive()
    }
}
impl InputQueryRoles {
    pub(super) fn validate_binding(
        &self,
        scope: &InputEvidenceScope,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        ensure!(
            self.scope == *scope && self.owner_epoch > 0 && self.ledger.same_ledger(ledger),
            "Input query roles scope/ledger differs"
        );
        for lease in &self._leases {
            ensure!(
                lease.scope == *scope && lease.ledger.same_ledger(ledger),
                "Input query lease scope/ledger differs"
            );
        }
        Ok(())
    }
}

fn validate_selection_scope(
    scope: &InputEvidenceScope,
    selection: &InputQuerySelection,
) -> Result<()> {
    ensure!(
        scope.identity_incarnation > 0,
        "Input query requires an exact incarnation"
    );
    ensure!(
        selection.required_keys.iter().all(|key| !key.id.is_empty()),
        "Input query selector ID is empty"
    );
    Ok(())
}

impl InputQueryRegistry {
    pub(super) fn register(
        &self,
        scope: &InputEvidenceScope,
        owner_epoch: u64,
        selection: &InputQuerySelection,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<InputQueryLease> {
        ensure!(
            owner_epoch > 0,
            "Input query requires an exact published owner"
        );
        validate_selection_scope(scope, selection)?;
        let mut slots = self
            .0
            .slots
            .lock()
            .map_err(|_| anyhow::anyhow!("Input query registry poisoned"))?;
        slots.retain(|_, slot| slot.lease.strong_count() > 0);
        let mut id = self.0.next.load(Ordering::Relaxed);
        loop {
            let next = id
                .checked_add(1)
                .context("Input query lease ID exhausted")?;
            match self
                .0
                .next
                .compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(current) => id = current,
            }
        }
        let lease = Arc::new(LeaseInner {
            id,
            scope: scope.clone(),
            owner_epoch,
            selection: selection.clone(),
            registry: Arc::downgrade(&self.0),
            ledger: ledger.clone(),
        });
        slots.insert(
            id,
            Slot {
                lease: Arc::downgrade(&lease),
            },
        );
        Ok(InputQueryLease(lease))
    }

    pub(super) fn validate_lease(
        &self,
        lease: &InputQueryLease,
        scope: &InputEvidenceScope,
        owner_epoch: u64,
    ) -> Result<()> {
        ensure!(
            lease.0.scope == *scope
                && lease.0.owner_epoch == owner_epoch
                && Weak::ptr_eq(&lease.0.registry, &Arc::downgrade(&self.0)),
            "Input query lease belongs to another runtime scope or owner"
        );
        Ok(())
    }

    pub(super) fn snapshot(
        &self,
        scope: &InputEvidenceScope,
        owner_epoch: u64,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<InputQueryRoles> {
        ensure!(
            owner_epoch > 0,
            "Input query requires an exact published owner"
        );
        validate_selection_scope(scope, &InputQuerySelection::default())?;
        let mut slots = self
            .0
            .slots
            .lock()
            .map_err(|_| anyhow::anyhow!("Input query registry poisoned"))?;
        slots.retain(|_, slot| slot.lease.strong_count() > 0);
        let mut selection = InputQuerySelection::default();
        let mut leases = Vec::new();
        for slot in slots.values() {
            let Some(lease) = slot.lease.upgrade() else {
                continue;
            };
            if lease.scope != *scope || lease.owner_epoch != owner_epoch {
                continue;
            }
            ensure!(
                lease.ledger.same_ledger(ledger),
                "Input query lease belongs to another ledger"
            );
            validate_selection_scope(scope, &lease.selection)?;
            selection
                .required_keys
                .extend(lease.selection.required_keys.iter().cloned());
            if let Some(after) = lease.selection.birth_after {
                selection.birth_after =
                    Some(selection.birth_after.map_or(after, |base| base.min(after)));
            }
            leases.push(lease);
        }
        slots.retain(|_, slot| slot.lease.strong_count() > 0);
        Ok(InputQueryRoles {
            selection,
            scope: scope.clone(),
            owner_epoch,
            _leases: leases,
            ledger: ledger.clone(),
        })
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "input_query_roles_tests.rs"]
mod tests;
