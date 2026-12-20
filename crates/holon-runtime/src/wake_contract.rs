//! Wait-trigger matching contract.

use crate::types::{MessageEnvelope, WaitConditionRecord};
use anyhow::Result;
use holon_domain::wake_matching::{self, WaitTriggerSelection as BorrowedWaitTriggerSelection};

pub(crate) use holon_domain::agent_message_reply_reference;
pub(crate) use holon_domain::wake_matching::{
    authoritative_wait_correlation, has_operator_queue_authority, is_agent_message,
    matching_wake_source, trigger_wait_order, WakeMatch,
};

pub(crate) type WaitTriggerSelection<'a> = wake_matching::WaitTriggerSelection<'a, String>;

pub(crate) fn select_wait_to_trigger<'a>(
    message: &'a MessageEnvelope,
    conditions: &'a [WaitConditionRecord],
) -> Result<WaitTriggerSelection<'a>> {
    Ok(
        match wake_matching::select_wait_to_trigger(message, conditions) {
            BorrowedWaitTriggerSelection::Match { condition, wake } => {
                WaitTriggerSelection::Match { condition, wake }
            }
            BorrowedWaitTriggerSelection::StaleExact { wait_id } => {
                WaitTriggerSelection::StaleExact {
                    wait_id: wait_id.to_owned(),
                }
            }
            BorrowedWaitTriggerSelection::NoMatch => WaitTriggerSelection::NoMatch,
        },
    )
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
