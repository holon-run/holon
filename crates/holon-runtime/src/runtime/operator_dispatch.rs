use super::message_dispatch::InteractiveDispatchContext;
use super::*;
use crate::config::ModelRouteRef;
use crate::runtime::turn::TurnModelSelection;
use crate::runtime::turn::TurnTerminalTransition;
use crate::tool::{ApplyPatchSurface, ToolSpec};
use crate::types::{AgentCapabilityFamily, ExecutionAdmissionProvenance};
use holon_context::assembly::CurrentInputNotice;

enum PreparedInteractiveTurn {
    Settled(TurnTerminalTransition),
    Ready {
        built: EffectivePrompt,
        model_selection: TurnModelSelection,
        context_build_started: std::time::Instant,
    },
}

pub(super) fn idle_input_budget(
    built: &EffectivePrompt,
) -> input_consumption::projection::InputBudget {
    let non_input_tokens = built
        .context_sections
        .iter()
        .filter(|section| {
            !matches!(
                section.name.as_str(),
                "current_input" | "pending_task_results"
            )
        })
        .map(crate::context::estimate_section_tokens)
        .sum::<usize>();
    // The planner has already reserved request-scoped runtime time.
    input_consumption::projection::InputBudget {
        tokens: built
            .context_plan_evidence
            .total_budget_estimated_tokens
            .saturating_sub(non_input_tokens),
        bytes: input_consumption::INPUT_BATCH_BYTES,
    }
}

fn record_operator_span(
    parent: Option<&crate::observability::TraceContext>,
    name: &'static str,
    started_at: chrono::DateTime<chrono::Utc>,
    message: &MessageEnvelope,
) {
    let Some(parent) = parent else {
        return;
    };
    let context = parent.child();
    crate::observability::record_span(
        &context,
        crate::observability::completed_span(
            name,
            &context,
            Some(parent.span_id.clone()),
            started_at,
            crate::observability::TraceSpanStatus::Ok,
            crate::observability::TraceAttributes {
                agent_id: Some(message.agent_id.clone()),
                message_id: Some(message.id.clone()),
                turn_id: message.turn_id.clone(),
                work_item_id: message.work_item_id.clone(),
                task_id: message.task_id.clone(),
                ..Default::default()
            },
        ),
    );
}

impl RuntimeHandle {
    #[cfg(test)]
    pub(super) async fn process_interactive_message(
        &self,
        message: &MessageEnvelope,
        loop_control: LoopControlOptions,
    ) -> Result<()> {
        let persisted_message = self.enqueue(message.clone()).await?;
        let scheduled = match scheduler_executor::SchedulerDecisionExecutor::new(self)
            .poll()
            .await?
        {
            scheduler_executor::RunLoopPoll::Message(scheduled) => scheduled,
            _ => return Err(anyhow!("test message was not admitted by the scheduler")),
        };
        if scheduled.message.id != persisted_message.id {
            return Err(anyhow!("scheduler claimed an unexpected test message"));
        }
        self.process_scheduled_interactive_message_for_test(scheduled, loop_control)
            .await
    }

    #[cfg(test)]
    pub(super) async fn process_scheduled_interactive_message_for_test(
        &self,
        scheduled: scheduler_executor::ScheduledMessage,
        loop_control: LoopControlOptions,
    ) -> Result<()> {
        let _provider_admission =
            self.activate_provider_admission(scheduled.dispatch_plan.provider_admission.clone())?;
        let original_run_id = scheduled
            .running_state
            .current_run_id
            .as_deref()
            .context("test dispatch has no original run")?;
        let started = std::time::Instant::now();
        let completion = scheduled.run_completion.lease();
        let result = Box::pin(
            self.process_interactive_dispatch_with_cleanup(
                &scheduled.message,
                scheduled.dispatch_plan.continuation_resolution.as_ref(),
                scheduled
                    .dispatch_plan
                    .execution_admission_provenance
                    .clone(),
                loop_control,
                scheduled
                    .message
                    .trace_context
                    .as_ref()
                    .map(crate::observability::TraceContext::child),
                Some(scheduled.dispatch_plan.interactive_context()),
            ),
        )
        .await;
        let settled = self
            .finish_scheduled_message_processing(
                &scheduled.message,
                original_run_id,
                started,
                result,
            )
            .await;
        drop(scheduled);
        self.finish_original_stopped_dispatch(completion).await?;
        settled
    }

    #[cfg(test)]
    pub(super) async fn process_interactive_message_deferred_with_cleanup(
        &self,
        message: &MessageEnvelope,
        continuation_resolution: Option<&ContinuationResolution>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        loop_control: LoopControlOptions,
        trace_context: Option<crate::observability::TraceContext>,
    ) -> Result<TurnTerminalTransition> {
        Box::pin(self.process_interactive_dispatch_with_cleanup(
            message,
            continuation_resolution,
            execution_admission_provenance,
            loop_control,
            trace_context,
            None,
        ))
        .await
    }

    #[inline(never)]
    pub(super) fn process_interactive_dispatch_with_cleanup<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        continuation_resolution: Option<&'a ContinuationResolution>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        loop_control: LoopControlOptions,
        trace_context: Option<crate::observability::TraceContext>,
        dispatch: Option<InteractiveDispatchContext<'a>>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<TurnTerminalTransition>> + Send + 'a>,
    > {
        Box::pin(self.process_interactive_dispatch_with_cleanup_inner(
            message,
            continuation_resolution,
            execution_admission_provenance,
            loop_control,
            trace_context,
            dispatch,
        ))
    }

    async fn process_interactive_dispatch_with_cleanup_inner(
        &self,
        message: &MessageEnvelope,
        continuation_resolution: Option<&ContinuationResolution>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        loop_control: LoopControlOptions,
        trace_context: Option<crate::observability::TraceContext>,
        dispatch: Option<InteractiveDispatchContext<'_>>,
    ) -> Result<TurnTerminalTransition> {
        let result = Box::pin(self.process_interactive_message_deferred(
            message,
            continuation_resolution,
            execution_admission_provenance,
            loop_control,
            trace_context,
            dispatch,
        ))
        .await;
        let cleanup = self.reconfigure_provider_for_turn(None).await;
        match (result, cleanup) {
            (Ok(transition), Ok(())) => Ok(transition),
            (Ok(_), Err(error)) => Err(error.context("failed to clear turn-local model selection")),
            (Err(error), Ok(())) => Err(error),
            (Err(error), Err(cleanup_error)) => Err(error.context(format!(
                "also failed to clear turn-local model selection: {cleanup_error}"
            ))),
        }
    }

    #[inline(never)]
    pub(super) fn process_interactive_message_deferred<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        continuation_resolution: Option<&'a ContinuationResolution>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        loop_control: LoopControlOptions,
        trace_context: Option<crate::observability::TraceContext>,
        dispatch: Option<InteractiveDispatchContext<'a>>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<TurnTerminalTransition>> + Send + 'a>,
    > {
        // Release construction temporaries before polling nested provider callbacks.
        Box::pin(self.process_interactive_message_deferred_inner(
            message,
            continuation_resolution,
            execution_admission_provenance,
            loop_control,
            trace_context,
            dispatch,
        ))
    }

    async fn process_interactive_message_deferred_inner(
        &self,
        message: &MessageEnvelope,
        continuation_resolution: Option<&ContinuationResolution>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        loop_control: LoopControlOptions,
        trace_context: Option<crate::observability::TraceContext>,
        dispatch: Option<InteractiveDispatchContext<'_>>,
    ) -> Result<TurnTerminalTransition> {
        let (built, model_selection, context_build_started) = match self
            .prepare_interactive_message_turn(
                message,
                continuation_resolution,
                execution_admission_provenance,
                trace_context.as_ref(),
                dispatch,
            )
            .await?
        {
            PreparedInteractiveTurn::Settled(transition) => return Ok(transition),
            PreparedInteractiveTurn::Ready {
                built,
                model_selection,
                context_build_started,
            } => (built, model_selection, context_build_started),
        };
        let outcome = self
            .run_agent_loop_deferred(
                &message.agent_id,
                message.effective_authority_class(),
                built,
                model_selection,
                loop_control,
                trace_context.clone(),
            )
            .await?;
        #[cfg(all(test, holon_lib_test_shard = "d"))]
        self.check_operator_dispatch_reader_failure(true)?;
        crate::diagnostics::record_turn_total(context_build_started.elapsed());
        self.finalize_interactive_message_turn(message, outcome, trace_context.as_ref())
            .await
    }

    #[inline(never)]
    fn prepare_interactive_message_turn<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        continuation_resolution: Option<&'a ContinuationResolution>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        trace_context: Option<&'a crate::observability::TraceContext>,
        dispatch: Option<InteractiveDispatchContext<'a>>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<PreparedInteractiveTurn>> + Send + 'a>,
    > {
        // Keep turn-startup and context-preparation temporaries off the poll
        // stack while `run_agent_loop_deferred` executes nested provider/tool work.
        Box::pin(async move {
            if !matches!(
                execution_admission_provenance.as_ref(),
                Some(ExecutionAdmissionProvenance::Canonical { .. })
            ) {
                return Err(anyhow!(
                    "model turn requires canonical execution admission provenance"
                ));
            }
            let (operator_binding_id, operator_reply_route_id) =
                Self::operator_transport_from_message(message);
            let current_input_notice = dispatch.and_then(|dispatch| dispatch.current_input_notice);
            let acp_binding = self.acp_driver_binding().await?;
            let prior_acp_recovery_summary = if acp_binding.is_some() {
                // `begin_*_turn` clears `state.last_turn_terminal` before the ACP
                // driver runs; capture the previous assistant summary first so a
                // rotated ACP session still receives its bounded handoff.
                super::acp::bounded_recovery_summary(&self.agent_state().await?)
            } else {
                None
            };
            let (dispatch_turn_id, _) = if let Some(dispatch) = dispatch {
                self.begin_dispatch_turn(
                    message,
                    operator_binding_id.as_deref(),
                    operator_reply_route_id.as_deref(),
                    execution_admission_provenance,
                    dispatch.prior_closure,
                )
                .await?
            } else {
                self.begin_interactive_turn_with_provenance(
                    Some(message),
                    operator_binding_id.as_deref(),
                    operator_reply_route_id.as_deref(),
                    execution_admission_provenance,
                )
                .await?
            };
            if let Some(binding) = acp_binding {
                let transition = Box::pin(self.settle_acp_interactive_turn(
                    message,
                    &binding,
                    trace_context,
                    current_input_notice,
                    prior_acp_recovery_summary,
                ))
                .await?;
                return Ok(PreparedInteractiveTurn::Settled(transition));
            }
            #[cfg(all(test, holon_lib_test_shard = "d"))]
            self.check_operator_dispatch_reader_failure(false)?;
            let mut model_selection = TurnModelSelection::from_message(message)?;
            let provider_admission = self.active_provider_admission()?;
            model_selection.admitted_model = provider_admission
                .as_ref()
                .map(|admission| admission.model().clone());
            self.reconfigure_provider_for_turn(model_selection.fallback_model())
                .await?;
            let provider_inputs_recovered = if model_selection.recovery.is_some() {
                self.recover_provider_result_inputs(message).await?
            } else {
                false
            };
            if let Some(recovery) = model_selection.recovery.as_ref() {
                let mut mutation = self.begin_mutation().await?;
                let roots = crate::runtime::provider_recovery::continuity_sources(message)?
                    .map(|(turn, source, _)| {
                        std::collections::BTreeSet::from([
                            super::resident_input_evidence::InputEvidenceKey::new(
                                super::resident_input_evidence::InputEvidenceFamily::Turn,
                                turn,
                            ),
                            super::resident_input_evidence::InputEvidenceKey::new(
                                super::resident_input_evidence::InputEvidenceFamily::Message,
                                source,
                            ),
                        ])
                    })
                    .unwrap_or_default();
                mutation
                    .prepare_owner_inputs(roots, Default::default())
                    .await?;
                let captured = mutation.capture_input_evidence()?;
                let protocol = captured.protocol_state()?;
                let source = crate::runtime::provider_recovery::resolve_from_captured(
                    &captured, message, &protocol,
                )?;
                let (turn_id, run_id) = (
                    mutation.state.current_turn_id.clone(),
                    mutation.state.current_run_id.clone(),
                );
                drop(mutation);
                self.append_original_audit_event(AuditEvent::legacy(
                    "recovery_turn_started",
                    serde_json::json!({
                        "agent_id": message.agent_id,
                        "message_id": message.id,
                        "turn_id": turn_id,
                        "run_id": run_id,
                        "fallback_model_ref": model_selection.fallback_model(),
                        "requested_fallback_model_ref": recovery.fallback_model_ref,
                        "admitted_model_ref": model_selection.admitted_model,
                        "reselection_reason": provider_admission
                            .as_ref()
                            .and_then(|admission| admission.recovery_reselection_reason()),
                        "source_turn_id": recovery.source_turn_id,
                        "source_message_id": recovery.source_message_id,
                        "root_message_id": source.root_message.id,
                        "predecessor_attempt_id": source.predecessor.attempt_id,
                        "source_binding": source.predecessor.binding,
                        "source_terminal_kind": recovery.source_terminal_kind,
                        "source_round": recovery.source_round,
                    }),
                ))
                .await?;
            }
            self.record_incoming_transcript_entry(message).await?;
            self.append_original_audit_event(brief::make_acknowledgement_event(message))
                .await?;
            let context_build_started = std::time::Instant::now();
            let _context_preparation =
                crate::diagnostics::io_probe::context_preparation(&message.agent_id);
            let context_build_started_at = chrono::Utc::now();
            let live_recovered = provider_inputs_recovered
                || Box::pin(self.recover_interrupted_live_inputs(message)).await?;
            let mut idle_results_checked = live_recovered;
            let mut idle_batch_checked = live_recovered;
            let built = loop {
                // Idle ACKs can replace Work's publication. Re-enter the explicit
                // preparation barrier before capturing another pure Context view.
                let built = self
                    .prepare_loaded_context_prompt(
                        message,
                        continuation_resolution,
                        model_selection.fallback_model(),
                        &dispatch_turn_id,
                        current_input_notice,
                    )
                    .await?;
                let available_bytes = idle_input_budget(&built);
                if !idle_results_checked {
                    idle_results_checked = true;
                    if Box::pin(self.admit_idle_task_results(message, available_bytes)).await? {
                        continue;
                    }
                }
                if !idle_batch_checked {
                    idle_batch_checked = true;
                    if Box::pin(self.attach_idle_sender_inputs(message, available_bytes)).await? {
                        continue;
                    }
                }
                break built;
            };
            let context_build_ms = context_build_started.elapsed().as_millis() as u64;
            let (turn_index, run_id) = {
                let guard = self.inner.agent.lock().await;
                (guard.state.turn_index, guard.state.current_run_id.clone())
            };
            let mut context_built = AuditEvent::legacy(
                "turn_context_built",
                serde_json::json!({
                    "agent_id": message.agent_id.clone(),
                    "message_id": message.id.clone(),
                    "turn_index": turn_index,
                    "run_id": run_id,
                    "duration_ms": context_build_ms,
                    "context_section_count": built.context_sections.len(),
                    "rendered_context_chars": built.rendered_context_attachment.chars().count(),
                    "rendered_system_chars": built.rendered_system_prompt.chars().count(),
                    "agents_md_warnings": built.rendered.agents_md_warnings.clone(),
                }),
            );
            if message.kind == MessageKind::OperatorPrompt && dispatch.is_some() {
                context_built.id = crate::runtime_db::dispatch_memory::operator_provider_entry_id(
                    &dispatch_turn_id,
                );
            }
            self.append_original_audit_event(context_built).await?;
            record_operator_span(
                trace_context,
                "holon.turn.context_build",
                context_build_started_at,
                message,
            );
            Ok(PreparedInteractiveTurn::Ready {
                built,
                model_selection,
                context_build_started,
            })
        })
    }

    #[inline(never)]
    fn finalize_interactive_message_turn<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        mut outcome: turn::AgentLoopOutcome,
        trace_context: Option<&'a crate::observability::TraceContext>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<TurnTerminalTransition>> + Send + 'a>,
    > {
        // Keep brief and sleep settlement frames off the stack during active
        // agent loop polling.
        Box::pin(async move {
            let cleanup_started = std::time::Instant::now();
            let cleanup_started_at = chrono::Utc::now();

            if outcome.prepared_work_item_completion.is_some() {
                // The completion report brief, WorkItem transition, tool execution,
                // Turn terminal, queue claim, and execution outcome are committed
                // together by the outer canonical terminal settlement.
            } else if let Some(prepared) = outcome.prepared_wait_for.as_mut() {
                if prepared.delivery == crate::tool::tools::wait_for::WaitForDeliveryArg::Final
                    && !outcome.final_text.trim().is_empty()
                {
                    let mut brief =
                        brief::make_result(&message.agent_id, message, outcome.final_text.clone());
                    if !outcome.final_citations.is_empty() {
                        brief.citations = Some(outcome.final_citations.clone());
                    }
                    brief.turn_index = Some(outcome.turn_index);
                    brief.turn_id = Some(outcome.terminal.turn_id.clone());
                    {
                        let guard = self.inner.agent.lock().await;
                        brief.workspace_id = guard
                            .state
                            .active_workspace_entry
                            .as_ref()
                            .map(|entry| entry.workspace_id.clone())
                            .unwrap_or_else(|| {
                                crate::types::agent_home_workspace_id(&message.agent_id)
                            });
                        brief.work_item_id = prepared
                            .registration
                            .condition
                            .work_item_id
                            .clone()
                            .or_else(|| guard.state.current_turn_work_item_id.clone());
                    }
                    bind_brief_to_assistant_round(
                        &mut brief,
                        outcome.final_text_source_assistant_round_id.as_deref(),
                    );
                    prepared.brief = Some(brief);
                    outcome.terminal.no_brief_reason = None;
                } else if prepared.delivery
                    == crate::tool::tools::wait_for::WaitForDeliveryArg::Silent
                {
                    outcome.terminal.no_brief_reason = Some(TurnNoBriefReason::ToolOnlyWait);
                }
            } else if outcome.terminal_kind.is_failure() {
                let mut brief =
                    brief::make_failure(&message.agent_id, message, outcome.final_text.clone());
                if !outcome.final_citations.is_empty() {
                    brief.citations = Some(outcome.final_citations.clone());
                }
                brief.turn_index = Some(outcome.turn_index);
                bind_brief_to_assistant_round(
                    &mut brief,
                    outcome.final_text_source_assistant_round_id.as_deref(),
                );
                let delivery_started_at = chrono::Utc::now();
                self.persist_brief(&brief).await?;
                record_operator_span(
                    trace_context,
                    "holon.delivery",
                    delivery_started_at,
                    message,
                );
                outcome.terminal.no_brief_reason = None;
            } else if !outcome.final_text.trim().is_empty() {
                // Always generate the normal result brief (no longer suppressed for
                // promoted completion reports). The same turn supports multiple briefs,
                // and the normal brief and promoted completion reports serve different
                // purposes — the former records the turn-level operator delivery, the
                // latter records the work-item-level completion. A tool-only waiting turn
                // has no operator delivery, so it must not create an empty result brief.
                let mut brief =
                    brief::make_result(&message.agent_id, message, outcome.final_text.clone());
                if !outcome.final_citations.is_empty() {
                    brief.citations = Some(outcome.final_citations.clone());
                }
                brief.turn_index = Some(outcome.turn_index);
                bind_brief_to_assistant_round(
                    &mut brief,
                    outcome.final_text_source_assistant_round_id.as_deref(),
                );
                let delivery_started_at = chrono::Utc::now();
                self.persist_brief(&brief).await?;
                record_operator_span(
                    trace_context,
                    "holon.delivery",
                    delivery_started_at,
                    message,
                );
                outcome.terminal.no_brief_reason = None;
            }
            let mut turn_record = self.build_turn_record(&outcome.terminal).await?;
            if let Some(prepared) = outcome.prepared_work_item_completion.as_ref() {
                turn_record.include_brief(&prepared.brief.id)?;
                turn_record.include_completed_work_item(&prepared.record.id)?;
                if let Some(tool_execution) = prepared.tool_execution.as_ref() {
                    turn_record.include_tool_execution(&tool_execution.id)?;
                }
            }
            if let Some(prepared) = outcome.prepared_wait_for.as_mut() {
                prepared.brief_publication_scope =
                    Some(crate::runtime::WaitForBriefPublicationScope {
                        existing_brief_ids: turn_record.clone_brief_ids()?,
                    });
                if let Some(brief) = prepared.brief.as_ref() {
                    turn_record.include_brief(&brief.id)?;
                }
                turn_record.include_wait_condition(&prepared.registration.condition.id)?;
                if let Some(tool_execution) = prepared.tool_execution.as_ref() {
                    turn_record.include_tool_execution(&tool_execution.id)?;
                }
            }
            self.promote_turn_active_skills().await?;

            if outcome.should_sleep
                && outcome.prepared_work_item_completion.is_none()
                && outcome.prepared_wait_for.is_none()
            {
                if outcome.allow_sleep_runnable_work_override {
                    self.transition_to_sleep(outcome.sleep_duration_ms).await?;
                } else {
                    self.transition_to_sleep_with_runnable_override(
                        outcome.sleep_duration_ms,
                        false,
                    )
                    .await?;
                }
            }

            crate::diagnostics::record_turn_cleanup(cleanup_started.elapsed());
            record_operator_span(
                trace_context,
                "holon.turn.cleanup",
                cleanup_started_at,
                message,
            );
            let mut transition = TurnTerminalTransition {
                terminal: outcome.terminal,
                turn_record,
                prepared_work_item_completion: outcome.prepared_work_item_completion,
                prepared_wait_for: outcome.prepared_wait_for,
                provider_recovery_message: outcome.provider_recovery_message,
                terminal_tool_executions: outcome.terminal_tool_executions,
            };
            transition.normalize_brief_settlement()?;
            Ok(transition)
        })
    }

    /// Run one ACP harness turn and settle it through the normal brief path.
    ///
    /// The harness receives only the admitted message text. Holon system
    /// framing, tool descriptions, and workspace guidance stay on this side.
    async fn settle_acp_interactive_turn(
        &self,
        message: &MessageEnvelope,
        binding: &super::acp::AcpDriverBinding,
        trace_context: Option<&crate::observability::TraceContext>,
        current_input_notice: Option<CurrentInputNotice>,
        prior_recovery_summary: Option<String>,
    ) -> Result<TurnTerminalTransition> {
        let started = std::time::Instant::now();
        let prompt = super::message_dispatch::message_text(&message.body);
        let prompt = match current_input_notice {
            Some(notice) => format!("{}\n\n{prompt}", notice.render()),
            None => prompt,
        };
        let execution = self
            .effective_execution(crate::system::ExecutionScopeKind::AgentTurn)
            .await?;
        // Resolve the turn binding before the harness runs. ACP evidence and
        // the terminal record must share one turn identity; an unassigned turn
        // id is a state bug, not something to synthesize here.
        let state = self.agent_state().await?;
        let turn_metadata = super::acp::AcpTurnMetadata::resolve(
            state.current_turn_id.as_deref(),
            state.turn_index,
            state
                .current_execution_binding
                .as_ref()
                .map(|binding| binding.work_item_id.as_deref()),
            state.current_turn_work_item_id.as_deref(),
            state.current_work_item_id.as_deref(),
            message.effective_authority_class(),
        )?
        .with_prior_recovery_summary(prior_recovery_summary);
        let abort = self.current_run_abort_token().await;
        let cancel = abort
            .as_ref()
            .map(|snapshot| snapshot.token.clone())
            .unwrap_or_else(tokio_util::sync::CancellationToken::new);
        let attachments = super::agent_message_delivery::extract_materialized_attachments(
            message.metadata.as_ref(),
        );
        let text = self
            .run_acp_turn(
                &message.agent_id,
                &prompt,
                &attachments,
                &execution,
                binding,
                &turn_metadata,
                cancel.clone(),
            )
            .await;
        if cancel.is_cancelled() {
            let snapshot = abort.context("ACP turn cancelled without a run abort token")?;
            let run_id = snapshot.run_id.clone();
            let reason = snapshot.reason();
            return Err(crate::runtime::CurrentRunAborted { run_id, reason }.into());
        }
        let super::acp::AcpTurnResult {
            text,
            transcript_entry_id,
        } = text?;
        let mut terminal = crate::types::TurnTerminalRecord {
            turn_id: turn_metadata.turn_id.clone(),
            turn_index: turn_metadata.turn_index,
            kind: crate::types::TurnTerminalKind::Completed,
            reason: None,
            last_assistant_message: Some(text.clone()),
            no_brief_reason: None,
            checkpoint: None,
            completed_at: self.now(),
            duration_ms: started.elapsed().as_millis() as u64,
        };
        if !text.trim().is_empty() {
            let mut brief = brief::make_result(&message.agent_id, message, text);
            brief.turn_index = Some(terminal.turn_index);
            brief.turn_id = Some(terminal.turn_id.clone());
            bind_brief_to_assistant_round(&mut brief, Some(&transcript_entry_id));
            self.persist_brief(&brief).await?;
            record_operator_span(trace_context, "holon.delivery", chrono::Utc::now(), message);
        } else {
            terminal.no_brief_reason = Some(crate::types::TurnNoBriefReason::ToolOnlyWait);
        }
        let turn_record = self.build_turn_record(&terminal).await?;
        self.transition_to_sleep(None).await?;
        let mut transition = TurnTerminalTransition {
            terminal,
            turn_record,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: Vec::new(),
        };
        transition.normalize_brief_settlement()?;
        Ok(transition)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) async fn filtered_tool_specs(&self) -> Result<Vec<crate::tool::ToolSpec>> {
        self.filtered_tool_specs_for_apply_patch_surface(ApplyPatchSurface::UnifiedDiffJson)
            .await
    }

    async fn filtered_tool_specs_for_apply_patch_surface(
        &self,
        apply_patch_surface: ApplyPatchSurface,
    ) -> Result<Vec<crate::tool::ToolSpec>> {
        let capability_policy = self.agent_capability_policy().await?;
        let identity = self.agent_identity_view().await?;
        self.tool_specs_for_apply_patch_surface(
            apply_patch_surface,
            |family| {
                capability_policy
                    .as_ref()
                    .is_none_or(|policy| policy.allows(family))
            },
            identity.ownership != crate::types::AgentOwnership::ParentSupervised,
        )
    }

    fn tool_specs_for_apply_patch_surface(
        &self,
        apply_patch_surface: ApplyPatchSurface,
        allows: impl Fn(AgentCapabilityFamily) -> bool,
        allows_invoke_agent: bool,
    ) -> Result<Vec<ToolSpec>> {
        let image_generation_configured = self
            .inner
            .config_snapshot
            .load()
            .model_catalog
            .image_generation_model
            .is_some();
        Ok(crate::tool::dispatch::filter_model_tool_specs_for_policy(
            self.inner
                .tools
                .tool_specs_with_families_for_apply_patch_surface(apply_patch_surface)?,
            allows,
        )
        .into_iter()
        .filter(|tool| {
            tool.name != crate::tool::names::GENERATE_IMAGE || image_generation_configured
        })
        .filter(|tool| tool.name != crate::tool::names::INVOKE_AGENT || allows_invoke_agent)
        .filter(|tool| {
            tool.name != crate::tool::names::X_SEARCH || self.x_search_config().is_some()
        })
        .filter(|tool| {
            tool.name != crate::tool::names::ADVISORY_DECISION
                || self.advisory_decision_tool_config().0
        })
        .collect())
    }

    pub async fn preview_prompt(
        &self,
        text: String,
        authority_class: AuthorityClass,
    ) -> Result<EffectivePrompt> {
        let message = MessageEnvelope::new(
            self.agent_id().await?,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("debug_prompt".into()),
                actor_display_name: None,
            },
            authority_class.clone(),
            Priority::Normal,
            MessageBody::Text { text },
        )
        .with_admission(
            MessageDeliverySurface::CliPrompt,
            AdmissionContext::LocalProcess,
        );
        self.prepare_prompt_preview(&message).await
    }

    pub(super) async fn build_subagent_prompt_for_workspace(
        &self,
        agent_id: &str,
        prompt: &str,
        authority_class: &AuthorityClass,
        execution: &EffectiveExecution,
    ) -> Result<EffectivePrompt> {
        let message = MessageEnvelope::new(
            agent_id.to_string(),
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "subagent".into(),
            },
            authority_class.clone(),
            Priority::Next,
            MessageBody::Text {
                text: prompt.to_string(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        let loaded_agents_md = load_agents_md(
            self.user_home().as_deref(),
            self.agent_home().as_path(),
            execution
                .workspace
                .workspace_id()
                .map(|_| execution.workspace.workspace_anchor()),
        )?;
        let loaded_agent_memory = load_agent_memory(self.agent_home().as_path())?;
        let state = self
            .inner
            .storage
            .read_agent()?
            .unwrap_or_else(|| AgentState::new(agent_id.to_string()));
        let name = match self.inner.host_bridge.as_ref() {
            Some(bridge) => bridge
                .identity_for_agent(agent_id)
                .await?
                .and_then(|identity| identity.name),
            None => None,
        };
        let identity = AgentIdentityView {
            agent_id: agent_id.to_string(),
            name,
            kind: AgentKind::Child,
            visibility: crate::types::AgentVisibility::Private,
            ownership: crate::types::AgentOwnership::ParentSupervised,
            profile_preset: crate::types::AgentProfilePreset::PrivateChild,
            can_rename: false,
            status: crate::types::AgentRegistryStatus::Active,
            is_default_agent: false,
            incarnation: 1,
            parent_agent_id: None,
            lineage_parent_agent_id: None,
            delegated_from_task_id: None,
        };
        let skills = self
            .skills_runtime_view_for_state(&state, &identity)
            .await?;
        let continuation = ContinuationTrigger::from_message(&message, None).map(|trigger| {
            resolve_continuation(
                &ClosureDecision {
                    outcome: crate::types::ClosureOutcome::Completed,
                    waiting_reason: None,
                    work_signal: None,
                    runtime_posture: RuntimePosture::Awake,
                    evidence: vec!["synthetic_subagent_prompt_preview".into()],
                },
                &trigger,
            )
        });
        let context_config = self.current_context_config().await;
        build_effective_prompt_with_apply_patch_surface(
            &self.inner.storage,
            &AgentState::new(agent_id.to_string()),
            &execution.snapshot(),
            &message,
            &context_config,
            execution.workspace.execution_root(),
            self.agent_home().as_path(),
            &identity,
            loaded_agents_md,
            loaded_agent_memory,
            &skills,
            &[],
            ApplyPatchSurface::UnifiedDiffJson,
            continuation.as_ref(),
        )
    }

    #[cfg(test)]
    pub(super) async fn provider_tool_selection(
        &self,
    ) -> Result<(
        Arc<dyn AgentProvider>,
        Vec<ToolSpec>,
        ApplyPatchSurface,
        Option<ProviderNativeWebSearchRequest>,
        BuiltinWebSearchSelectionDiagnostics,
    )> {
        self.provider_tool_selection_for_turn(None).await
    }

    pub(super) async fn provider_tool_selection_for_turn(
        &self,
        fallback_model: Option<&ModelRouteRef>,
    ) -> Result<(
        Arc<dyn AgentProvider>,
        Vec<ToolSpec>,
        ApplyPatchSurface,
        Option<ProviderNativeWebSearchRequest>,
        BuiltinWebSearchSelectionDiagnostics,
    )> {
        self.select_provider_tools(fallback_model, None).await
    }

    pub(super) async fn captured_context_tools(
        &self,
        state: &AgentState,
        fallback_model: Option<&ModelRouteRef>,
        allowed: super::context_capture::ContextToolFamilies,
    ) -> Result<(Vec<ToolSpec>, ApplyPatchSurface)> {
        let (_, tools, surface, _, _) = self
            .select_provider_tools(fallback_model, Some((state, allowed)))
            .await?;
        Ok((tools, surface))
    }

    async fn select_provider_tools(
        &self,
        fallback_model: Option<&ModelRouteRef>,
        captured: Option<(&AgentState, super::context_capture::ContextToolFamilies)>,
    ) -> Result<(
        Arc<dyn AgentProvider>,
        Vec<ToolSpec>,
        ApplyPatchSurface,
        Option<ProviderNativeWebSearchRequest>,
        BuiltinWebSearchSelectionDiagnostics,
    )> {
        let provider = self.current_provider().await;
        let web_config = self.web_config();
        let native_search_provider = web_config.native_search_provider();
        let native_web_search_selection = native_web_search_request_for_config(
            provider.builtin_web_search(),
            native_search_provider.as_ref(),
            &web_config.search,
        );
        let native_web_search = native_web_search_selection.request;
        let (apply_patch_surface, available_tools) = if let Some((state, allowed)) = captured {
            let surface = self.apply_patch_surface_for_turn(state, fallback_model);
            let tools = self.tool_specs_for_apply_patch_surface(
                surface,
                |family| allowed.allows(family),
                allowed.allows(AgentCapabilityFamily::LocalEnvironment),
            )?;
            (surface, tools)
        } else {
            let guard = self.inner.agent.lock().await;
            let surface = self.apply_patch_surface_for_turn(&guard.state, fallback_model);
            drop(guard);
            let tools = self
                .filtered_tool_specs_for_apply_patch_surface(surface)
                .await?;
            (surface, tools)
        };
        let available_tools =
            filter_native_web_search_tools(available_tools, native_web_search.is_some());
        let available_tools = provider.prompt_tool_specs(&available_tools);
        Ok((
            provider,
            available_tools,
            apply_patch_surface,
            native_web_search,
            native_web_search_selection.diagnostics,
        ))
    }
}

fn filter_native_web_search_tools(
    tools: Vec<ToolSpec>,
    native_search_configured: bool,
) -> Vec<ToolSpec> {
    // Managed WebSearch is always available alongside native search tools.
    // Native search uses different tool names (e.g. web_search_preview), so
    // there is no conflict — the agent can choose which search surface to use.
    let _ = native_search_configured;
    tools
}

fn validate_builtin_web_search_capability(
    capability: &crate::provider::ProviderBuiltinWebSearchCapability,
) -> Result<()> {
    if capability.provider_model_ref.trim().is_empty() {
        anyhow::bail!("builtin web search capability has empty provider model ref",);
    }
    if capability.provider_transport.trim().is_empty() {
        anyhow::bail!("builtin web search capability has empty provider transport",);
    }
    if capability.provider_base_url.trim().is_empty() {
        anyhow::bail!("builtin web search capability has empty provider base URL",);
    }
    if capability.advertised_tool_type.trim().is_empty() {
        anyhow::bail!("builtin web search capability has empty advertised tool type",);
    }
    if capability.backend_kind.trim().is_empty() {
        anyhow::bail!("builtin web search capability has empty backend kind",);
    }

    let locally_supported = match (
        capability.kind,
        capability.provider_transport.as_str(),
        capability.advertised_tool_type.as_str(),
    ) {
        (ProviderNativeWebSearchKind::OpenAi, "openai_responses", "web_search_preview")
        | (ProviderNativeWebSearchKind::OpenAi, "openai_codex_responses", "web_search")
        | (ProviderNativeWebSearchKind::DeepSeek, "openai_responses", "web_search")
        | (ProviderNativeWebSearchKind::DeepSeek, "openai_responses", "web_search_2025_08_26")
        | (ProviderNativeWebSearchKind::DeepSeek, "anthropic_messages", "web_search_20250305")
        | (ProviderNativeWebSearchKind::Anthropic, "anthropic_messages", "web_search_20250305")
        | (ProviderNativeWebSearchKind::Gemini, "gemini_generate_content", "google_search") => true,
        _ => false,
    };

    if !locally_supported {
        anyhow::bail!(
            "builtin web search capability is incompatible with transport {} and advertised tool type {}",
            capability.provider_transport, capability.advertised_tool_type
        );
    }

    Ok(())
}

fn native_web_search_request_for_config(
    provider_capability: Option<crate::provider::ProviderBuiltinWebSearchCapability>,
    native_search_provider: Option<&(String, WebProviderKind)>,
    web_search: &crate::web::WebSearchConfig,
) -> BuiltinWebSearchSelection {
    let Some(capability) = provider_capability else {
        return builtin_web_search_selection(
            None,
            BuiltinWebSearchSelectionStatus::NotDeclared,
            "active provider does not declare builtin web search",
        );
    };

    if !web_search.enabled {
        return builtin_web_search_selection(
            Some(&capability),
            BuiltinWebSearchSelectionStatus::Disabled,
            "web.search.enabled is false",
        );
    }

    let explicit_native = native_search_provider.and_then(|(provider_id, provider_kind)| {
        provider_kind
            .is_native_search()
            .then_some((provider_id, *provider_kind))
    });
    let explicit_non_auto_provider = web_search.provider.trim() != "auto";
    let (provider_id, required_kind, selection_reason) =
        if let Some((provider_id, provider_kind)) = explicit_native {
            (
                provider_id.clone(),
                provider_kind_to_native_web_search_kind(provider_kind),
                "explicit native web search provider",
            )
        } else if explicit_non_auto_provider {
            return builtin_web_search_selection(
                Some(&capability),
                BuiltinWebSearchSelectionStatus::NotRequested,
                "web.search.provider explicitly selects managed WebSearch",
            );
        } else if web_search.builtin_provider_enabled {
            (
                capability.provider_id.clone(),
                Some(capability.kind),
                "provider-declared builtin web search default",
            )
        } else {
            return builtin_web_search_selection(
                Some(&capability),
                BuiltinWebSearchSelectionStatus::Disabled,
                "web.search.builtin_provider.enabled is false",
            );
        };

    if required_kind != Some(capability.kind) {
        return builtin_web_search_selection(
            Some(&capability),
            BuiltinWebSearchSelectionStatus::NotRequested,
            "configured native web search provider kind does not match active provider capability",
        );
    }

    if let Err(error) = validate_builtin_web_search_capability(&capability) {
        return builtin_web_search_selection(
            Some(&capability),
            BuiltinWebSearchSelectionStatus::Unsupported,
            &format!(
                "native builtin web search configuration is invalid: {error}; update the provider, model, endpoint, or web.search configuration",
            ),
        );
    }

    let request = ProviderNativeWebSearchRequest {
        kind: capability.kind,
        provider_id,
        provider_model_ref: capability.provider_model_ref.clone(),
        advertised_tool_type: capability.advertised_tool_type.clone(),
        backend_kind: capability.backend_kind.clone(),
        max_results: Some(web_search.max_results.max(1)),
    };
    BuiltinWebSearchSelection {
        request: Some(request),
        diagnostics: builtin_web_search_selection_diagnostics(
            Some(&capability),
            BuiltinWebSearchSelectionStatus::Selected,
            Some(selection_reason.into()),
        ),
    }
}

fn provider_kind_to_native_web_search_kind(
    kind: WebProviderKind,
) -> Option<ProviderNativeWebSearchKind> {
    match kind {
        WebProviderKind::OpenAiNative => Some(ProviderNativeWebSearchKind::OpenAi),
        WebProviderKind::AnthropicNative => Some(ProviderNativeWebSearchKind::Anthropic),
        WebProviderKind::GeminiNative => Some(ProviderNativeWebSearchKind::Gemini),
        _ => None,
    }
}

fn builtin_web_search_selection(
    capability: Option<&crate::provider::ProviderBuiltinWebSearchCapability>,
    status: BuiltinWebSearchSelectionStatus,
    reason: &str,
) -> BuiltinWebSearchSelection {
    BuiltinWebSearchSelection {
        request: None,
        diagnostics: builtin_web_search_selection_diagnostics(
            capability,
            status,
            Some(reason.into()),
        ),
    }
}

fn builtin_web_search_selection_diagnostics(
    capability: Option<&crate::provider::ProviderBuiltinWebSearchCapability>,
    status: BuiltinWebSearchSelectionStatus,
    reason: Option<String>,
) -> BuiltinWebSearchSelectionDiagnostics {
    BuiltinWebSearchSelectionDiagnostics {
        status,
        reason,
        provider_id: capability.map(|capability| capability.provider_id.clone()),
        provider_model_ref: capability.map(|capability| capability.provider_model_ref.clone()),
        provider_transport: capability.map(|capability| capability.provider_transport.clone()),
        provider_base_url: capability.map(|capability| {
            crate::provider::sanitize_transport_url(&capability.provider_base_url)
        }),
        advertised_tool_type: capability.map(|capability| capability.advertised_tool_type.clone()),
        backend_kind: capability.map(|capability| capability.backend_kind.clone()),
    }
}

pub(super) fn bind_brief_to_assistant_round(brief: &mut BriefRecord, entry_id: Option<&str>) {
    if let Some(entry_id) = entry_id {
        brief.finalizes_assistant_round_id = Some(entry_id.to_string());
        brief.content_source = crate::types::BriefContentSource::TranscriptEntry {
            entry_id: entry_id.to_string(),
            relation: crate::types::BriefContentSourceRelation::Finalizes,
        };
    }
}

#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
#[cfg(test)]
mod tests {
    use super::*;

    fn capability(
        kind: ProviderNativeWebSearchKind,
        provider_id: &str,
        model_ref: &str,
        transport: &str,
        tool_type: &str,
        backend_kind: &str,
    ) -> crate::provider::ProviderBuiltinWebSearchCapability {
        crate::provider::ProviderBuiltinWebSearchCapability {
            kind,
            provider_id: provider_id.into(),
            provider_model_ref: model_ref.into(),
            provider_transport: transport.into(),
            provider_base_url: "https://api.example.test".into(),
            advertised_tool_type: tool_type.into(),
            backend_kind: backend_kind.into(),
        }
    }

    fn search_config() -> crate::web::WebSearchConfig {
        crate::web::WebSearchConfig::default()
    }

    fn tool_spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: "test tool".into(),
            input_schema: serde_json::json!({"type": "object"}),
            freeform_grammar: None,
        }
    }

    #[test]
    fn managed_web_search_tool_stays_visible_when_builtin_search_not_selected() {
        let tools = filter_native_web_search_tools(
            vec![
                tool_spec(crate::tool::tools::web_search::NAME),
                tool_spec("read_file"),
            ],
            false,
        );

        assert!(tools
            .iter()
            .any(|tool| tool.name == crate::tool::tools::web_search::NAME));
    }

    #[test]
    fn managed_web_search_tool_stays_visible_when_builtin_search_selected() {
        let tools = filter_native_web_search_tools(
            vec![
                tool_spec(crate::tool::tools::web_search::NAME),
                tool_spec("read_file"),
            ],
            true,
        );

        assert!(tools
            .iter()
            .any(|tool| tool.name == crate::tool::tools::web_search::NAME));
        assert!(tools.iter().any(|tool| tool.name == "read_file"));
    }

    #[test]
    fn native_web_search_request_uses_static_capability_without_probe() {
        let native_provider = ("openai-native".to_string(), WebProviderKind::OpenAiNative);
        let selection = native_web_search_request_for_config(
            Some(capability(
                ProviderNativeWebSearchKind::OpenAi,
                "openai-native",
                "openai/gpt-test",
                "openai_responses",
                "web_search_preview",
                "openai_web_search",
            )),
            Some(&native_provider),
            &search_config(),
        );

        let request = selection.request.expect("static capability should select");
        assert_eq!(request.kind, ProviderNativeWebSearchKind::OpenAi);
        assert_eq!(request.advertised_tool_type, "web_search_preview");
    }

    #[test]
    fn native_web_search_request_accepts_gemini_google_search_capability() {
        let native_provider = ("gemini-native".to_string(), WebProviderKind::GeminiNative);
        let selection = native_web_search_request_for_config(
            Some(capability(
                ProviderNativeWebSearchKind::Gemini,
                "gemini",
                "gemini/gemini-test",
                "gemini_generate_content",
                "google_search",
                "gemini_web_search",
            )),
            Some(&native_provider),
            &search_config(),
        );

        let request = selection
            .request
            .expect("gemini google_search capability should select");
        assert_eq!(request.kind, ProviderNativeWebSearchKind::Gemini);
        assert_eq!(request.advertised_tool_type, "google_search");
        assert_eq!(request.backend_kind, "gemini_web_search");
    }

    #[test]
    fn native_web_search_request_rejects_gemini_capability_on_other_transports() {
        let native_provider = ("gemini-native".to_string(), WebProviderKind::GeminiNative);
        let selection = native_web_search_request_for_config(
            Some(capability(
                ProviderNativeWebSearchKind::Gemini,
                "gemini",
                "gemini/gemini-test",
                "openai_responses",
                "web_search_preview",
                "gemini_web_search",
            )),
            Some(&native_provider),
            &search_config(),
        );

        assert!(selection.request.is_none());
        assert_eq!(
            selection.diagnostics.status,
            BuiltinWebSearchSelectionStatus::Unsupported
        );
    }

    #[test]
    fn native_web_search_request_rejects_invalid_configuration_without_fallback() {
        let native_provider = ("openai-native".to_string(), WebProviderKind::OpenAiNative);
        let selection = native_web_search_request_for_config(
            Some(capability(
                ProviderNativeWebSearchKind::OpenAi,
                "openai-native",
                "openai/gpt-test",
                "unsupported_transport",
                "web_search_preview",
                "openai_web_search",
            )),
            Some(&native_provider),
            &search_config(),
        );

        assert!(selection.request.is_none());
        assert_eq!(
            selection.diagnostics.status,
            BuiltinWebSearchSelectionStatus::Unsupported
        );
        let reason = selection.diagnostics.reason.expect("configuration error");
        assert!(reason.contains("update the provider, model, endpoint"));
    }

    #[test]
    fn native_web_search_request_requires_matching_model_provider() {
        let native_provider = ("openai-native".to_string(), WebProviderKind::OpenAiNative);
        let selection = native_web_search_request_for_config(
            Some(capability(
                ProviderNativeWebSearchKind::Anthropic,
                "anthropic",
                "anthropic/claude-test",
                "anthropic_messages",
                "web_search_20250305",
                "anthropic_web_search",
            )),
            Some(&native_provider),
            &search_config(),
        );

        assert!(selection.request.is_none());
        assert_eq!(
            selection.diagnostics.status,
            BuiltinWebSearchSelectionStatus::NotRequested
        );
    }

    #[test]
    fn native_web_search_request_clamps_max_results() {
        let native_provider = ("openai-native".to_string(), WebProviderKind::OpenAiNative);
        let mut config = search_config();
        config.max_results = 0;
        let selection = native_web_search_request_for_config(
            Some(capability(
                ProviderNativeWebSearchKind::OpenAi,
                "openai-native",
                "openai/gpt-test",
                "openai_responses",
                "web_search_preview",
                "openai_web_search",
            )),
            Some(&native_provider),
            &config,
        );

        assert_eq!(
            selection.request.expect("valid capability").max_results,
            Some(1)
        );
    }

    #[test]
    fn builtin_web_search_selection_diagnostics_sanitizes_base_url() {
        let mut capability = capability(
            ProviderNativeWebSearchKind::OpenAi,
            "openai-codex",
            "openai-codex/gpt-codex-test",
            "openai_codex_responses",
            "web_search",
            "openai_codex_web_search",
        );
        capability.provider_base_url =
            "https://user:secret@example.test/path?token=abc#frag".into();

        let diagnostics = builtin_web_search_selection_diagnostics(
            Some(&capability),
            BuiltinWebSearchSelectionStatus::Selected,
            None,
        );

        assert_eq!(
            diagnostics.provider_base_url.as_deref(),
            Some("https://example.test/path")
        );
    }
}
