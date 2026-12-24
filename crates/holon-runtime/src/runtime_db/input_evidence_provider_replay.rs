//! A replay terminal may differ from its Message's immutable assignment only
//! through the already-qualified canonical Turn and complete Attempt closure.
use super::*;
use crate::domain::execution_protocol::ExecutionAttemptState;
use crate::runtime::resident_input_evidence::ExecutionInputCoverage;
use crate::types::TurnTerminalKind;

pub(super) fn turn_matches_attempt_source(turn: &TurnRecord, attempt: &ExecutionAttempt) -> bool {
    let Some(source) = attempt.source_message_id.as_deref() else {
        return false;
    };
    turn.agent_id == attempt.agent_id
        && turn.effective_owner() == attempt.turn_owner()
        && attempt
            .run_id
            .as_ref()
            .is_none_or(|run| turn.run_id.as_ref() == Some(run))
        && turn
            .trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.as_deref())
            == Some(source)
        && turn.input_message_ids.iter().any(|id| id == source)
}

/// Durable input admission names the exact activation, including when a
/// resumed Turn rebinds live inputs without admitting a new idle batch.
/// A replay-source Turn ID alone cannot distinguish sibling attempts.
pub(super) fn turn_has_activation(turn: &TurnRecord, attempt: &ExecutionAttempt) -> bool {
    let Some(source) = attempt.source_message_id.as_deref() else {
        return false;
    };
    if !turn_matches_attempt_source(turn, attempt)
        || turn
            .live_input_batches
            .iter()
            .any(|batch| batch.activation_id != attempt.attempt_id)
    {
        return false;
    }
    match &turn.idle_input_batch {
        Some(batch) => {
            batch.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
                && batch.anchor_message_id == source
                && batch.items.first().is_some_and(|item| {
                    item.message_id == source && item.source_ref == format!("message:{source}")
                })
        }
        None => !turn.live_input_batches.is_empty(),
    }
}

/// Called only after resolving the immutable Message assignment and the
/// current Attempt's exact recovery predecessor. An original Turn can have
/// started and been interrupted before idle admission; require its exact
/// terminal in the successor's replay edge in that case, not a Turn hint.
pub(super) fn original_turn_matches(
    original: &TurnRecord,
    current: &TurnRecord,
    prior: &ExecutionAttempt,
) -> bool {
    turn_has_activation(original, prior)
        || (original.replay.is_none()
            && original.idle_input_batch.is_none()
            && original.live_input_batches.is_empty()
            && turn_matches_attempt_source(original, prior)
            && current.replay.as_ref().is_some_and(|replay| {
                replay.prior_terminal.is_some() && replay.prior_terminal == original.terminal
            }))
}

pub(super) fn validate_with(
    mut load: impl FnMut(Key) -> Result<Arc<QualifiedInputEvidence>>,
    execution: &ExecutionInputCoverage,
    source: &str,
    terminal_turn: &str,
    assigned_turn: &str,
) -> Result<()> {
    let message_record = load(Key::new(Family::Message, source))?;
    let message = match &message_record.record {
        PreparedInputEvidence::Message(message) => message,
        _ => anyhow::bail!("provider replay Message family differs"),
    };
    let current_record = load(Key::new(Family::Turn, terminal_turn))?;
    let original_record = load(Key::new(Family::Turn, assigned_turn))?;
    let (PreparedInputEvidence::Turn(current), PreparedInputEvidence::Turn(original)) =
        (&current_record.record, &original_record.record)
    else {
        anyhow::bail!("provider replay Turn family differs");
    };
    let replay = current
        .replay
        .as_ref()
        .context("provider terminal differs from assignment without canonical replay")?;
    ensure!(
        message.id == source
            && current.turn_id == terminal_turn
            && original.turn_id == assigned_turn
            && current.turn_id != original.turn_id
            && current.agent_id == message.agent_id
            && original.agent_id == message.agent_id
            && current.effective_owner() == original.effective_owner()
            && replay.source_turn_id == original.turn_id
            && replay.source_message_id == message.id
            && replay.reason == "interrupted_queue_claim_reentry"
            && replay
                .prior_terminal
                .as_ref()
                .is_none_or(|summary| original.terminal.as_ref() == Some(summary))
            && original.terminal.as_ref().map(|summary| summary.kind)
                == Some(TurnTerminalKind::Interrupted)
            && [current, original].iter().all(|turn| {
                turn.trigger
                    .as_ref()
                    .and_then(|trigger| trigger.message_id.as_deref())
                    == Some(message.id.as_str())
                    && turn.input_message_ids.contains(&message.id)
            }),
        "provider replay lacks its original interrupted Turn relation"
    );

    let mut matches = 0;
    for observed in execution
        .source(source)?
        .attempts
        .values()
        .filter(|observed| {
            !observed.pruned
                && observed.turn_id_hint == message.turn_id
                && observed.terminal_outcome_id.is_some()
                && matches!(
                    observed.state,
                    ExecutionAttemptState::Settled | ExecutionAttemptState::Interrupted
                )
        })
    {
        let current_record = load(Key::new(Family::Attempt, &observed.attempt_id))?;
        let PreparedInputEvidence::Attempt(current_attempt) = &current_record.record else {
            anyhow::bail!("provider replay Attempt family differs");
        };
        ensure!(
            observed.matches(current_attempt)
                && current_attempt.agent_id == message.agent_id
                && current_attempt.source_message_id.as_deref() == Some(source),
            "provider replay candidate differs from its complete source index"
        );
        let Some(prior_id) = current_attempt.recovery_of_attempt_id.as_deref() else {
            continue;
        };
        let prior_record = load(Key::new(Family::Attempt, prior_id))?;
        let PreparedInputEvidence::Attempt(prior) = &prior_record.record else {
            anyhow::bail!("provider replay Attempt family differs");
        };
        // A replay can fail at provider entry before admitting inputs. In
        // that case the qualified Attempt must already name the replay Turn;
        // the immutable Message assignment names only the original Turn.
        // If a batch exists it must name the same activation, never a sibling.
        let current_activation = if current.idle_input_batch.is_none()
            && current.live_input_batches.is_empty()
        {
            turn_matches_attempt_source(current, current_attempt) && replay.prior_terminal.is_some()
        } else {
            turn_has_activation(current, current_attempt)
        };
        if !current_activation
            || !original_turn_matches(original, current, prior)
            || prior.attempt_id == current_attempt.attempt_id
            || prior.state != ExecutionAttemptState::Interrupted
            || prior.agent_id != current_attempt.agent_id
            || prior.source_message_id != current_attempt.source_message_id
            || prior.turn_id != current_attempt.turn_id
            || prior.source != current_attempt.source
            || !prior
                .binding
                .matches_in_agent(&current_attempt.binding, &current_attempt.agent_id)
            || prior.provenance != current_attempt.provenance
            || !current_record
                .attempt_turn_keys
                .as_ref()
                .is_some_and(|keys| keys.contains(&Key::new(Family::Turn, terminal_turn)))
        {
            continue;
        }
        if let Some(ancestor_id) = prior.recovery_of_attempt_id.as_deref() {
            let ancestor_record = load(Key::new(Family::Attempt, ancestor_id))?;
            let PreparedInputEvidence::Attempt(ancestor) = &ancestor_record.record else {
                anyhow::bail!("provider replay Attempt family differs");
            };
            if ancestor.source_message_id == prior.source_message_id {
                continue;
            }
        }
        let outcome = current_attempt
            .terminal_outcome_id
            .as_deref()
            .context("provider replay candidate lost its terminal outcome")?;
        for (attempt, outcome_id) in [
            (current_attempt, outcome),
            (
                prior,
                prior
                    .terminal_outcome_id
                    .as_deref()
                    .context("provider replay predecessor has no terminal outcome")?,
            ),
        ] {
            ensure!(
                matches!(&load(Key::new(Family::Outcome, outcome_id))?.record,
                    PreparedInputEvidence::Outcome(outcome)
                        if outcome.outcome_id == outcome_id
                            && outcome.attempt_id == attempt.attempt_id
                            && outcome.outcome.matches_binding(&attempt.binding)),
                "provider replay has no exact terminal outcome"
            );
        }
        matches += 1;
    }
    ensure!(
        matches == 1,
        "provider replay needs exactly one original interrupted Attempt predecessor"
    );
    Ok(())
}

#[cfg(test)]
pub(super) fn validate(
    records: &BTreeMap<Key, Arc<QualifiedInputEvidence>>,
    execution: &ExecutionInputCoverage,
    source: &str,
    terminal_turn: &str,
    assigned_turn: &str,
) -> Result<()> {
    validate_for_scope(
        None,
        records,
        execution,
        source,
        terminal_turn,
        assigned_turn,
    )
}

pub(super) fn validate_for_scope(
    scope: Option<&super::InputEvidenceScope>,
    records: &BTreeMap<Key, Arc<QualifiedInputEvidence>>,
    execution: &ExecutionInputCoverage,
    source: &str,
    terminal_turn: &str,
    assigned_turn: &str,
) -> Result<()> {
    validate_with(
        |key| {
            records.get(&key).cloned().ok_or_else(|| {
                InputEvidenceSnapshotError::needs_preparation_optional_scope(
                    scope,
                    format!(
                        "provider replay {}:{} is not qualified",
                        key.family.as_str(),
                        key.id
                    ),
                )
                .into()
            })
        },
        execution,
        source,
        terminal_turn,
        assigned_turn,
    )
}
