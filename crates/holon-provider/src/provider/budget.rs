pub use crate::budget::*;

use serde_json::Value;

use super::ContextRetryPreview;

/// Compare two full wire requests with the same route's output policy.
pub(crate) fn preview_context_retry(
    context_window_tokens: Option<usize>,
    requested_output_tokens: u32,
    previous_body: &Value,
    candidate_body: &Value,
    output_fields: &[&str],
) -> Option<ContextRetryPreview> {
    let previous = estimate_context_budget(
        context_window_tokens,
        requested_output_tokens,
        previous_body,
        output_fields,
    )?;
    let effective_output_tokens = effective_output_tokens(
        context_window_tokens,
        requested_output_tokens,
        candidate_body,
        output_fields,
    );
    // The estimator excludes the output-limit field, so it needn't be
    // rewritten in the candidate body to evaluate the budget.
    let candidate = estimate_context_budget(
        context_window_tokens,
        effective_output_tokens,
        candidate_body,
        output_fields,
    )?;
    Some(ContextRetryPreview {
        previous_input_tokens: previous.estimated_input_tokens,
        candidate_input_tokens: candidate.estimated_input_tokens,
        requested_output_tokens,
        effective_output_tokens,
        fits: effective_output_tokens > 0 && candidate.overflow_tokens() == 0,
        smaller: candidate.estimated_input_tokens < previous.estimated_input_tokens,
    })
}

#[cfg(test)]
mod tests;
