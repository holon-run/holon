//! Round-level bounded admission for a single provider response.
//!
//! A provider response must pass every quota below before any managed tool
//! execution, command start, task creation, or control tool effect for the
//! round. Any violation fails the whole round with a stable
//! `provider_round_limit_exceeded` reason and no partial execution; see
//! `docs/rfcs/provider-round-admission.md` for the contract.
//!
//! All byte accounting is bounded: values are exact while within budget and
//! become lower bounds once accounting stops at the budget.

use std::io;

use crate::provider::ModelBlock;
use crate::runtime_error::{ProviderRoundLimitExceeded, ProviderRoundLimitQuota};

/// Maximum managed tool calls (`ModelBlock::ToolUse`) in one provider
/// response. Legal, unknown, and malformed names all count.
pub(crate) const MAX_MANAGED_TOOL_CALLS_PER_ROUND: usize = 64;

/// Maximum compact-JSON serialized UTF-8 bytes for one managed tool call
/// `input` value. Equal is accepted; greater is rejected.
pub(crate) const MAX_TOOL_CALL_INPUT_BYTES: u64 = 128 * 1024;

/// Maximum visible payload bytes for a round that contains at least one
/// managed tool call: every `Text.text` byte plus every managed call's
/// `id` + `name` + input bytes. Pure-text rounds are not subject to this
/// quota.
pub(crate) const MAX_ROUND_VISIBLE_PAYLOAD_BYTES: u64 = 256 * 1024;

/// Maximum managed work items for one provider response after expanding
/// batch wrappers: a non-batch managed call counts as one, an
/// `ExecCommandBatch` call counts its raw `items` array length.
pub(crate) const MAX_EXPANDED_MANAGED_WORK_ITEMS_PER_ROUND: usize = 64;

/// Counting writer that stops at a byte budget. When serialization is
/// aborted at the budget the reported count is the budget itself, a lower
/// bound of the real size.
struct BoundedByteCounter {
    budget: u64,
    written: u64,
    truncated: bool,
}

impl BoundedByteCounter {
    fn new(budget: u64) -> Self {
        Self {
            budget,
            written: 0,
            truncated: false,
        }
    }
}

impl io::Write for BoundedByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let chunk = buf.len() as u64;
        match self.written.checked_add(chunk) {
            Some(total) if total <= self.budget => {
                self.written = total;
                Ok(buf.len())
            }
            _ => {
                self.truncated = true;
                self.written = self.budget;
                Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "provider round admission byte budget exceeded",
                ))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Saturating capped addition: any overflow counts as the cap so callers
/// only ever observe values within `cap`.
fn add_capped(current: u64, addend: u64, cap: u64) -> u64 {
    current.checked_add(addend).unwrap_or(u64::MAX).min(cap)
}

fn reject(
    quota: ProviderRoundLimitQuota,
    round: usize,
    limit: u64,
    observed: u64,
    count_is_lower_bound: bool,
    managed_tool_calls: usize,
) -> ProviderRoundLimitExceeded {
    ProviderRoundLimitExceeded {
        quota,
        round,
        limit,
        observed,
        count_is_lower_bound,
        managed_tool_calls,
    }
}

/// Admit one fully parsed provider response before any round record,
/// transcript entry, or tool execution is produced from it.
///
/// `round` is the provider round number within the turn, used only as
/// trusted diagnostic context in the rejection.
pub(crate) fn admit_provider_round(
    round: usize,
    blocks: &[ModelBlock],
) -> Result<(), ProviderRoundLimitExceeded> {
    let payload_cap = MAX_ROUND_VISIBLE_PAYLOAD_BYTES + 1;
    let mut managed_tool_calls = 0usize;
    let mut expanded_work_items = 0usize;
    // Capped at the payload limit plus one: exact while within the limit and
    // a lower bound above it.
    let mut payload_bytes = 0u64;
    // The visible payload quota only applies once the round contains at
    // least one managed tool call.
    let mut payload_armed = false;

    for block in blocks {
        match block {
            ModelBlock::Text { text } => {
                payload_bytes = add_capped(payload_bytes, text.len() as u64, payload_cap);
                if payload_armed && payload_bytes > MAX_ROUND_VISIBLE_PAYLOAD_BYTES {
                    return Err(reject(
                        ProviderRoundLimitQuota::RoundVisiblePayloadBytes,
                        round,
                        MAX_ROUND_VISIBLE_PAYLOAD_BYTES,
                        payload_bytes,
                        true,
                        managed_tool_calls,
                    ));
                }
            }
            ModelBlock::ToolUse {
                id, name, input, ..
            } => {
                managed_tool_calls += 1;
                if managed_tool_calls > MAX_MANAGED_TOOL_CALLS_PER_ROUND {
                    return Err(reject(
                        ProviderRoundLimitQuota::ManagedToolCalls,
                        round,
                        MAX_MANAGED_TOOL_CALLS_PER_ROUND as u64,
                        managed_tool_calls as u64,
                        true,
                        managed_tool_calls,
                    ));
                }
                payload_armed = true;
                payload_bytes =
                    add_capped(payload_bytes, (id.len() + name.len()) as u64, payload_cap);
                if payload_bytes > MAX_ROUND_VISIBLE_PAYLOAD_BYTES {
                    return Err(reject(
                        ProviderRoundLimitQuota::RoundVisiblePayloadBytes,
                        round,
                        MAX_ROUND_VISIBLE_PAYLOAD_BYTES,
                        payload_bytes,
                        true,
                        managed_tool_calls,
                    ));
                }

                // One bounded compact-JSON measurement pass shared by the
                // per-call and round payload quotas. The budget is the
                // smaller unresolved quota: writing exactly the budget is
                // still accepted, and any write crossing it means that
                // quota was exceeded by the serialized input.
                let remaining_round = MAX_ROUND_VISIBLE_PAYLOAD_BYTES.saturating_sub(payload_bytes);
                let cap = remaining_round.min(MAX_TOOL_CALL_INPUT_BYTES);
                let mut counter = BoundedByteCounter::new(cap);
                if serde_json::to_writer(&mut counter, input).is_err() {
                    counter.truncated = true;
                }
                if counter.truncated {
                    if cap == MAX_TOOL_CALL_INPUT_BYTES {
                        // Per-call budget exhausted; the round payload
                        // still had at least this much room.
                        return Err(reject(
                            ProviderRoundLimitQuota::ToolCallInputBytes,
                            round,
                            MAX_TOOL_CALL_INPUT_BYTES,
                            MAX_TOOL_CALL_INPUT_BYTES.saturating_add(1),
                            true,
                            managed_tool_calls,
                        ));
                    }
                    // Round payload budget exhausted first.
                    return Err(reject(
                        ProviderRoundLimitQuota::RoundVisiblePayloadBytes,
                        round,
                        MAX_ROUND_VISIBLE_PAYLOAD_BYTES,
                        MAX_ROUND_VISIBLE_PAYLOAD_BYTES.saturating_add(1),
                        true,
                        managed_tool_calls,
                    ));
                }
                payload_bytes = add_capped(payload_bytes, counter.written, payload_cap);
                if payload_bytes > MAX_ROUND_VISIBLE_PAYLOAD_BYTES {
                    return Err(reject(
                        ProviderRoundLimitQuota::RoundVisiblePayloadBytes,
                        round,
                        MAX_ROUND_VISIBLE_PAYLOAD_BYTES,
                        payload_bytes,
                        false,
                        managed_tool_calls,
                    ));
                }

                // Raw byte quotas precede the shared, side-effect-free
                // parser shape recovery. Only genuinely unrecoverable
                // batches count as one and keep invalid_tool_input.
                if name == holon_tools::builtins::exec_command_batch::NAME {
                    match holon_tools::builtins::exec_command_batch::batch_item_count(input) {
                        Some(item_count) => {
                            if item_count > holon_tools::builtins::exec_command_batch::MAX_ITEMS {
                                return Err(reject(
                                    ProviderRoundLimitQuota::BatchItems,
                                    round,
                                    holon_tools::builtins::exec_command_batch::MAX_ITEMS as u64,
                                    item_count as u64,
                                    false,
                                    managed_tool_calls,
                                ));
                            }
                            expanded_work_items = expanded_work_items.saturating_add(item_count);
                        }
                        None => {
                            expanded_work_items = expanded_work_items.saturating_add(1);
                        }
                    }
                } else {
                    expanded_work_items = expanded_work_items.saturating_add(1);
                }
                if expanded_work_items > MAX_EXPANDED_MANAGED_WORK_ITEMS_PER_ROUND {
                    return Err(reject(
                        ProviderRoundLimitQuota::ExpandedWorkItems,
                        round,
                        MAX_EXPANDED_MANAGED_WORK_ITEMS_PER_ROUND as u64,
                        expanded_work_items as u64,
                        true,
                        managed_tool_calls,
                    ));
                }
            }
            ModelBlock::Citations { .. }
            | ModelBlock::ProviderToolUse { .. }
            | ModelBlock::ProviderToolResult { .. }
            | ModelBlock::Thinking { .. }
            | ModelBlock::ReasoningText { .. }
            | ModelBlock::RedactedThinking { .. } => {}
        }
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
