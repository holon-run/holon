//! Materialize closure evidence under the runtime's read budget.

use crate::types::ClosureDecision;
use holon_domain::closure;

pub(super) use holon_domain::closure::ClosureFacts;
pub(crate) use holon_domain::closure::{runtime_error_active, runtime_error_active_at};

fn push_evidence(evidence: &mut Vec<String>, value: std::fmt::Arguments<'_>) -> anyhow::Result<()> {
    evidence.push(value.to_string());
    Ok(())
}

pub(super) fn derive_closure_decision(facts: ClosureFacts) -> anyhow::Result<ClosureDecision> {
    closure::derive_closure_decision(facts, push_evidence)
}
