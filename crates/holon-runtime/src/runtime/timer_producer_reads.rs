//! Original Timer producer copies retain no Root, storage or physical handle.
use super::resident_scheduling::CapturedScheduling;
use crate::types::TimerRecord;
use anyhow::{ensure, Context, Result};

pub(in crate::runtime) struct OwnedTimerProducerRead {
    pub timer: TimerRecord,
}

impl OwnedTimerProducerRead {
    pub(in crate::runtime) fn from_selected(
        selected: &CapturedScheduling,
        id: &str,
        previous: Option<&TimerRecord>,
    ) -> Result<Self> {
        let timer = selected
            .timer(id)?
            .context("Timer producer has no qualified Timer")?;
        ensure!(
            timer.agent_id == selected.scope.agent_id,
            "Timer producer scope differs"
        );
        if let Some(previous) = previous {
            ensure!(
                previous.id == timer.id
                    && previous.agent_id == timer.agent_id
                    && previous.created_at == timer.created_at,
                "Timer producer belongs to another original generation"
            );
        }
        Ok(Self {
            timer: timer.clone(),
        })
    }
}
