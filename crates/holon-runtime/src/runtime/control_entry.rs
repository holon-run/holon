//! Freeze Control identity and provenance once at the authorized entry.

use super::*;
use crate::runtime_db::control_transition::{ControlInvocation, ControlKey, ControlSource};

pub(crate) fn queued_control_action(body: &MessageBody) -> Option<ControlAction> {
    match body {
        MessageBody::Text { text } if text == "start" => Some(ControlAction::Start),
        MessageBody::Text { text } if text == "stop" => Some(ControlAction::Stop),
        _ => None,
    }
}

impl RuntimeHandle {
    /// Only a Host-owned, already-admitted retirement handoff calls this path.
    pub(crate) async fn apply_host_admitted_control(
        &self,
        key: ControlKey,
        invocation: ControlInvocation,
        admission: super::execution_admission::ExecutionLease,
    ) -> Result<()> {
        let _admission = admission;
        self.apply_frozen_control_command(key, invocation).await
    }

    pub(crate) fn freeze_direct_control(
        &self,
        action: ControlAction,
        authority_class: AuthorityClass,
    ) -> (ControlKey, ControlInvocation) {
        (
            ControlKey {
                agent_id: self.inner.mutation_owner.agent_id().to_owned(),
                identity_incarnation: self.inner.identity_incarnation,
                command_id: crate::ids::audit_event_id(),
            },
            ControlInvocation {
                action,
                source: ControlSource::DirectApi,
                authority_class,
            },
        )
    }

    fn freeze_message_control(
        &self,
        message: &MessageEnvelope,
        action: ControlAction,
    ) -> Result<(ControlKey, ControlInvocation)> {
        anyhow::ensure!(
            message.kind == MessageKind::Control
                && message.agent_id == self.inner.mutation_owner.agent_id()
                && !message.id.is_empty(),
            "Control message has a different canonical scope"
        );
        Ok((
            ControlKey {
                agent_id: message.agent_id.clone(),
                identity_incarnation: self.inner.identity_incarnation,
                command_id: format!("control-message/v1:{}", message.id),
            },
            ControlInvocation {
                action,
                source: ControlSource::ControlMessage {
                    message_id: message.id.clone(),
                },
                authority_class: message.authority_class,
            },
        ))
    }

    pub(super) async fn control_message(
        &self,
        message: &MessageEnvelope,
        action: ControlAction,
    ) -> Result<()> {
        let (key, invocation) = self.freeze_message_control(message, action)?;
        let admission = self.execution_admission_lease()?;
        self.control_command_admitted(key, invocation, admission)
            .await
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
