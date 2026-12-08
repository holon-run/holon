//! Internal Trigger decisions borrow complete facts from one publication.
use super::{
    resident_scheduling::{CapturedScheduling, SchedulingCaptureRequest, SchedulingReadError},
    resident_work::CapturedWork,
    RuntimeHandle,
};
use crate::{
    runtime_error::{RuntimeError, RuntimeErrorDomain},
    types::{AgentState, ExternalTriggerRecord, ExternalTriggerScope},
};
use anyhow::{ensure, Result};
use std::sync::Arc;

pub(in crate::runtime) struct ActiveTriggerDecisionRead {
    pub records: Vec<ExternalTriggerRecord>,
}
impl ActiveTriggerDecisionRead {
    pub(in crate::runtime) fn from_selected(
        scheduling: &CapturedScheduling,
        work: &CapturedWork,
    ) -> Result<Self> {
        ensure!(work.scope == scheduling.scope, "Trigger/Work scopes differ");
        let trigger = scheduling.active_default_trigger()?;
        Ok(Self {
            records: trigger.cloned().into_iter().collect(),
        })
    }
}

pub(in crate::runtime) struct CommandTriggerRead {
    pub url: Option<String>,
}
impl CommandTriggerRead {
    pub(in crate::runtime) fn from_selected(
        scheduling: &CapturedScheduling,
        base_url: &str,
    ) -> Result<Self> {
        let trigger = scheduling.active_default_trigger()?;
        let token = trigger
            .filter(|trigger| trigger.scope == ExternalTriggerScope::Agent)
            .and_then(|trigger| trigger.token.as_deref());
        let Some(token) = token else {
            return Ok(Self { url: None });
        };
        Ok(Self {
            url: Some(crate::callbacks::build_callback_url(
                base_url,
                &trigger.unwrap().delivery_mode,
                token,
            )),
        })
    }
}
impl RuntimeHandle {
    pub(in crate::runtime) async fn acquire_command_trigger_read(
        &self,
        agent_id: &str,
    ) -> Result<(Arc<AgentState>, CommandTriggerRead)> {
        let mut owner = self.begin_mutation().await?;
        let request = SchedulingCaptureRequest {
            include_live: true,
            history_limit: 0,
            required_keys: Default::default(),
        };
        let read = match owner.capture_scheduling_read(&request) {
            Ok(read) => read,
            Err(error) if command_scheduling_needs_preparation(&error) => {
                // Preparation replaces the shared domain, including its history coverage.
                if let Err(prep_error) = owner
                    .prepare_owner_scheduling_request(&SchedulingCaptureRequest::current())
                    .await
                {
                    if matches!(
                        prep_error.downcast_ref::<crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError>(),
                        Some(
                            crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError::CanonicalChanged(_)
                                | crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError::RevisionMismatch { .. }
                        )
                    ) {
                        owner
                            .reload_owner_scheduling_request(&SchedulingCaptureRequest::current())
                            .await
                            .map_err(command_scheduling_preparation_error)?;
                    } else {
                        return Err(command_scheduling_preparation_error(prep_error));
                    }
                }
                owner
                    .capture_scheduling_read(&request)
                    .map_err(command_scheduling_preparation_error)?
            }
            Err(error) => return Err(error),
        };
        ensure!(
            read.state.id == agent_id && read.scheduling.scope.agent_id == agent_id,
            "Command Trigger scope differs"
        );
        let trigger =
            CommandTriggerRead::from_selected(&read.scheduling, &self.inner.callback_base_url)?;
        Ok((read.state, trigger))
    }
}

fn command_scheduling_needs_preparation(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<SchedulingReadError>(),
        Some(
            SchedulingReadError::IncompleteLive
                | SchedulingReadError::NeedsPreparation(_)
                | SchedulingReadError::NeedsHistory
        )
    )
}

fn command_scheduling_preparation_error(error: anyhow::Error) -> anyhow::Error {
    use crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError;

    if command_scheduling_needs_preparation(&error)
        || matches!(
            error.downcast_ref::<SchedulingSnapshotError>(),
            Some(
                SchedulingSnapshotError::NeedsPreparation(_)
                    | SchedulingSnapshotError::CanonicalChanged(_)
            )
        )
    {
        return error.context(
            RuntimeError::new(
                RuntimeErrorDomain::Runtime,
                "command_scheduling_unavailable",
                "Scheduling could not be prepared before command start",
            )
            .with_safe_context("stage", "command_admission"),
        );
    }
    error.context("failed to prepare Scheduling before command start")
}
