//! Original Timer mutation routing from selected records in one published root.
use super::{
    resident_scheduling::{CapturedScheduling, SchedulingWakeStatus},
    resident_work::CapturedWork,
};
use crate::{
    runtime_db::{TimerWakeRecord, TimerWakeStatus},
    types::TimerRecord,
};
use anyhow::{ensure, Result};

pub(in crate::runtime) struct TimerMutationRead {
    pub timer: TimerRecord,
    pub pending: Option<TimerWakeRecord>,
    pub work_item_id: Option<String>,
}
impl TimerMutationRead {
    pub(in crate::runtime) fn from_selected(
        scheduling: &CapturedScheduling,
        work: Option<&CapturedWork>,
        timer_id: &str,
        previous: Option<&TimerRecord>,
    ) -> Result<Option<Self>> {
        if let Some(work) = work {
            ensure!(
                work.scope == scheduling.scope,
                "Timer routing domains have different scopes"
            );
        }
        let Some(timer) = scheduling.timer(timer_id)? else {
            return Ok(None);
        };
        if let Some(previous) = previous {
            ensure!(
                previous.id == timer.id
                    && previous.agent_id == timer.agent_id
                    && previous.created_at == timer.created_at,
                "Timer fire belongs to another original generation"
            );
        }
        let pending = scheduling.pending_wake(timer_id)?;
        ensure!(
            pending.is_none_or(|wake| wake.status == SchedulingWakeStatus::Pending
                && wake.agent_id == scheduling.scope.agent_id),
            "Timer route has another pending Wake owner/state"
        );
        let work_item_id = work
            .map(|work| work.timer_wait_work_item_id(timer_id))
            .transpose()?
            .flatten();
        Ok(Some(Self {
            timer: timer.clone(),
            pending: pending.map(|wake| TimerWakeRecord {
                timer_id: wake.timer_id.clone(),
                message_id: wake.message_id.clone(),
                fire_count: wake.fire_count,
                status: TimerWakeStatus::Pending,
                created_at: wake.created_at,
                updated_at: wake.updated_at,
                incorporated_at: wake.incorporated_at,
                cancelled_at: wake.cancelled_at,
            }),
            work_item_id: work_item_id.map(str::to_owned),
        }))
    }
}

/// Only a complete pending-Wake relation selects incorporation for this claim.
/// The original Queue TX remains responsible for the actual write and ACK.
pub(in crate::runtime) struct TimerWakeClaimRead {
    pub claim: crate::runtime_db::transitions::TimerWakeClaim,
}
impl TimerWakeClaimRead {
    pub(in crate::runtime) fn from_selected(
        scheduling: &CapturedScheduling,
        work: &CapturedWork,
        message: &crate::types::MessageEnvelope,
    ) -> Result<Option<Self>> {
        let crate::types::MessageOrigin::Timer { timer_id } = &message.origin else {
            return Ok(None);
        };
        ensure!(
            work.scope == scheduling.scope && message.agent_id == scheduling.scope.agent_id,
            "Timer claim domains/source have different scopes"
        );
        let Some(wake) = scheduling.pending_wake(timer_id)? else {
            return Ok(None);
        };
        ensure!(
            wake.agent_id == scheduling.scope.agent_id
                && wake.status == SchedulingWakeStatus::Pending,
            "Timer claim selected another Wake owner/state"
        );
        if wake.message_id != message.id {
            return Ok(None);
        }
        Ok(Some(Self {
            claim: crate::runtime_db::transitions::TimerWakeClaim {
                timer_id: timer_id.clone(),
                message_id: message.id.clone(),
                fire_count: wake.fire_count,
            },
        }))
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "timer_mutation_reads_tests.rs"]
mod tests;
