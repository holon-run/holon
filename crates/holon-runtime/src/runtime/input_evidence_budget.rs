//! Structural resident-state window limits shared across a runtime host.

use crate::config::StateMemoryLimits;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum InputEvidenceBudgetError {
    #[error("invalid memory budget input: {0}")]
    InvalidInput(&'static str),
}

#[derive(Debug, Clone)]
pub struct InputEvidenceBudgetLedger {
    limits: Arc<StateMemoryLimits>,
}

impl Default for InputEvidenceBudgetLedger {
    fn default() -> Self {
        Self {
            limits: Arc::new(StateMemoryLimits::default()),
        }
    }
}

impl InputEvidenceBudgetLedger {
    pub fn new(limits: StateMemoryLimits) -> Result<Self, InputEvidenceBudgetError> {
        limits
            .validate()
            .map_err(|_| InputEvidenceBudgetError::InvalidInput("limits must be positive"))?;
        Ok(Self {
            limits: Arc::new(limits),
        })
    }

    pub(crate) fn limits(&self) -> StateMemoryLimits {
        *self.limits
    }

    pub(crate) fn same_ledger(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.limits, &other.limits)
    }
}
