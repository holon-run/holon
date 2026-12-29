use super::*;
use crate::runtime::resident_input_evidence::{
    InputEvidenceFamily as Family, InputEvidenceKey as Key, PreparedInputEvidence as Fact,
};
use crate::runtime_db::prepared_input_evidence::PreparedInputEvidence;

impl RuntimeMutation {
    pub(super) async fn tool_result_barrier(
        &mut self,
        record: &ToolExecutionRecord,
    ) -> Result<Option<TurnRecord>> {
        if record.call_binding.is_some() {
            return Ok(None);
        }
        if !matches!(
            record.status,
            ToolExecutionStatus::Success | ToolExecutionStatus::Error
        ) || record.tool_name != crate::tool::names::EXEC_COMMAND
        {
            return Ok(None);
        }
        let Some(turn_id) = self.state.current_turn_id.as_deref() else {
            return Ok(None);
        };
        anyhow::ensure!(
            record.turn_id.as_deref() == Some(turn_id)
                && record.turn_index == self.state.turn_index,
            "Tool result does not belong to the current Turn"
        );
        let key = Key::new(Family::Turn, turn_id);
        let inputs = self.capture_scoped_input_roots_read(
            "turn_barrier.tool_result",
            std::collections::BTreeSet::from([key.clone()]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let Some(prior) = inputs.lookup(&key)? else {
            return Ok(None);
        };
        let Fact::Turn(prior) = &prior.record else {
            anyhow::bail!("Tool result prior is not a Turn");
        };
        if prior.terminal.is_some() || !prior.external_side_effect_possible {
            return Ok(None);
        }
        Ok(Some(prior.clone()))
    }

    #[inline(never)]
    pub(in crate::runtime) fn set_current_turn_external_side_effect_possible<'a>(
        &'a mut self,
        tool_name: &'a str,
        possible: bool,
        turn_tool_call: Option<(&'a str, &'a str)>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.set_current_turn_external_side_effect_possible_inner(
            tool_name,
            possible,
            turn_tool_call,
        ))
    }

    async fn set_current_turn_external_side_effect_possible_inner(
        &mut self,
        tool_name: &str,
        possible: bool,
        turn_tool_call: Option<(&str, &str)>,
    ) -> Result<()> {
        if let Some((expected_turn, _)) = turn_tool_call {
            anyhow::ensure!(
                self.state.current_turn_id.as_deref() == Some(expected_turn),
                "external tool call no longer owns the current Turn"
            );
        }
        let Some(turn_id) = self.state.current_turn_id.clone() else {
            return Ok(());
        };
        let tool_call_id = turn_tool_call.map(|(_, tool_call_id)| tool_call_id);
        let key = Key::new(Family::Turn, &turn_id);
        let inputs = self.capture_scoped_input_roots_read(
            "turn_barrier.external_side_effect",
            std::collections::BTreeSet::from([key.clone()]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let Some(prior) = inputs.lookup(&key)? else {
            anyhow::ensure!(
                tool_call_id.is_none(),
                "external tool call has no qualified Turn"
            );
            return Ok(());
        };
        let Fact::Turn(prior) = &prior.record else {
            anyhow::bail!("Turn barrier prior has another family");
        };
        if possible && (tool_call_id.is_some() || prior.external_side_effect_tool_call_id.is_some())
        {
            anyhow::ensure!(
                prior.terminal.is_none() && !prior.external_side_effect_possible,
                "Turn already has an unresolved external tool call"
            );
        }
        if prior.terminal.is_some() || prior.external_side_effect_possible == possible {
            return Ok(());
        }
        let scope = self.input_evidence_scope();
        let prepared = PreparedInputEvidence::turn_barrier(
            scope.clone(),
            crate::ids::audit_event_id(),
            Utc::now(),
            prior,
            possible,
            tool_call_id,
        )?;
        self.commit_prepared_evidence(prepared, None).await?;
        let (kind, recovery_policy) = if possible {
            (
                "external_command_no_replay_barrier",
                "never_replay_unknown_external_side_effect",
            )
        } else {
            (
                "external_command_checkpoint_durable",
                "resume_from_durable_tool_result",
            )
        };
        self.append_original_audit_event(AuditEvent::legacy(
            kind,
            serde_json::json!({
                "agent_id": scope.agent_id,
                "turn_id": turn_id,
                "tool_name": tool_name,
                "recovery_policy": recovery_policy,
            }),
        ))
        .await
    }
}
