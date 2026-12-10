use super::*;

impl RuntimeHost {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn canonical_invocation_terminal_evidence(
        &self,
        storage: &AppStorage,
        child_agent_id: &str,
        delivery_id: &str,
        root_activation_id: String,
        root_turn_id: Option<String>,
        awaiting_recovery: bool,
        child_incarnation: u64,
        task_roles: &mut Vec<crate::runtime::TaskParentTurnSession>,
    ) -> Result<Option<InvocationTerminalEvidence>> {
        self.observed_invocation_terminal_evidence(
            storage,
            child_agent_id,
            delivery_id,
            root_activation_id,
            root_turn_id,
            awaiting_recovery,
            child_incarnation,
            task_roles,
            &mut Value::Null,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn observed_invocation_terminal_evidence(
        &self,
        storage: &AppStorage,
        child_agent_id: &str,
        delivery_id: &str,
        root_activation_id: String,
        root_turn_id: Option<String>,
        awaiting_recovery: bool,
        child_incarnation: u64,
        task_roles: &mut Vec<crate::runtime::TaskParentTurnSession>,
        observation: &mut Value,
    ) -> Result<Option<InvocationTerminalEvidence>> {
        let Some(execution) = self
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized(child_agent_id)?
        else {
            return Ok(None);
        };
        let mut traversal = InvocationSettlementTraversal {
            pending: vec![(
                InvocationSettlementCursor::Attempt(root_activation_id.clone()),
                HashSet::new(),
            )],
            remaining_steps: 128,
        };
        let mut evidence: Option<InvocationTerminalEvidence> = None;
        while !traversal.pending.is_empty() {
            let Some(branch) = self
                .observed_invocation_branch_terminal_evidence(
                    storage,
                    child_agent_id,
                    delivery_id,
                    root_activation_id.clone(),
                    root_turn_id.clone(),
                    awaiting_recovery,
                    child_incarnation,
                    task_roles,
                    observation,
                    &execution,
                    &mut traversal,
                )
                .await?
            else {
                return Ok(None);
            };
            // Preserve the newest branch's terminal, but never let success
            // mask a non-success terminal from another required consumer.
            if evidence.as_ref().is_none_or(|current| {
                current.status == TaskStatus::Completed && branch.status != TaskStatus::Completed
            }) {
                evidence = Some(branch);
            }
        }
        Ok(evidence)
    }

    #[allow(clippy::too_many_arguments)]
    async fn observed_invocation_branch_terminal_evidence(
        &self,
        storage: &AppStorage,
        child_agent_id: &str,
        delivery_id: &str,
        root_activation_id: String,
        root_turn_id: Option<String>,
        awaiting_recovery: bool,
        child_incarnation: u64,
        task_roles: &mut Vec<crate::runtime::TaskParentTurnSession>,
        observation: &mut Value,
        execution: &crate::domain::execution_protocol::ExecutionProtocolState,
        traversal: &mut InvocationSettlementTraversal,
    ) -> Result<Option<InvocationTerminalEvidence>> {
        use crate::domain::execution_protocol::{
            ExecutionAttemptState, ExecutionSourceIdentity, TurnFailure, TurnInterruption,
            TurnOutcome, TurnWorkItemEffect as Effect, WorkItemExecutionState,
        };

        let (mut cursor, mut visited) = traversal.pending.pop().expect("pending invocation branch");
        while traversal.remaining_steps > 0 {
            traversal.remaining_steps -= 1;
            let cursor_key = match &cursor {
                InvocationSettlementCursor::Attempt(attempt_id) => {
                    format!("attempt:{attempt_id}")
                }
                InvocationSettlementCursor::WorkItem(work_item_id) => {
                    format!("work_item:{work_item_id}")
                }
            };
            if !visited.insert(cursor_key) {
                return Err(ChildInvocationReason::CyclicContinuation.into());
            }
            if let Some(steps) = observation.get_mut("steps").and_then(Value::as_array_mut) {
                steps.push(match &cursor {
                    InvocationSettlementCursor::Attempt(attempt_id) => {
                        json!({ "attempt_id": attempt_id })
                    }
                    InvocationSettlementCursor::WorkItem(work_item_id) => {
                        json!({ "work_item_id": work_item_id })
                    }
                });
            }
            match cursor.clone() {
                InvocationSettlementCursor::Attempt(attempt_id) => {
                    let Some(attempt) = execution.attempts.get(&attempt_id).cloned() else {
                        return Err(ChildInvocationReason::MissingCanonicalTerminal.into());
                    };
                    if let Some(step) = observation
                        .get_mut("steps")
                        .and_then(Value::as_array_mut)
                        .and_then(|steps| steps.last_mut())
                    {
                        step["turn_id"] = json!(attempt.turn_id);
                        step["state"] = json!(attempt.state);
                        step["source"] = json!(attempt.source);
                        step["binding"] = json!(attempt.binding);
                        step["outcome_id"] = json!(attempt.terminal_outcome_id);
                    }
                    if matches!(
                        attempt.state,
                        ExecutionAttemptState::Settled | ExecutionAttemptState::Interrupted
                    ) && !execution.attempts.values().any(|next| {
                        next.recovery_of_attempt_id.as_deref()
                            == Some(attempt.attempt_id.as_str())
                            && next.source == attempt.source
                    }) && self
                        .invocation_turn_for_attempt(
                            child_agent_id,
                            &execution,
                            &attempt,
                            |turn| {
                                turn.terminal.as_ref().is_some_and(|terminal| {
                                    matches!(
                                        terminal.kind,
                                        crate::types::TurnTerminalKind::DeferredToFallback
                                            | crate::types::TurnTerminalKind::ProviderFailedNeedsRecovery
                                    )
                                })
                            },
                        )?
                        .and_then(|turn| turn.terminal)
                        .is_some_and(|terminal| {
                            matches!(
                                terminal.kind,
                                crate::types::TurnTerminalKind::DeferredToFallback
                                    | crate::types::TurnTerminalKind::ProviderFailedNeedsRecovery
                            )
                        })
                    {
                        let mut recoveries = execution.attempts.values().filter(|candidate| {
                            candidate.recovery_of_attempt_id.as_deref()
                                == Some(attempt.attempt_id.as_str())
                        });
                        let Some(next) = recoveries.next() else {
                            return Ok(None);
                        };
                        anyhow::ensure!(
                            recoveries.next().is_none(),
                            ChildInvocationReason::AmbiguousContinuation
                        );
                        let recovery =
                            self.invocation_provider_recovery_source(storage, &execution, next)?;
                        anyhow::ensure!(
                            recovery.predecessor.attempt_id == attempt.attempt_id,
                            ChildInvocationReason::SourceMismatch
                        );
                        cursor = InvocationSettlementCursor::Attempt(next.attempt_id.clone());
                        continue;
                    }
                    match attempt.state {
                        ExecutionAttemptState::Open => return Ok(None),
                        ExecutionAttemptState::Interrupted => {
                            let mut recoveries = execution.attempts.values().filter(|candidate| {
                                candidate.recovery_of_attempt_id.as_deref()
                                    == Some(attempt.attempt_id.as_str())
                            });
                            if let Some(recovery) = recoveries.next() {
                                anyhow::ensure!(
                                    recoveries.next().is_none(),
                                    ChildInvocationReason::AmbiguousContinuation
                                );
                                cursor = InvocationSettlementCursor::Attempt(
                                    recovery.attempt_id.clone(),
                                );
                                continue;
                            }
                            // A failed source is terminal; a shutdown interruption may recover.
                            if let Some(source_id) = attempt.source_message_id.as_deref() {
                                if self
                                    .runtime_db()
                                    .queue_entries()
                                    .latest(source_id)?
                                    .is_some_and(|entry| {
                                        entry.agent_id == child_agent_id
                                            && matches!(
                                                entry.status,
                                                QueueEntryStatus::Aborted
                                                    | QueueEntryStatus::Quarantined
                                            )
                                    })
                                {
                                    let mut evidence = self
                                        .invocation_terminal_evidence_for_turn(
                                            child_agent_id,
                                            delivery_id,
                                            &execution,
                                            &attempt,
                                        )?
                                        .ok_or(ChildInvocationReason::MissingCanonicalTerminal)?;
                                    evidence.status = TaskStatus::Failed;
                                    evidence.text = storage
                                        .read_briefs_for_turn(evidence.turn_id.as_deref().ok_or(
                                            ChildInvocationReason::MissingCanonicalTerminal,
                                        )?)?
                                        .into_iter()
                                        .rev()
                                        .find(|brief| {
                                            brief.kind == crate::types::BriefKind::Failure
                                        })
                                        .map(|brief| brief.text)
                                        .unwrap_or_else(|| {
                                            format!("child agent failed: {}", evidence.text)
                                        });
                                    return Ok(Some(evidence));
                                }
                            }
                            if awaiting_recovery {
                                return Ok(None);
                            }
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Failed,
                                text: format!(
                                    "agent invocation activation {} was interrupted before recovery",
                                    attempt.attempt_id
                                ),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        ExecutionAttemptState::ProtocolViolation => {
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Failed,
                                text: format!(
                                    "agent invocation activation {} ended in a protocol violation",
                                    attempt.attempt_id
                                ),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        ExecutionAttemptState::Settled => {}
                    }
                    let outcome_id = attempt
                        .terminal_outcome_id
                        .as_deref()
                        .ok_or(ChildInvocationReason::MissingCanonicalTerminal)?;
                    let outcome = execution
                        .outcomes
                        .get(outcome_id)
                        .ok_or(ChildInvocationReason::MissingCanonicalTerminal)?;
                    let turn = outcome.outcome.model_turn();
                    if let Some(step) = observation
                        .get_mut("steps")
                        .and_then(Value::as_array_mut)
                        .and_then(|steps| steps.last_mut())
                    {
                        if let Some(turn) = &turn {
                            let (kind, wait) = invocation_model_outcome_diagnostic(turn);
                            step["outcome_kind"] = json!(kind);
                            step["wait_ref"] = serde_json::to_value(wait)?;
                        } else {
                            let value = serde_json::to_value(&outcome.outcome)?;
                            step["outcome_kind"] = value["outcome"]["kind"].clone();
                            step["wait_ref"] = Value::Null;
                        }
                    }
                    match turn
                        .as_ref()
                        .map(|turn| (&turn.outcome, &turn.work_item_effect))
                    {
                        Some((TurnOutcome::Completed, None)) | None => {
                            let canonical_turn = self
                                .invocation_turn_for_attempt(
                                    child_agent_id,
                                    &execution,
                                    &attempt,
                                    |_| true,
                                )?
                                .ok_or(ChildInvocationReason::MissingCanonicalTerminal)?;
                            let turn_id = canonical_turn.turn_id.as_str();
                            let runtime = self
                                .monitor_runtime(child_agent_id, child_incarnation)
                                .await?;
                            let active_read = match &runtime {
                                Some(runtime) => {
                                    Some(runtime.active_task_records_read(usize::MAX).await?)
                                }
                                None => None,
                            };
                            let cold_tasks = if runtime.is_none() {
                                self.require_cold_monitor_scope(child_agent_id, child_incarnation)?;
                                Some(
                                    self.runtime_db()
                                        .tasks()
                                        .latest_for_agent(child_agent_id, usize::MAX)?,
                                )
                            } else {
                                None
                            };
                            let active_tasks = active_read
                                .as_ref()
                                .map(|read| read.records.as_slice())
                                .or_else(|| cold_tasks.as_deref())
                                .ok_or(ChildInvocationReason::MissingInvocationBinding)?;
                            anyhow::ensure!(
                                !active_tasks.iter().any(|task| {
                                    matches!(
                                        task.status,
                                        TaskStatus::Queued
                                            | TaskStatus::Running
                                            | TaskStatus::Cancelling
                                    ) && task
                                        .detail
                                        .as_ref()
                                        .and_then(|detail| detail["parent_turn_id"].as_str())
                                        .is_none()
                                }),
                                ChildInvocationReason::MissingInvocationBinding
                            );
                            drop(active_read);
                            let loaded_wait_read = match &runtime {
                                Some(runtime) => {
                                    Some(runtime.child_monitor_read(child_incarnation).await?)
                                }
                                None => None,
                            };
                            let cold_waits = if runtime.is_none() {
                                self.require_cold_monitor_scope(child_agent_id, child_incarnation)?;
                                storage.active_wait_conditions_for_agent(child_agent_id)?
                            } else {
                                Vec::new()
                            };
                            let loaded_waits = loaded_wait_read
                                .as_ref()
                                .map(|read| read.original_unresolved_waits())
                                .transpose()?;
                            for wait in loaded_waits
                                .into_iter()
                                .flatten()
                                .chain(cold_waits.iter().map(Ok))
                            {
                                let wait = wait?;
                                if wait.status != WaitConditionStatus::Active {
                                    continue;
                                }
                                anyhow::ensure!(
                                    wait.turn_id.is_some(),
                                    ChildInvocationReason::MissingInvocationBinding
                                );
                                if wait.turn_id.as_deref() == Some(turn_id) {
                                    return Ok(None);
                                }
                            }
                            let task_rows = self
                                .invocation_task_rows(
                                    child_agent_id,
                                    child_incarnation,
                                    turn_id,
                                    task_roles,
                                )
                                .await?;
                            if task_rows.has_active() {
                                return Ok(None);
                            }
                            let task_bodies = match (&runtime, &task_rows) {
                                (Some(_), task_monitor_read::InvocationTaskRows::Loaded(_))
                                    if task_rows.is_empty() =>
                                {
                                    Vec::new()
                                }
                                (
                                    Some(runtime),
                                    task_monitor_read::InvocationTaskRows::Loaded(read),
                                ) => {
                                    let session = task_roles
                                        .iter()
                                        .find(|role| role.turn_id() == turn_id)
                                        .ok_or(ChildInvocationReason::MissingInvocationBinding)?;
                                    let mut bodies = Vec::with_capacity(read.headers().len());
                                    for task_id in read.headers().keys() {
                                        bodies.push(
                                            runtime
                                                .capture_parent_turn_task_body(
                                                    child_incarnation,
                                                    session,
                                                    read,
                                                    task_id,
                                                )
                                                .await?,
                                        );
                                    }
                                    bodies
                                }
                                (None, task_monitor_read::InvocationTaskRows::Cold(_)) => {
                                    Vec::new()
                                }
                                _ => {
                                    return Err(
                                        ChildInvocationReason::MissingInvocationBinding.into()
                                    );
                                }
                            };
                            let tasks = task_bodies
                                .iter()
                                .map(|body| body.record())
                                .chain(cold_tasks.iter().flatten())
                                .filter(|task| {
                                    task.detail
                                        .as_ref()
                                        .and_then(|detail| detail.get("parent_turn_id"))
                                        .and_then(Value::as_str)
                                        == Some(turn_id)
                                })
                                .collect::<Vec<_>>();
                            let mut settlements = BTreeMap::new();
                            for task in &tasks {
                                let Some(message_id) = task.parent_message_id.as_deref() else {
                                    continue;
                                };
                                let settlement = if runtime.is_some() {
                                    let body = task_bodies
                                        .iter()
                                        .find(|body| body.record().id == task.id)
                                        .ok_or(ChildInvocationReason::MissingInvocationBinding)?;
                                    body.result_for_message(message_id)?
                                        .map(std::borrow::Cow::Borrowed)
                                } else {
                                    self.require_cold_monitor_scope(
                                        child_agent_id,
                                        child_incarnation,
                                    )?;
                                    self.runtime_db()
                                        .task_result_settlements()
                                        .diagnostic_for_agent_message(child_agent_id, message_id)?
                                        .map(std::borrow::Cow::Owned)
                                };
                                if let Some(settlement) = settlement {
                                    settlements.insert(task.id.as_str(), settlement);
                                }
                            }
                            if let Some(step) = observation
                                .get_mut("steps")
                                .and_then(Value::as_array_mut)
                                .and_then(|steps| steps.last_mut())
                            {
                                let mut results = Vec::new();
                                for task in &tasks {
                                    let settlement = settlements
                                        .get(task.id.as_str())
                                        .map(|record| record.as_ref());
                                    results.push(json!({
                                        "task_id": task.id,
                                        "status": task.status,
                                        "result_message_id": task.parent_message_id,
                                        "result_identity": settlement.as_ref().map(|record| &record.result_identity),
                                        "settlement_state": settlement.as_ref().map(|record| record.state),
                                        "settlement_disposition": settlement.as_ref().and_then(|record| record.disposition),
                                        "consumer_attempt_id": settlement.as_ref().and_then(|record| record.activation_id.as_ref()),
                                    }));
                                }
                                step["nested_results"] = json!(results);
                            }
                            if tasks.iter().any(|task| {
                                matches!(
                                    task.status,
                                    TaskStatus::Queued
                                        | TaskStatus::Running
                                        | TaskStatus::Cancelling
                                )
                            }) {
                                return Ok(None);
                            }
                            if !tasks.is_empty() {
                                let results = tasks
                                    .iter()
                                    .map(|task| {
                                        (
                                            *task,
                                            settlements
                                                .get(task.id.as_str())
                                                .map(|record| record.as_ref()),
                                        )
                                    })
                                    .collect::<Vec<_>>();
                                let mut continuations = Vec::new();
                                for (task, settlement) in &results {
                                    if !self.invocation_task_result_consumed_in_turn(
                                        task,
                                        Some(&canonical_turn),
                                        &attempt.attempt_id,
                                        *settlement,
                                    )? {
                                        let Some(next) = self.invocation_task_result_continuation(
                                            storage,
                                            &execution,
                                            &attempt,
                                            &canonical_turn,
                                            task,
                                            *settlement,
                                            &results,
                                        )?
                                        else {
                                            return Ok(None);
                                        };
                                        continuations.push(next);
                                    }
                                }
                                continuations.sort_by_key(|candidate| candidate.source.generation);
                                let mut consumers = HashSet::new();
                                continuations
                                    .retain(|candidate| consumers.insert(&candidate.attempt_id));
                                if let Some(continuation) = continuations.pop() {
                                    traversal.pending.extend(continuations.into_iter().map(
                                        |candidate| {
                                            (
                                                InvocationSettlementCursor::Attempt(
                                                    candidate.attempt_id.clone(),
                                                ),
                                                visited.clone(),
                                            )
                                        },
                                    ));
                                    cursor = InvocationSettlementCursor::Attempt(
                                        continuation.attempt_id.clone(),
                                    );
                                    continue;
                                }
                            }
                            return self.invocation_terminal_evidence_for_turn(
                                child_agent_id,
                                delivery_id,
                                &execution,
                                &attempt,
                            );
                        }
                        Some((TurnOutcome::Wait { wait }, None)) => {
                            let Some(next) = unique_invocation_continuation(
                                execution.attempts.values().filter(|candidate| {
                                    matches!(
                                        &candidate.source.identity,
                                        ExecutionSourceIdentity::TriggeredWait {
                                            wait_id,
                                            ..
                                        } if wait_id == &wait.wait_id
                                    )
                                }),
                            )?
                            else {
                                return Ok(None);
                            };
                            cursor = InvocationSettlementCursor::Attempt(next.attempt_id.clone());
                        }
                        Some((
                            TurnOutcome::Completed | TurnOutcome::Wait { .. },
                            Some(Effect::Handoff { work_item_id }),
                        )) => {
                            cursor = InvocationSettlementCursor::WorkItem(work_item_id.clone());
                        }
                        Some((
                            TurnOutcome::Failed {
                                failure: TurnFailure::Paused { reason },
                            },
                            None,
                        )) => {
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Failed,
                                text: format!(
                                    "agent invocation paused without a wake path: {reason}"
                                ),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        Some((
                            TurnOutcome::Interrupted {
                                interruption: TurnInterruption::Interrupted { reason },
                            },
                            None,
                        )) => {
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Interrupted,
                                text: format!("agent invocation was interrupted: {reason}"),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        Some((
                            TurnOutcome::Interrupted {
                                interruption: TurnInterruption::Aborted { reason },
                            },
                            None | Some(Effect::Continue),
                        )) => {
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Cancelled,
                                text: format!("agent invocation was aborted: {reason}"),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        Some((
                            TurnOutcome::Failed {
                                failure: TurnFailure::Policy { policy },
                            },
                            None,
                        )) => {
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Failed,
                                text: format!("agent invocation failed under policy {policy}"),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        Some((TurnOutcome::Completed, Some(Effect::Complete { completion }))) => {
                            return Ok(Some(self.invocation_terminal_evidence_for_completion(
                                storage, &attempt, completion,
                            )?));
                        }
                        Some((
                            TurnOutcome::Completed,
                            Some(Effect::Continue | Effect::Yield { .. }),
                        ))
                        | Some((TurnOutcome::Wait { .. }, Some(Effect::Wait)))
                        | Some((
                            TurnOutcome::Interrupted {
                                interruption: TurnInterruption::Reentry { .. },
                            },
                            Some(Effect::ResumeInterrupted),
                        )) => {
                            let Some(work_item_id) = attempt.binding.work_item_id() else {
                                return Err(ChildInvocationReason::MissingCanonicalTerminal.into());
                            };
                            cursor = InvocationSettlementCursor::WorkItem(work_item_id.to_owned());
                        }
                        Some((TurnOutcome::Completed, Some(Effect::Pause { reason }))) => {
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Failed,
                                text: format!("agent invocation WorkItem paused: {reason}"),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        Some((
                            TurnOutcome::Failed {
                                failure: TurnFailure::Policy { policy },
                            },
                            Some(Effect::Pause { .. }),
                        )) => {
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Failed,
                                text: format!(
                                    "agent invocation WorkItem failed under policy {policy}"
                                ),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        Some((
                            TurnOutcome::Interrupted {
                                interruption: TurnInterruption::Interrupted { reason },
                            },
                            Some(Effect::ResumeInterrupted),
                        )) => {
                            return Ok(Some(InvocationTerminalEvidence {
                                status: TaskStatus::Interrupted,
                                text: format!(
                                    "agent invocation WorkItem was interrupted: {reason}"
                                ),
                                activation_id: Some(attempt.attempt_id),
                                turn_id: attempt.turn_id,
                                completion_ref: None,
                            }));
                        }
                        _ => return Err(ChildInvocationReason::MissingCanonicalTerminal.into()),
                    }
                }
                InvocationSettlementCursor::WorkItem(work_item_id) => {
                    let Some(work_item) = execution.work_items.get(&work_item_id) else {
                        return Err(ChildInvocationReason::MissingCanonicalTerminal.into());
                    };
                    if let Some(attempt) = execution.open_attempt().filter(|candidate| {
                        candidate.binding.work_item_id() == Some(work_item_id.as_str())
                            && candidate.admitted_fences.work_item_generation
                                == Some(work_item.generation())
                    }) {
                        cursor = InvocationSettlementCursor::Attempt(attempt.attempt_id.clone());
                        continue;
                    }
                    match &work_item.state {
                        WorkItemExecutionState::Waiting { wait, .. } => {
                            let Some(next) = unique_invocation_continuation(
                                execution.attempts.values().filter(|candidate| {
                                    matches!(
                                        &candidate.source.identity,
                                        ExecutionSourceIdentity::TriggeredWait {
                                            wait_id,
                                            ..
                                        } if wait_id == &wait.wait_id
                                    ) && candidate.binding.work_item_id()
                                        == Some(work_item_id.as_str())
                                }),
                            )?
                            else {
                                return Ok(None);
                            };
                            cursor = InvocationSettlementCursor::Attempt(next.attempt_id.clone());
                        }
                        WorkItemExecutionState::Terminal { completion, .. } => {
                            let attempt = execution
                                .attempts
                                .values()
                                .filter(|candidate| {
                                    candidate.binding.work_item_id() == Some(work_item_id.as_str())
                                })
                                .max_by_key(|candidate| candidate.source.generation);
                            return Ok(Some(if let Some(attempt) = attempt {
                                self.invocation_terminal_evidence_for_completion(
                                    storage, attempt, completion,
                                )?
                            } else {
                                InvocationTerminalEvidence {
                                    status: TaskStatus::Completed,
                                    text: storage
                                        .read_brief_by_id(completion)?
                                        .ok_or(ChildInvocationReason::MissingCanonicalTerminal)?
                                        .text,
                                    activation_id: Some(root_activation_id),
                                    turn_id: root_turn_id,
                                    completion_ref: Some(completion.clone()),
                                }
                            }));
                        }
                        WorkItemExecutionState::Runnable { .. }
                        | WorkItemExecutionState::Paused { .. } => return Ok(None),
                    }
                }
            }
        }
        Err(ChildInvocationReason::CyclicContinuation.into())
    }

    pub(super) fn invocation_task_result_continuation<'a>(
        &self,
        storage: &AppStorage,
        execution: &'a crate::domain::execution_protocol::ExecutionProtocolState,
        parent: &crate::domain::execution_protocol::ExecutionAttempt,
        parent_turn: &crate::types::TurnRecord,
        task: &TaskRecord,
        settlement: Option<&crate::runtime_db::TaskResultSettlementRecord>,
        related_results: &[(
            &TaskRecord,
            Option<&crate::runtime_db::TaskResultSettlementRecord>,
        )],
    ) -> Result<Option<&'a crate::domain::execution_protocol::ExecutionAttempt>> {
        use crate::domain::execution_protocol::{
            ExecutionBinding, ExecutionOrigin, ExecutionSourceIdentity, ExecutionTrust,
        };
        use crate::runtime_db::task_result_settlement::{
            TaskResultSettlementDisposition, TaskResultSettlementState,
        };

        let (Some(message_id), Ok(fence)) =
            (task.parent_message_id.as_deref(), task.rejoin_fence())
        else {
            return Ok(None);
        };
        let turn_id = parent_turn.turn_id.as_str();
        let Some(record) = settlement else {
            return Ok(None);
        };
        if parent_turn.agent_id != parent.agent_id
            || record.message_id != message_id
            || record.agent_id != parent.agent_id
            || task.agent_id != parent.agent_id
            || record.task_id != task.id
            || record.work_item_id != task.work_item_id
            || record.source.parent_turn_id() != Some(turn_id)
            || record.source != fence.source
            || record.rejoin_generation != fence.generation
            || record.state != TaskResultSettlementState::Settled
            || record.disposition != Some(TaskResultSettlementDisposition::ModelDelivered)
        {
            return Ok(None);
        }
        let Some(message) = storage.read_message_by_id(message_id)? else {
            return Ok(None);
        };
        if message.agent_id != task.agent_id
            || message.kind != MessageKind::TaskResult
            || !matches!(&message.origin, MessageOrigin::Task { task_id } if task_id == &task.id)
            || message.authority_class != AuthorityClass::RuntimeInstruction
        {
            return Ok(None);
        }
        let waits = storage.read_wait_conditions_for_turn(turn_id)?;
        let expected_binding = match task.work_item_id.as_deref() {
            Some(owner) => ExecutionBinding::for_work_item(&task.agent_id, owner),
            None => ExecutionBinding::agent_lifecycle(&task.agent_id),
        };
        let next =
            unique_invocation_continuation(execution.attempts.values().filter(|candidate| {
                candidate.agent_id == task.agent_id
                    && candidate.source.generation > parent.source.generation
                    && message.message_seq == Some(candidate.source.generation)
                    && candidate.admitted_fences.source_revision == candidate.source.generation
                    && candidate.source_message_id.as_deref() == Some(message_id)
                    && candidate.provenance.origin == ExecutionOrigin::Task
                    && candidate.provenance.trust == ExecutionTrust::RuntimeInstruction
                    && candidate
                        .binding
                        .matches_in_agent(&expected_binding, &task.agent_id)
                    && match &candidate.source.identity {
                        ExecutionSourceIdentity::TaskResult {
                            task_id,
                            result_message_id,
                        } => task_id == &task.id && result_message_id == message_id,
                        ExecutionSourceIdentity::TriggeredWait {
                            wait_id,
                            trigger_message_id,
                            ..
                        } => {
                            trigger_message_id == message_id
                                && waits.iter().any(|wait| {
                                    wait.id == *wait_id
                                        && wait.agent_id == task.agent_id
                                        && wait.work_item_id == task.work_item_id
                                        && wait.turn_id.as_deref() == Some(turn_id)
                                        && matches!(
                                            wait.status,
                                            WaitConditionStatus::Triggered
                                                | WaitConditionStatus::Resolved
                                        )
                                        && wait.trigger_message_id.as_deref() == Some(message_id)
                                        && wait.wake_sources.iter().any(|wake| {
                                            matches!(wake, WakeSource::TaskResult { task_id }
                                                if task_id == &task.id)
                                        })
                                })
                        }
                        _ => false,
                    }
            }))?;
        let Some(consumer) = record
            .activation_id
            .as_ref()
            .and_then(|id| execution.attempts.get(id))
        else {
            return Ok(None);
        };
        let next = if let Some(next) = next {
            next
        } else {
            // A batch follower has no independent source attempt. Its exact
            // consumer must descend from a sibling result's validated source.
            let mut source = consumer;
            let mut visited = HashSet::new();
            while let Some(previous_id) = source.recovery_of_attempt_id.as_deref() {
                if !visited.insert(&source.attempt_id) || visited.len() > 128 {
                    return Err(ChildInvocationReason::CyclicContinuation.into());
                }
                source = execution
                    .attempts
                    .get(previous_id)
                    .ok_or(ChildInvocationReason::MissingTaskResultContinuation)?;
            }
            let (anchor, anchor_settlement) = related_results
                .iter()
                .find(|(sibling, settled)| {
                    sibling.id != task.id
                        && sibling.parent_message_id == source.source_message_id
                        && settled
                            .is_some_and(|settled| settled.activation_id == record.activation_id)
                })
                .ok_or(ChildInvocationReason::MissingTaskResultContinuation)?;
            self.invocation_task_result_continuation(
                storage,
                execution,
                parent,
                parent_turn,
                anchor,
                *anchor_settlement,
                &[],
            )?
            .ok_or(ChildInvocationReason::MissingTaskResultContinuation)?
        };
        let mut cursor = consumer;
        let mut visited = HashSet::new();
        let mut recovered_result_source = false;
        while cursor.attempt_id != next.attempt_id {
            if !visited.insert(&cursor.attempt_id) || visited.len() > 128 {
                return Err(ChildInvocationReason::CyclicContinuation.into());
            }
            let Some(previous) = cursor
                .recovery_of_attempt_id
                .as_ref()
                .and_then(|id| execution.attempts.get(id))
            else {
                return Ok(None);
            };
            if cursor.agent_id != task.agent_id
                || !cursor
                    .binding
                    .matches_in_agent(&next.binding, &task.agent_id)
            {
                return Ok(None);
            }
            if cursor.source == previous.source {
                if previous.state
                    != crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
                    || cursor.source_message_id != previous.source_message_id
                    || cursor.provenance != previous.provenance
                {
                    return Ok(None);
                }
            } else {
                let recovery =
                    self.invocation_provider_recovery_source(storage, execution, cursor)?;
                if recovery.predecessor.attempt_id != previous.attempt_id
                    || Some(&recovery.root_message.id) != next.source_message_id.as_ref()
                {
                    return Ok(None);
                }
                recovered_result_source = true;
            }
            cursor = previous;
        }
        let consumes_result = |turn: &crate::types::TurnRecord| {
            (turn.input_message_ids.iter().any(|id| id == message_id)
                && turn.idle_input_batch.as_ref().is_none_or(|batch| {
                    batch.items.iter().any(|item| {
                        item.message_id == message_id
                            && item.source_ref == format!("message:{message_id}")
                    })
                }))
                || turn.live_input_batches.iter().any(|batch| {
                    batch.activation_id == consumer.attempt_id
                        && batch.result_identities.contains(&record.result_identity)
                        && batch.items.iter().any(|item| item.message_id == message_id)
                })
        };
        let Some(turn) =
            self.invocation_turn_for_attempt(&task.agent_id, execution, consumer, |turn| {
                recovered_result_source || consumes_result(turn)
            })?
        else {
            return Ok(None);
        };
        let turn = if recovered_result_source {
            let Some(source_turn) = self.invocation_turn_for_attempt(
                &task.agent_id,
                execution,
                next,
                &consumes_result,
            )?
            else {
                return Ok(None);
            };
            source_turn
        } else {
            turn
        };
        // Every result proves its own delivery; only the source edge may be
        // shared with a sibling from the same parent turn and consumer batch.
        Ok(consumes_result(&turn).then_some(next))
    }

    fn invocation_provider_recovery_source(
        &self,
        storage: &AppStorage,
        execution: &crate::domain::execution_protocol::ExecutionProtocolState,
        attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    ) -> Result<crate::runtime::provider_recovery::ProviderRecoverySource> {
        use crate::domain::execution_protocol::{
            ExecutionOrigin, ExecutionSourceIdentity, ExecutionTrust,
        };

        let message = attempt
            .source_message_id
            .as_deref()
            .map(|id| storage.read_message_by_id(id))
            .transpose()?
            .flatten()
            .ok_or(ChildInvocationReason::SourceMismatch)?;
        anyhow::ensure!(
            matches!(&attempt.source.identity,
                ExecutionSourceIdentity::RuntimeRecovery { recovery_id }
                if recovery_id == &message.id)
                && message.message_seq == Some(attempt.source.generation)
                && attempt.admitted_fences.source_revision == attempt.source.generation
                && attempt.provenance.origin == ExecutionOrigin::RuntimeRecovery
                && attempt.provenance.trust == ExecutionTrust::RuntimeInstruction,
            ChildInvocationReason::SourceMismatch
        );
        let recovery = self
            .runtime_db()
            .with_read(|connection| {
                let transaction = connection.transaction()?;
                let read = crate::runtime_db::context_inputs::ContextDurableRead::new(
                    &transaction,
                    &execution.agent_id,
                );
                Ok(
                    crate::runtime::provider_recovery::resolve_for_context_with_sources(
                        &message,
                        || Ok(Some(execution.clone())),
                        |id| read.message_by_id(id),
                        |id| read.turn_by_id(id),
                        |id| read.assigned_turn_for_message(id),
                    )?
                    .ok_or(ChildInvocationReason::SourceMismatch)?,
                )
            })
            .map_err(|_| ChildInvocationReason::SourceMismatch)?;
        anyhow::ensure!(
            recovery.is_initial_attempt(&message, attempt),
            ChildInvocationReason::SourceMismatch
        );
        Ok(recovery)
    }

    pub(super) fn invocation_task_result_consumed_in_turn(
        &self,
        task: &TaskRecord,
        turn: Option<&crate::types::TurnRecord>,
        activation_id: &str,
        settlement: Option<&crate::runtime_db::TaskResultSettlementRecord>,
    ) -> Result<bool> {
        use crate::runtime_db::task_result_settlement::{
            TaskResultSettlementDisposition, TaskResultSettlementState,
        };

        let (Some(turn), Some(message_id), Ok(fence)) =
            (turn, task.parent_message_id.as_deref(), task.rejoin_fence())
        else {
            return Ok(false);
        };
        let Some(record) = settlement else {
            return Ok(false);
        };
        // Attachment alone is admission, not consumption. Only this execution's
        // settled model delivery can discharge its nested result obligation.
        Ok(record.message_id == message_id
            && record.agent_id == task.agent_id
            && turn.agent_id == task.agent_id
            && record.task_id == task.id
            && record.work_item_id == task.work_item_id
            && record.source == fence.source
            && record.source.parent_turn_id() == Some(turn.turn_id.as_str())
            && record.rejoin_generation == fence.generation
            && record.state == TaskResultSettlementState::Settled
            && record.disposition == Some(TaskResultSettlementDisposition::ModelDelivered)
            && record.activation_id.as_deref() == Some(activation_id)
            && turn.live_input_batches.iter().any(|batch| {
                batch.activation_id == activation_id
                    && batch.result_identities.contains(&record.result_identity)
                    && batch
                        .items
                        .iter()
                        .any(|item| item.message_id == record.message_id)
            }))
    }

    pub(super) fn invocation_turn_for_attempt(
        &self,
        child_agent_id: &str,
        execution: &crate::domain::execution_protocol::ExecutionProtocolState,
        attempt: &crate::domain::execution_protocol::ExecutionAttempt,
        relevant: impl FnOnce(&crate::types::TurnRecord) -> bool,
    ) -> Result<Option<crate::types::TurnRecord>> {
        anyhow::ensure!(
            attempt.agent_id == child_agent_id && execution.agent_id == child_agent_id,
            ChildInvocationReason::SourceMismatch
        );
        let Some(source_id) = attempt.source_message_id.as_deref() else {
            return Ok(None);
        };
        self.runtime_db().with_read(|connection| {
            let transaction = connection.transaction()?;
            let read = crate::runtime_db::context_inputs::ContextDurableRead::new(
                &transaction,
                child_agent_id,
            );
            let Some(turn_id) = read.assigned_turn_for_message(source_id)? else {
                return Ok(None);
            };
            let source = read
                .message_by_id(source_id)?
                .ok_or(ChildInvocationReason::SourceMismatch)?;
            let attached = crate::runtime_db::task_result_settlement::live_turn::
                attached_turn_for_activation_tx(&transaction, attempt, true)?;
            let turn = if let Some(turn) = attached {
                turn
            } else {
                // An invalid or ambiguous attachment cannot degrade to a legacy
                // batchless owning-input lookup.
                let has_attachment: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM turn_records
                     WHERE agent_id = ?1 AND (
                       EXISTS(SELECT 1 FROM json_each(payload_json, '$.live_input_batches') batch
                         WHERE json_extract(batch.value, '$.activation_id') = ?2)
                       OR json_extract(payload_json, '$.idle_input_batch.activation_id') = ?2))",
                    rusqlite::params![child_agent_id, attempt.attempt_id],
                    |row| row.get(0),
                )?;
                anyhow::ensure!(!has_attachment, ChildInvocationReason::SourceMismatch);
                read.turn_by_id(&turn_id)?
                    .ok_or(ChildInvocationReason::MissingCanonicalTerminal)?
            };
            if !relevant(&turn) {
                return Ok(None);
            }
            anyhow::ensure!(
                crate::runtime::provider_recovery::attempt_turn_relation_matches(
                    &source,
                    &turn,
                    &turn_id,
                    attempt,
                    execution,
                    |id| read.turn_by_id(id),
                )?,
                ChildInvocationReason::SourceMismatch
            );
            Ok(Some(turn))
        })
    }

    pub(super) fn invocation_terminal_evidence_for_turn(
        &self,
        child_agent_id: &str,
        delivery_id: &str,
        execution: &crate::domain::execution_protocol::ExecutionProtocolState,
        attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    ) -> Result<Option<InvocationTerminalEvidence>> {
        let Some(turn) =
            self.invocation_turn_for_attempt(child_agent_id, execution, attempt, |_| true)?
        else {
            return Ok(None);
        };
        let turn_id = turn.turn_id;
        let terminal = turn
            .terminal
            .ok_or(ChildInvocationReason::MissingCanonicalTerminal)?;
        let status = match terminal.kind {
            crate::types::TurnTerminalKind::Completed => TaskStatus::Completed,
            crate::types::TurnTerminalKind::Aborted => TaskStatus::Cancelled,
            crate::types::TurnTerminalKind::Interrupted => TaskStatus::Interrupted,
            _ => TaskStatus::Failed,
        };
        let text = self
            .assistant_text_for_turn(child_agent_id, &turn_id)?
            .or(terminal.reason)
            .unwrap_or_else(|| {
                format!(
                    "agent invocation delivery {delivery_id} completed without additional output"
                )
            });
        Ok(Some(InvocationTerminalEvidence {
            status,
            text,
            activation_id: Some(attempt.attempt_id.clone()),
            turn_id: Some(turn_id),
            completion_ref: None,
        }))
    }

    fn invocation_terminal_evidence_for_completion(
        &self,
        storage: &AppStorage,
        attempt: &crate::domain::execution_protocol::ExecutionAttempt,
        completion: &str,
    ) -> Result<InvocationTerminalEvidence> {
        Ok(InvocationTerminalEvidence {
            status: TaskStatus::Completed,
            text: storage
                .read_brief_by_id(completion)?
                .ok_or(ChildInvocationReason::MissingCanonicalTerminal)?
                .text,
            activation_id: Some(attempt.attempt_id.clone()),
            turn_id: attempt.turn_id.clone(),
            completion_ref: Some(completion.to_string()),
        })
    }

    pub(super) fn assistant_text_for_turn(
        &self,
        agent_id: &str,
        turn_id: &str,
    ) -> Result<Option<String>> {
        let text = self
            .runtime_db()
            .transcript_entries()
            .for_turn_ids(agent_id, &[turn_id.to_string()])?
            .into_iter()
            .filter(|entry| {
                entry.kind == TranscriptEntryKind::AssistantRound
                    && entry.data.get("round_purpose").and_then(Value::as_str)
                        != Some("runtime_checkpoint")
            })
            .flat_map(|entry| {
                entry
                    .data
                    .get("blocks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            })
            .filter_map(|block| {
                (block.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| block.get("text").and_then(Value::as_str))
                    .flatten()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(ToString::to_string)
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        Ok((!text.is_empty()).then_some(text))
    }

    pub(super) async fn invocation_terminal_result(
        &self,
        storage: &AppStorage,
        identity: &AgentIdentityRecord,
        delivery_id: &str,
        evidence: InvocationTerminalEvidence,
        worktree: bool,
    ) -> Result<ChildTaskTerminalResult> {
        let loaded: Option<crate::runtime::ChildMonitorRead> = match self
            .monitor_runtime(&identity.agent_id, identity.incarnation)
            .await?
        {
            Some(runtime) => Some(runtime.child_monitor_read(identity.incarnation).await?),
            None => None,
        };
        let cold = if loaded.is_none() {
            self.require_cold_monitor_scope(&identity.agent_id, identity.incarnation)?;
            Some(
                storage
                    .read_agent()?
                    .unwrap_or_else(|| stopped_unloaded_agent(&identity.agent_id)),
            )
        } else {
            None
        };
        let state = loaded
            .as_ref()
            .map(|read| read.state())
            .or(cold.as_ref())
            .expect("loaded or genuine cold State");
        let db = self.runtime_db().clone();
        let read_storage = storage.clone();
        let agent_id = identity.agent_id.clone();
        let turn_id = evidence.turn_id.clone();
        let (turn, briefs) = spawn_blocking(move || -> Result<_> {
            let turn = turn_id
                .as_deref()
                .map(|turn_id| db.turn_records().by_id(Some(&agent_id), turn_id))
                .transpose()?
                .flatten();
            let briefs = turn_id
                .as_deref()
                .map(|turn_id| read_storage.read_briefs_for_turn(turn_id))
                .transpose()?
                .unwrap_or_default();
            Ok((turn, briefs))
        })
        .await??;
        // Terminal observability belongs to this invocation, never later child activity.
        let observability = crate::types::ChildAgentObservabilitySnapshot {
            phase: crate::types::ChildAgentPhase::Terminal,
            blocked_reason: None,
            waiting_reason: None,
            current_work_item_id: turn.and_then(|turn| turn.current_work_item_id),
            work_summary: None,
            last_progress_brief: briefs
                .iter()
                .rev()
                .find(|brief| brief.kind == crate::types::BriefKind::Ack)
                .map(|brief| brief.text.clone()),
            last_result_brief: Some(evidence.text.clone()),
        };
        let mut metadata = json!({
            "target_agent_id": identity.agent_id,
            "target_agent_kind": identity.kind,
            "target_agent_visibility": identity.visibility,
            "target_agent_ownership": identity.ownership(),
            "target_agent_profile_preset": identity.profile_preset(),
            "delivery_id": delivery_id,
            "activation_id": evidence.activation_id,
            "turn_id": evidence.turn_id,
            "completion_ref": evidence.completion_ref,
            "child_observability": observability,
            "token_usage": json!({
                "total": crate::types::TokenUsage::new(state.total_input_tokens, state.total_output_tokens),
                "last_turn": state.last_turn_token_usage.clone(),
                "total_model_rounds": state.total_model_rounds,
            }),
        });
        if identity.kind == AgentKind::Child {
            metadata["child_agent_id"] = json!(identity.agent_id);
            metadata["child_kind"] = json!(identity.kind);
            metadata["child_visibility"] = json!(identity.visibility);
            metadata["child_ownership"] = json!(identity.ownership());
            metadata["child_profile_preset"] = json!(identity.profile_preset());
        }
        if worktree {
            if let Some(worktree) = state.worktree_session.as_ref() {
                let changed_files =
                    Self::detect_changed_files_for_worktree(&worktree.worktree_path)
                        .await
                        .unwrap_or_default();
                metadata["worktree"] = json!({
                    "worktree_path": worktree.worktree_path,
                    "worktree_branch": worktree.worktree_branch,
                    "changed_files": changed_files,
                });
            }
        }
        Ok(ChildTaskTerminalResult {
            status: evidence.status,
            text: evidence.text,
            task_detail: Some(metadata),
        })
    }

    async fn detect_changed_files_for_worktree(
        worktree_path: &std::path::Path,
    ) -> Result<Vec<String>> {
        let worktree_path = worktree_path.to_path_buf();
        spawn_blocking(move || -> Result<Vec<String>> {
            let output = std::process::Command::new("git")
                .arg("status")
                .arg("--porcelain")
                .current_dir(&worktree_path)
                .output()?;
            if !output.status.success() {
                return Ok(Vec::new());
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            let mut changed_files = stdout
                .lines()
                .filter(|line| !line.is_empty())
                .map(|line| {
                    let parts = line.trim().splitn(2, ' ').collect::<Vec<_>>();
                    if parts.len() > 1 {
                        parts[1].to_string()
                    } else {
                        line.to_string()
                    }
                })
                .collect::<Vec<_>>();
            changed_files.sort();
            Ok(changed_files)
        })
        .await?
    }
}
