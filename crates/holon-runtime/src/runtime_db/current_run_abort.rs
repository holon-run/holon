//! A current-run cancellation is a durable input fence, not a lifecycle Stop.

use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::{
    domain::execution_protocol::{ExecutionAttempt, ExecutionAttemptState},
    runtime_db::transitions::AgentStateMutation,
};

pub(super) const CURRENT_ABORT_INTENT_SQL: &str = "
SELECT EXISTS(
    SELECT 1 FROM current_run_abort_intents i
    WHERE i.agent_id=?1 AND i.identity_incarnation=?2
      AND (i.source_message_id=?3 OR EXISTS(
        SELECT 1 FROM execution_protocol_attempts a
        WHERE a.agent_id=i.agent_id
          AND json_extract(a.payload_json,'$.source_message_id')=?3
          AND json_extract(a.payload_json,'$.run_id')=i.run_id)))";

pub(super) const HISTORICAL_ABORTED_TURN_SQL: &str = "
SELECT EXISTS(
    SELECT 1 FROM turn_records t
    WHERE t.agent_id=?1
      AND CASE WHEN json_valid(t.payload_json)
          THEN json_extract(t.payload_json,'$.terminal.reason')='operator_aborted'
            AND json_extract(t.payload_json,'$.terminal.kind') IN ('interrupted','aborted')
          ELSE 1 END
      AND (json_extract(t.payload_json,'$.trigger.message_id')=?2
           OR EXISTS(SELECT 1 FROM json_each(t.payload_json,'$.input_message_ids')
                     WHERE value=?2)))";

/// Materializes `idx_turn_records_operator_abort_candidates` once per check so:
/// - agents with zero operator-aborted/corrupt turns perform one empty B-tree
///   probe and return `0` without touching `execution_protocol_attempts`;
/// - agents with `K >= 1` historical operator-aborted turns scan
///   `execution_protocol_attempts` at most once (filtering by
///   `source_message_id = ?2` first) instead of `K` nested-loop passes.
pub(super) const HISTORICAL_ABORTED_ATTEMPT_TURN_SQL: &str = "
WITH aborted_turns AS MATERIALIZED (
    SELECT t.turn_id
    FROM turn_records t
    WHERE t.agent_id=?1
      AND CASE WHEN json_valid(t.payload_json)
          THEN json_extract(t.payload_json,'$.terminal.reason')='operator_aborted'
            AND json_extract(t.payload_json,'$.terminal.kind') IN ('interrupted','aborted')
          ELSE 1 END
      AND json_extract(t.payload_json,'$.terminal.reason')='operator_aborted'
)
SELECT CASE
    WHEN NOT EXISTS (SELECT 1 FROM aborted_turns) THEN 0
    ELSE EXISTS (
        SELECT 1 FROM execution_protocol_attempts a
        WHERE a.agent_id=?1
          AND json_extract(a.payload_json,'$.source_message_id')=?2
          AND json_extract(a.payload_json,'$.turn_id') IN (SELECT turn_id FROM aborted_turns)
    )
END";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CurrentRunAbortIntent {
    pub agent_id: String,
    pub identity_incarnation: u64,
    pub owner_epoch: u64,
    pub run_id: String,
    pub runtime_lease_id: String,
    pub activation_id: Option<String>,
    pub source_message_id: String,
    pub turn_id: Option<String>,
    pub stop_after_abort: bool,
    pub requested_at: chrono::DateTime<chrono::Utc>,
}

pub(crate) fn settle_attempt(
    attempt: &ExecutionAttempt,
    at: chrono::DateTime<chrono::Utc>,
) -> crate::domain::execution_protocol::ExecutionProtocolCommand {
    use crate::domain::execution_protocol::*;
    let reason = "operator_aborted".to_owned();
    let outcome = if attempt.binding.is_command() {
        ExecutionOutcome::Command(CommandResult::Unsupported { reason })
    } else {
        ExecutionOutcome::Turn(TurnSettlement {
            outcome: TurnOutcome::Interrupted {
                interruption: TurnInterruption::Aborted { reason },
            },
            work_item_effect: attempt
                .binding
                .work_item_id()
                .map(|_| TurnWorkItemEffect::Continue),
        })
    };
    ExecutionProtocolCommand::Settle(SettleExecution {
        outcome: ExecutionOutcomeRecord {
            outcome_id: format!("outcome:operator_aborted:{}", attempt.attempt_id),
            attempt_id: attempt.attempt_id.clone(),
            outcome,
            created_at: at.to_rfc3339(),
        },
    })
}

pub(crate) fn validate_terminal_tx(
    tx: &Transaction<'_>,
    turn: &crate::types::TurnRecord,
) -> Result<()> {
    validate_terminal_with_trigger_fence_tx(tx, turn).map(|_| ())
}

pub(crate) fn validate_terminal_with_trigger_fence_tx<'a>(
    tx: &Transaction<'_>,
    turn: &'a crate::types::TurnRecord,
) -> Result<(Option<&'a str>, bool)> {
    let trigger = turn
        .trigger
        .as_ref()
        .and_then(|trigger| trigger.message_id.as_deref());
    let fenced = turn_abort_intent_tx(tx, &turn.agent_id, &turn.turn_id, trigger)?
        || match trigger {
            Some(source) => input_aborted_tx(tx, &turn.agent_id, source)?,
            None => false,
        };
    if fenced {
        ensure!(
            turn.terminal.as_ref().is_some_and(|terminal| terminal.kind
                == crate::types::TurnTerminalKind::Aborted
                && terminal.reason.as_deref() == Some("operator_aborted")),
            "operator-aborted input cannot commit a different terminal"
        );
        let committed: Option<String> = tx
            .query_row(
                "SELECT json_extract(payload_json,'$.terminal') FROM turn_records
             WHERE agent_id=?1 AND turn_id=?2 AND terminal_kind='aborted'
               AND json_extract(payload_json,'$.terminal.reason')='operator_aborted'",
                params![turn.agent_id, turn.turn_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(committed) = committed {
            if serde_json::from_str::<serde_json::Value>(&committed)?
                != serde_json::to_value(&turn.terminal)?
            {
                return Err(super::RuntimeStateTransitionConflict::concurrent_mutation(
                    "turn_terminal",
                    &turn.turn_id,
                )
                .into());
            }
        }
    }
    Ok((trigger, fenced))
}

pub(super) fn persist_intent_tx(
    tx: &Transaction<'_>,
    intent: &CurrentRunAbortIntent,
    state: &AgentStateMutation,
) -> Result<()> {
    let expected = state
        .expected
        .as_deref()
        .context("abort requires original State")?;
    ensure!(
        intent.agent_id == expected.id
            && intent.identity_incarnation > 0
            && !intent.runtime_lease_id.is_empty()
            && !intent.source_message_id.is_empty()
            && expected.current_run_id.as_deref() == Some(intent.run_id.as_str())
            && expected.current_turn_id == intent.turn_id
            && state.record.current_run_id.is_none()
            && (state.record.status == crate::types::AgentStatus::Stopped)
                == intent.stop_after_abort,
        "current-run abort identity changed"
    );
    if let Some(activation_id) = &intent.activation_id {
        let payload: String = tx.query_row(
            "SELECT payload_json FROM execution_protocol_attempts
             WHERE agent_id=?1 AND attempt_id=?2",
            params![intent.agent_id, activation_id],
            |row| row.get(0),
        )?;
        let attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
        ensure!(
            attempt.state == ExecutionAttemptState::Open
                // Open admission precedes the physical run; settlement may
                // attach its run id later. State CAS fences the current run.
                && attempt
                    .run_id
                    .as_deref()
                    .is_none_or(|run_id| run_id == intent.run_id)
                && attempt.source_message_id.as_deref() == Some(intent.source_message_id.as_str()),
            "current-run abort attempt changed"
        );
    }
    let queued: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM queue_entries
         WHERE agent_id=?1 AND message_id=?2 AND status='dequeued')",
        params![intent.agent_id, intent.source_message_id],
        |row| row.get(0),
    )?;
    ensure!(queued, "current-run abort source is no longer claimed");
    tx.execute(
        "INSERT INTO current_run_abort_intents
         (agent_id,identity_incarnation,run_id,source_message_id,payload_json)
         VALUES (?1,?2,?3,?4,?5)",
        params![
            intent.agent_id,
            intent.identity_incarnation,
            intent.run_id,
            intent.source_message_id,
            serde_json::to_string(intent)?
        ],
    )?;
    Ok(())
}

fn identity_incarnation_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<u64>> {
    let incarnation: Option<u64> = tx
        .query_row(
            "SELECT CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1
                         WHEN json_type(payload_json,'$.incarnation')='integer'
                         THEN json_extract(payload_json,'$.incarnation') END
             FROM agent_identities WHERE agent_id=?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    ensure!(incarnation != Some(0), "invalid agent identity incarnation");
    Ok(incarnation)
}

/// A broad input fence (including historical and live-input matches) is
/// sufficient to reject completion, but cannot authorize an abort retry.
pub(crate) fn exact_abort_intent_tx(
    tx: &Transaction<'_>,
    turn: &crate::types::TurnRecord,
    message_id: &str,
    activation_id: Option<&str>,
) -> Result<CurrentRunAbortIntent> {
    let incarnation =
        identity_incarnation_tx(tx, &turn.agent_id)?.context("missing abort identity")?;
    let run_id = turn.run_id.as_deref().context("missing aborted run")?;
    let payload: String = tx.query_row(
        "SELECT payload_json FROM current_run_abort_intents
         WHERE agent_id=?1 AND identity_incarnation=?2 AND run_id=?3 AND source_message_id=?4",
        params![turn.agent_id, incarnation, run_id, message_id],
        |row| row.get(0),
    )?;
    let intent: CurrentRunAbortIntent = serde_json::from_str(&payload)?;
    ensure!(
        intent.agent_id == turn.agent_id
            && intent.identity_incarnation == incarnation
            && intent.run_id == run_id
            && intent.source_message_id == message_id
            && intent.turn_id.as_deref() == Some(turn.turn_id.as_str())
            && intent.activation_id.as_deref() == activation_id,
        "terminal settlement abort intent does not match the original Turn"
    );
    Ok(intent)
}

/// Includes live-input attempts attached to the original physical run. A new
/// operator submission has a new message identity and is not fenced.
pub(crate) fn input_aborted_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
) -> Result<bool> {
    let Some(incarnation) = identity_incarnation_tx(tx, agent_id)? else {
        return Ok(false);
    };
    let fenced = tx.query_row(
        CURRENT_ABORT_INTENT_SQL,
        params![agent_id, incarnation, message_id],
        |row| row.get(0),
    )?;
    if fenced {
        return Ok(true);
    }
    // Compatibility is based on the exact attached attempt/Turn, never a
    // matching prompt, timestamp, WorkItem, or an unqualified reason string.
    // The direct Turn match also covers records persisted before this fence
    // existed, where an operator abort settled as plain Interrupted.
    Ok(tx.query_row(
        HISTORICAL_ABORTED_TURN_SQL,
        params![agent_id, message_id],
        |row| row.get(0),
    )? || tx.query_row(
        HISTORICAL_ABORTED_ATTEMPT_TURN_SQL,
        params![agent_id, message_id],
        |row| row.get(0),
    )?)
}

/// An unsettled Turn is fenced by its exact abort intent: the intent recorded
/// for this Turn's run, or for one of the inputs this Turn actually consumed.
pub(crate) fn turn_abort_intent_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_id: &str,
    trigger_message_id: Option<&str>,
) -> Result<bool> {
    let by_turn: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM current_run_abort_intents
         WHERE agent_id=?1 AND json_extract(payload_json,'$.turn_id')=?2)",
        params![agent_id, turn_id],
        |row| row.get(0),
    )?;
    if by_turn {
        return Ok(true);
    }
    let Some(message_id) = trigger_message_id else {
        return Ok(false);
    };
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM current_run_abort_intents
         WHERE agent_id=?1 AND source_message_id=?2)",
        params![agent_id, message_id],
        |row| row.get(0),
    )?)
}

impl super::RuntimeDb {
    pub(crate) fn operator_aborted_input(&self, agent_id: &str, message_id: &str) -> Result<bool> {
        self.read_for_preparation(|tx| input_aborted_tx(tx, agent_id, message_id))
    }
}
