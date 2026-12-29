//! Typed read capability for explicit context acquisition. No renderer receives it.

use anyhow::{ensure, Result};
use std::collections::BTreeSet;

#[path = "inputs/tasks.rs"]
mod tasks;
pub(crate) use tasks::pending_task_input_roots;

mod turns;
pub(crate) use turns::ContextHistoryTurn;

mod messages;
pub(crate) use messages::ContextHistoryMessage;

mod transcript;
pub(crate) use transcript::ContextHistoryTranscript;

mod briefs;
pub(crate) use briefs::ContextHistoryBrief;

mod tools;
pub(crate) use tools::ContextHistoryTool;

mod brief_text;
pub(crate) use brief_text::ContextHistoryBriefText;

mod assignments;
pub(crate) use assignments::ContextHistoryAssignments;

#[path = "inputs/work.rs"]
mod work;
pub(crate) use work::{
    active_waits as active_waits_for_captured_work, selected_completion_brief_ids,
    work_item as captured_work_item,
};

pub(crate) type AdmittedSettlementInput =
    crate::runtime_db::context_inputs::AdmittedSettlementInput<ContextHistoryMessage>;

use crate::{
    domain::execution_protocol::ExecutionProtocolState,
    runtime::resident_input_evidence::{
        project_tool_record, CapturedInputEvidence, InputEvidenceFamily as Family,
        InputEvidenceKey as Key, InputWindowSelector, PreparedInputEvidence,
        QualifiedInputEvidence, ToolContextProjection,
    },
    runtime::resident_work::{CapturedWork, WorkCompletionDeliveries},
    runtime_db::{
        cached_scoped_evidence_reader::{CachedScopedEvidenceReader, TranscriptHistoryMode},
        context_inputs::{
            prepare_admitted_settlement_inputs, CompletionBriefInput, ContextDurableRead,
        },
        task_result_settlement::TaskResultSettlementRecord,
    },
    storage::{AppStorage, WorkQueueReadModel},
    types::{
        AgentState, BriefRecord, DeliverySummaryRecord, ExternalTriggerRecord, MessageBody,
        MessageEnvelope, TaskRecord, TranscriptEntry, TurnOwner, TurnRecord, WaitConditionRecord,
        WorkItemRecord,
    },
};

/// Acquisition-only typed reads. Implementations cannot provide a database,
/// connection factory, write operation, resource access or renderer fallback.
pub(crate) trait ContextInputs {
    fn input_budget(
        &self,
    ) -> Option<(
        crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        crate::runtime::resident_input_evidence::InputEvidenceScope,
    )> {
        None
    }
    fn reference_warning_deduper(&self) -> Option<&super::RecentTurnReferenceWarningDeduper> {
        None
    }
    fn anchor_messages(&self) -> Result<Vec<MessageEnvelope>>;
    fn message_by_id(&self, id: &str) -> Result<Option<MessageEnvelope>>;
    fn history_message_by_id(&self, id: &str) -> Result<Option<ContextHistoryMessage>> {
        self.message_by_id(id)?
            .map(ContextHistoryMessage::owned)
            .transpose()
    }
    /// Existence-only observation; resident readers need not copy the body.
    fn message_exists(&self, id: &str) -> Result<bool> {
        Ok(self.message_by_id(id)?.is_some())
    }
    /// Canonical input assignment from the captured read view; Message.turn_id is only a hint.
    fn assigned_turn_for_message(&self, id: &str) -> Result<Option<String>>;
    /// Inspect canonical assignment without retaining an owning string.
    fn inspect_assigned_turn<T>(
        &self,
        id: &str,
        inspect: impl FnOnce(Option<&str>) -> T,
    ) -> Result<T> {
        let assignment = self.assigned_turn_for_message(id)?;
        Ok(inspect(assignment.as_deref()))
    }
    fn history_message_assignments(
        &self,
        ids: BTreeSet<String>,
    ) -> Result<std::collections::BTreeMap<String, Option<String>>> {
        ids.into_iter()
            .map(|id| {
                let assignment = self.assigned_turn_for_message(&id)?;
                Ok((id, assignment))
            })
            .collect()
    }
    fn history_assignment_view<'id>(
        &self,
        ids: impl Iterator<Item = &'id str> + Clone,
    ) -> Result<ContextHistoryAssignments> {
        self.history_message_assignments(assignments::selection(ids)?)
            .map(ContextHistoryAssignments::from)
    }
    fn briefs(&self, limit: usize) -> Result<Vec<BriefRecord>>;
    fn brief_by_id(&self, id: &str) -> Result<Option<BriefRecord>>;
    fn history_briefs(&self, limit: usize) -> Result<Vec<ContextHistoryBrief>> {
        self.briefs(limit)?
            .into_iter()
            .map(ContextHistoryBrief::owned)
            .collect()
    }
    fn history_brief_by_id(&self, id: &str) -> Result<Option<ContextHistoryBrief>> {
        self.brief_by_id(id)?
            .map(ContextHistoryBrief::owned)
            .transpose()
    }
    /// Exact latest-result head and frozen optional sources from the Work domain.
    fn latest_completion_brief_for_work_item(
        &self,
        id: &str,
    ) -> Result<Option<CompletionBriefInput<'_>>>;
    fn completion_brief_source(
        &self,
        input: CompletionBriefInput<'_>,
    ) -> Result<ContextHistoryBrief> {
        ContextHistoryBrief::owned(input.into_brief()?)
    }
    fn tools(&self, limit: usize) -> Result<Vec<ToolContextProjection>>;
    fn tool_by_id(&self, id: &str) -> Result<Option<ToolContextProjection>>;
    fn history_tools(&self, limit: usize) -> Result<Vec<ContextHistoryTool>> {
        self.tools(limit)?
            .into_iter()
            .map(ContextHistoryTool::owned)
            .collect()
    }
    fn history_tool_by_id(&self, id: &str) -> Result<Option<ContextHistoryTool>> {
        self.tool_by_id(id)?
            .map(ContextHistoryTool::owned)
            .transpose()
    }
    fn turns(&self, limit: usize) -> Result<Vec<TurnRecord>>;
    fn turns_for_owner(&self, owner: &TurnOwner, limit: usize) -> Result<Vec<TurnRecord>>;
    fn history_turns(
        &self,
        owner: Option<&TurnOwner>,
        message_id: &str,
        limit: usize,
    ) -> Result<Vec<ContextHistoryTurn>> {
        let selected = match owner {
            Some(owner) => self.turns_for_owner(owner, limit.saturating_add(1))?,
            None => self.turns(limit.saturating_add(1))?,
        };
        super::history_turns_without_current_input(selected, message_id, limit)
            .into_iter()
            .map(ContextHistoryTurn::owned)
            .collect()
    }
    fn history_pre_work_item_handoff_turn(
        &self,
        current_message_id: &str,
        target_turn_index: u64,
        recent_limit: usize,
    ) -> Result<Option<ContextHistoryTurn>> {
        let selected = self.turns(recent_limit.saturating_add(1))?;
        let found = selected.into_iter().find(|turn| {
            turn.turn_index == target_turn_index
                && (turn.terminal.is_some()
                    || !turn
                        .input_message_ids
                        .iter()
                        .any(|id| id == current_message_id))
        });
        found.map(ContextHistoryTurn::owned).transpose()
    }
    fn turn_by_id(&self, id: &str) -> Result<Option<TurnRecord>>;
    fn history_turn_by_id(&self, id: &str) -> Result<Option<ContextHistoryTurn>> {
        self.turn_by_id(id)?
            .map(ContextHistoryTurn::owned)
            .transpose()
    }
    #[cfg(test)]
    fn idle_input_batch_for_turn(
        &self,
        id: &str,
    ) -> Result<Option<crate::types::IdleInputBatchRecord>> {
        Ok(self.turn_by_id(id)?.and_then(|turn| turn.idle_input_batch))
    }
    fn transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>>;
    fn transcript_for_turns(&self, ids: &[String]) -> Result<Vec<TranscriptEntry>>;
    /// History consumes only assistant rounds and tool-result references.
    /// Cold readers retain their original full-window behavior.
    fn history_transcript(&self, limit: usize) -> Result<Vec<ContextHistoryTranscript>> {
        self.transcript(limit)?
            .into_iter()
            .map(ContextHistoryTranscript::owned)
            .collect()
    }
    fn history_transcript_for_turns(
        &self,
        ids: &[String],
    ) -> Result<Vec<ContextHistoryTranscript>> {
        self.transcript_for_turns(ids)?
            .into_iter()
            .map(ContextHistoryTranscript::owned)
            .collect()
    }
    fn history_transcript_for_handoff_turn(
        &self,
        turn_id: &str,
        _recent_limit: usize,
    ) -> Result<Vec<ContextHistoryTranscript>> {
        self.history_transcript_for_turns(&[turn_id.to_owned()])
    }
    fn transcript_by_id(&self, id: &str) -> Result<Option<TranscriptEntry>>;
    fn resolved_brief_text(&self, brief: &BriefRecord) -> Result<String> {
        super::resolved_brief_text_from_owned_inputs(self, brief)
    }
    fn history_brief_text(&self, brief: &BriefRecord) -> Result<ContextHistoryBriefText> {
        self.resolved_brief_text(brief)
            .map(ContextHistoryBriefText::owned)
    }
    fn recovery_source(
        &self,
        message: &MessageEnvelope,
    ) -> Result<Option<crate::runtime::provider_recovery::ProviderRecoverySource>> {
        crate::runtime::provider_recovery::resolve_for_context_with_sources(
            message,
            || self.execution_protocol_state(&message.agent_id),
            |id| self.message_by_id(id),
            |id| self.turn_by_id(id),
            |id| self.assigned_turn_for_message(id),
        )
    }
    fn execution_protocol_state(&self, agent_id: &str) -> Result<Option<ExecutionProtocolState>>;
    fn execution_attempt_by_id(
        &self,
        agent_id: &str,
        id: &str,
    ) -> Result<Option<crate::domain::execution_protocol::ExecutionAttempt>> {
        Ok(self
            .execution_protocol_state(agent_id)?
            .and_then(|mut state| state.attempts.remove(id)))
    }
    fn current_input_projection(
        &self,
        agent_id: &str,
        message_id: &str,
    ) -> Result<Option<crate::types::IdleInputBatchItem>> {
        Ok(self.execution_protocol_state(agent_id)?.and_then(|state| {
            state
                .open_attempt()
                .filter(|attempt| attempt.source_message_id.as_deref() == Some(message_id))
                .and_then(|attempt| attempt.input_projection.clone())
        }))
    }
    fn active_waits(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>>;
    fn work_queue(&self) -> Result<WorkQueueReadModel>;
    fn work_item(&self, id: &str) -> Result<Option<WorkItemRecord>>;
    /// Existing active_for_agent ordering, unbounded so count and display share a view.
    fn active_tasks(&self, agent_id: &str) -> Result<Vec<TaskRecord>>;
    fn completion_delivery_summaries<'a>(
        &self,
        agent_id: &str,
        work_item_ids: impl Iterator<Item = &'a str>,
    ) -> Result<Vec<(String, String)>>;
    /// Selected Task settlement facts and exact Message/reply sources share one view.
    fn admitted_settlement_inputs(
        &self,
        agent_id: &str,
        activation_id: &str,
        current_message_id: &str,
        reply_limit: usize,
    ) -> Result<Vec<AdmittedSettlementInput>>;
    fn admitted_settlements(
        &self,
        agent_id: &str,
        activation_id: &str,
    ) -> Result<Vec<TaskResultSettlementRecord>>;
}

/// Compatibility adapter only. The owner-coherent path uses ContextDurableRead;
/// this legacy adapter intentionally retains its current multi-connection reads.
impl ContextInputs for AppStorage {
    fn anchor_messages(&self) -> Result<Vec<MessageEnvelope>> {
        Ok(self
            .read_latest_trusted_operator_message()?
            .into_iter()
            .collect())
    }
    fn message_by_id(&self, id: &str) -> Result<Option<MessageEnvelope>> {
        self.read_message_by_id(id)
    }
    fn assigned_turn_for_message(&self, id: &str) -> Result<Option<String>> {
        let Some(message) = self.read_message_by_id(id)? else {
            return Ok(None);
        };
        let Some(db) = self.runtime_db()? else {
            return Ok(None);
        };
        let mut connection = db.connection()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        let assigned =
            ContextDurableRead::new(&tx, &message.agent_id).assigned_turn_for_message(id)?;
        tx.commit()?;
        Ok(assigned)
    }
    fn briefs(&self, limit: usize) -> Result<Vec<BriefRecord>> {
        self.read_recent_briefs(limit)
    }
    fn brief_by_id(&self, id: &str) -> Result<Option<BriefRecord>> {
        self.read_brief_by_id(id)
    }
    fn latest_completion_brief_for_work_item(
        &self,
        id: &str,
    ) -> Result<Option<CompletionBriefInput<'_>>> {
        if let Some(agent_id) = self.current_agent_id()? {
            if let Some(db) = self.runtime_db()? {
                let mut connection = db.connection()?;
                let transaction = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
                let inputs = ContextDurableRead::new(&transaction, &agent_id);
                let completion = inputs.latest_completion_brief_for_work_item(id)?;
                transaction.commit()?;
                return Ok(completion);
            }
        }
        // Global legacy fixtures without a bound agent retain their original
        // read semantics. Loaded runtimes never enter this compatibility path.
        let brief = self
            .read_recent_briefs(usize::MAX)?
            .into_iter()
            .rev()
            .find(|brief| {
                brief.work_item_id.as_deref() == Some(id)
                    && brief.kind == crate::types::BriefKind::Result
                    && !brief.text.is_empty()
            });
        let Some(brief) = brief else { return Ok(None) };
        let content_source = match &brief.content_source {
            crate::types::BriefContentSource::TranscriptEntry { entry_id, .. } => {
                self.read_transcript_entry_by_id(entry_id)?
            }
            _ => None,
        };
        let source_message = match &content_source {
            Some(entry) if entry.kind == crate::types::TranscriptEntryKind::IncomingMessage => {
                entry
                    .related_message_id
                    .as_deref()
                    .map(|id| self.read_message_by_id(id))
                    .transpose()?
                    .flatten()
            }
            _ => None,
        };
        Ok(Some(CompletionBriefInput {
            brief: std::borrow::Cow::Owned(brief),
            content_source: content_source.map(std::borrow::Cow::Owned),
            source_message: source_message.map(std::borrow::Cow::Owned),
        }))
    }
    fn tools(&self, limit: usize) -> Result<Vec<ToolContextProjection>> {
        self.read_recent_tool_executions(limit)?
            .iter()
            .map(project_tool_record)
            .collect()
    }
    fn tool_by_id(&self, id: &str) -> Result<Option<ToolContextProjection>> {
        self.read_tool_execution_by_id(id)?
            .as_ref()
            .map(project_tool_record)
            .transpose()
    }
    fn turns(&self, limit: usize) -> Result<Vec<TurnRecord>> {
        self.read_recent_turns(limit)
    }
    fn turns_for_owner(&self, owner: &TurnOwner, limit: usize) -> Result<Vec<TurnRecord>> {
        self.read_recent_turns_for_owner(owner, limit)
    }
    fn turn_by_id(&self, id: &str) -> Result<Option<TurnRecord>> {
        self.read_turn_by_id(id)
    }
    fn transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>> {
        self.read_recent_transcript(limit)
    }
    fn transcript_for_turns(&self, ids: &[String]) -> Result<Vec<TranscriptEntry>> {
        self.read_transcript_for_turns(ids)
    }
    fn transcript_by_id(&self, id: &str) -> Result<Option<TranscriptEntry>> {
        self.read_transcript_entry_by_id(id)
    }
    fn execution_protocol_state(&self, agent_id: &str) -> Result<Option<ExecutionProtocolState>> {
        let Some(db) = self.runtime_db()? else {
            return Ok(None);
        };
        db.transitions()
            .load_execution_protocol_state_if_initialized(agent_id)
    }
    fn active_waits(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.active_wait_conditions_for_agent(agent_id)
    }
    fn work_queue(&self) -> Result<WorkQueueReadModel> {
        self.work_queue_prompt_projection()
    }
    fn work_item(&self, id: &str) -> Result<Option<WorkItemRecord>> {
        self.latest_work_item(id)
    }
    fn active_tasks(&self, agent_id: &str) -> Result<Vec<TaskRecord>> {
        self.latest_active_task_records_for_agent(agent_id, usize::MAX)
    }
    fn completion_delivery_summaries<'a>(
        &self,
        agent_id: &str,
        _work_item_ids: impl Iterator<Item = &'a str>,
    ) -> Result<Vec<(String, String)>> {
        Ok(legacy_completion_texts(
            self.read_recent_delivery_summaries(usize::MAX)?,
            agent_id,
        ))
    }
    fn admitted_settlement_inputs(
        &self,
        agent_id: &str,
        activation_id: &str,
        current_message_id: &str,
        reply_limit: usize,
    ) -> Result<Vec<AdmittedSettlementInput>> {
        prepare_admitted_settlement_inputs(
            self.admitted_settlements(agent_id, activation_id)?,
            current_message_id,
            reply_limit,
            |id| self.history_message_by_id(id),
        )
    }
    fn admitted_settlements(
        &self,
        agent_id: &str,
        activation_id: &str,
    ) -> Result<Vec<TaskResultSettlementRecord>> {
        let Some(db) = self.runtime_db()? else {
            return Ok(Vec::new());
        };
        db.task_result_settlements()
            .admitted_for_activation(agent_id, activation_id)
    }
}

// All delegated methods are inherent, same-connection reads supplied by the
// narrow runtime_db facade. No AppStorage fallback is reachable from this impl.
impl ContextInputs for ContextDurableRead<'_> {
    fn anchor_messages(&self) -> Result<Vec<MessageEnvelope>> {
        ContextDurableRead::anchor_messages(self)
    }
    fn message_by_id(&self, id: &str) -> Result<Option<MessageEnvelope>> {
        ContextDurableRead::message_by_id(self, id)
    }
    fn assigned_turn_for_message(&self, id: &str) -> Result<Option<String>> {
        ContextDurableRead::assigned_turn_for_message(self, id)
    }
    fn briefs(&self, limit: usize) -> Result<Vec<BriefRecord>> {
        ContextDurableRead::briefs(self, limit)
    }
    fn brief_by_id(&self, id: &str) -> Result<Option<BriefRecord>> {
        ContextDurableRead::brief_by_id(self, id)
    }
    fn latest_completion_brief_for_work_item(
        &self,
        id: &str,
    ) -> Result<Option<CompletionBriefInput<'_>>> {
        ContextDurableRead::latest_completion_brief_for_work_item(self, id)
    }
    fn tools(&self, limit: usize) -> Result<Vec<ToolContextProjection>> {
        ContextDurableRead::tools(self, limit)?
            .iter()
            .map(project_tool_record)
            .collect()
    }
    fn tool_by_id(&self, id: &str) -> Result<Option<ToolContextProjection>> {
        ContextDurableRead::tool_by_id(self, id)?
            .as_ref()
            .map(project_tool_record)
            .transpose()
    }
    fn turns(&self, limit: usize) -> Result<Vec<TurnRecord>> {
        ContextDurableRead::turns(self, limit)
    }
    fn turns_for_owner(&self, owner: &TurnOwner, limit: usize) -> Result<Vec<TurnRecord>> {
        ContextDurableRead::turns_for_owner(self, owner, limit)
    }
    fn turn_by_id(&self, id: &str) -> Result<Option<TurnRecord>> {
        ContextDurableRead::turn_by_id(self, id)
    }
    fn transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>> {
        ContextDurableRead::transcript(self, limit)
    }
    fn transcript_for_turns(&self, ids: &[String]) -> Result<Vec<TranscriptEntry>> {
        ContextDurableRead::transcript_for_turns(self, ids)
    }
    fn transcript_by_id(&self, id: &str) -> Result<Option<TranscriptEntry>> {
        ContextDurableRead::transcript_by_id(self, id)
    }
    fn execution_protocol_state(&self, agent_id: &str) -> Result<Option<ExecutionProtocolState>> {
        ContextDurableRead::execution_protocol_state(self, agent_id)
    }
    fn active_waits(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        ContextDurableRead::active_waits(self, agent_id)
    }
    fn work_queue(&self) -> Result<WorkQueueReadModel> {
        ContextDurableRead::work_queue(self)
    }
    fn work_item(&self, id: &str) -> Result<Option<WorkItemRecord>> {
        ContextDurableRead::work_item(self, id)
    }
    fn active_tasks(&self, agent_id: &str) -> Result<Vec<TaskRecord>> {
        ContextDurableRead::active_tasks(self, agent_id)
    }
    fn completion_delivery_summaries<'a>(
        &self,
        agent_id: &str,
        _work_item_ids: impl Iterator<Item = &'a str>,
    ) -> Result<Vec<(String, String)>> {
        Ok(legacy_completion_texts(
            ContextDurableRead::delivery_summaries(self, usize::MAX)?,
            agent_id,
        ))
    }
    fn admitted_settlement_inputs(
        &self,
        agent_id: &str,
        activation_id: &str,
        current_message_id: &str,
        reply_limit: usize,
    ) -> Result<Vec<AdmittedSettlementInput>> {
        ContextDurableRead::admitted_settlement_inputs(
            self,
            agent_id,
            activation_id,
            current_message_id,
            reply_limit,
        )?
        .into_iter()
        .map(|input| {
            Ok(AdmittedSettlementInput {
                record: input.record,
                message: input
                    .message
                    .map(ContextHistoryMessage::owned)
                    .transpose()?,
                reply: input.reply.map(ContextHistoryMessage::owned).transpose()?,
            })
        })
        .collect()
    }
    fn admitted_settlements(
        &self,
        agent_id: &str,
        activation_id: &str,
    ) -> Result<Vec<TaskResultSettlementRecord>> {
        ContextDurableRead::admitted_settlements(self, agent_id, activation_id)
    }
}

fn legacy_completion_texts(
    summaries: Vec<DeliverySummaryRecord>,
    agent_id: &str,
) -> Vec<(String, String)> {
    summaries
        .into_iter()
        .filter(|summary| summary.agent_id == agent_id && !summary.text.is_empty())
        .map(|summary| (summary.work_item_id, summary.text))
        .collect()
}

impl ContextInputs for CachedScopedEvidenceReader<'_> {
    fn input_budget(
        &self,
    ) -> Option<(
        crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        crate::runtime::resident_input_evidence::InputEvidenceScope,
    )> {
        CachedScopedEvidenceReader::input_budget(self)
    }

    fn reference_warning_deduper(&self) -> Option<&super::RecentTurnReferenceWarningDeduper> {
        CachedScopedEvidenceReader::reference_warning_deduper(self)
    }

    fn anchor_messages(&self) -> Result<Vec<MessageEnvelope>> {
        CachedScopedEvidenceReader::anchor_messages(self)
    }

    fn message_by_id(&self, id: &str) -> Result<Option<MessageEnvelope>> {
        CachedScopedEvidenceReader::message_by_id(self, id)
    }

    fn message_exists(&self, id: &str) -> Result<bool> {
        CachedScopedEvidenceReader::message_exists(self, id)
    }

    fn history_message_by_id(&self, id: &str) -> Result<Option<ContextHistoryMessage>> {
        let Some(evidence) = self.qualified_by_key(&Key::new(Family::Message, id))? else {
            return Ok(None);
        };
        ContextHistoryMessage::qualified(evidence).map(Some)
    }

    fn assigned_turn_for_message(&self, id: &str) -> Result<Option<String>> {
        CachedScopedEvidenceReader::assigned_turn_for_message(self, id)
    }

    fn history_message_assignments(
        &self,
        ids: BTreeSet<String>,
    ) -> Result<std::collections::BTreeMap<String, Option<String>>> {
        self.message_turn_assignments(&ids)
    }

    fn briefs(&self, limit: usize) -> Result<Vec<BriefRecord>> {
        CachedScopedEvidenceReader::briefs(self, limit)
    }

    fn brief_by_id(&self, id: &str) -> Result<Option<BriefRecord>> {
        CachedScopedEvidenceReader::brief_by_id(self, id)
    }

    fn history_briefs(&self, limit: usize) -> Result<Vec<ContextHistoryBrief>> {
        self.qualified_window(&InputWindowSelector::RecentBriefs, limit)?
            .into_iter()
            .map(ContextHistoryBrief::qualified)
            .collect()
    }

    fn history_brief_by_id(&self, id: &str) -> Result<Option<ContextHistoryBrief>> {
        let Some(evidence) = self.qualified_by_key(&Key::new(Family::Brief, id))? else {
            return Ok(None);
        };
        ContextHistoryBrief::qualified(evidence).map(Some)
    }

    fn latest_completion_brief_for_work_item(
        &self,
        id: &str,
    ) -> Result<Option<CompletionBriefInput<'_>>> {
        CachedScopedEvidenceReader::latest_completion_brief_for_work_item(self, id)
    }

    fn completion_brief_source(
        &self,
        input: CompletionBriefInput<'_>,
    ) -> Result<ContextHistoryBrief> {
        let source = self
            .history_brief_by_id(&input.brief.id)?
            .ok_or_else(|| anyhow::anyhow!("qualified completion Brief is absent"))?;
        ensure!(
            &*source == input.brief.as_ref(),
            "completion Brief source changed"
        );
        Ok(source)
    }

    fn tools(&self, limit: usize) -> Result<Vec<ToolContextProjection>> {
        CachedScopedEvidenceReader::tools(self, limit)
    }

    fn tool_by_id(&self, id: &str) -> Result<Option<ToolContextProjection>> {
        CachedScopedEvidenceReader::tool_by_id(self, id)
    }

    fn history_tools(&self, limit: usize) -> Result<Vec<ContextHistoryTool>> {
        self.qualified_window(&InputWindowSelector::RecentTools, limit)?
            .into_iter()
            .map(ContextHistoryTool::qualified)
            .collect()
    }

    fn history_tool_by_id(&self, id: &str) -> Result<Option<ContextHistoryTool>> {
        let Some(evidence) = self.qualified_by_key(&Key::new(Family::ToolExecution, id))? else {
            return Ok(None);
        };
        ContextHistoryTool::qualified(evidence).map(Some)
    }

    fn turns(&self, limit: usize) -> Result<Vec<TurnRecord>> {
        CachedScopedEvidenceReader::turns(self, limit)
    }

    fn turns_for_owner(&self, owner: &TurnOwner, limit: usize) -> Result<Vec<TurnRecord>> {
        CachedScopedEvidenceReader::turns_for_owner(self, owner, limit)
    }

    fn turn_by_id(&self, id: &str) -> Result<Option<TurnRecord>> {
        CachedScopedEvidenceReader::turn_by_id(self, id)
    }

    fn history_turn_by_id(&self, id: &str) -> Result<Option<ContextHistoryTurn>> {
        let Some(evidence) = self.qualified_by_id_checked(Family::Turn, id)? else {
            return Ok(None);
        };
        ContextHistoryTurn::qualified(evidence).map(Some)
    }

    fn history_turns(
        &self,
        owner: Option<&TurnOwner>,
        message_id: &str,
        limit: usize,
    ) -> Result<Vec<ContextHistoryTurn>> {
        let selector = match owner {
            Some(owner) => {
                if let TurnOwner::AgentLifecycle { agent_id } = owner {
                    self.check_agent_scope(agent_id)?;
                }
                InputWindowSelector::OwnerTurns {
                    owner: owner.clone(),
                }
            }
            None => InputWindowSelector::GlobalTurns,
        };
        let mut records = self.qualified_window(&selector, limit.saturating_add(1))?;
        records.retain(|evidence| match &evidence.record {
            PreparedInputEvidence::Turn(turn) => {
                turn.terminal.is_some() || !turn.input_message_ids.iter().any(|id| id == message_id)
            }
            _ => false,
        });
        records.drain(..records.len().saturating_sub(limit));
        records
            .into_iter()
            .map(ContextHistoryTurn::qualified)
            .collect()
    }

    fn history_pre_work_item_handoff_turn(
        &self,
        current_message_id: &str,
        target_turn_index: u64,
        recent_limit: usize,
    ) -> Result<Option<ContextHistoryTurn>> {
        let records = self.qualified_window(
            &InputWindowSelector::GlobalTurns,
            recent_limit.saturating_add(1),
        )?;
        let found = records.into_iter().find(|evidence| match &evidence.record {
            PreparedInputEvidence::Turn(turn) => {
                turn.turn_index == target_turn_index
                    && (turn.terminal.is_some()
                        || !turn
                            .input_message_ids
                            .iter()
                            .any(|id| id == current_message_id))
            }
            _ => false,
        });
        found.map(ContextHistoryTurn::qualified).transpose()
    }

    fn transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>> {
        CachedScopedEvidenceReader::transcript(self, limit)
    }

    fn transcript_for_turns(&self, ids: &[String]) -> Result<Vec<TranscriptEntry>> {
        CachedScopedEvidenceReader::transcript_for_turns(self, ids)
    }

    fn transcript_by_id(&self, id: &str) -> Result<Option<TranscriptEntry>> {
        CachedScopedEvidenceReader::transcript_by_id(self, id)
    }

    fn history_transcript(&self, limit: usize) -> Result<Vec<ContextHistoryTranscript>> {
        let records = self.qualified_window(&InputWindowSelector::RecentTranscript, limit)?;
        project_scoped_history_transcripts(records, self.transcript_history_mode())
    }

    fn history_transcript_for_turns(
        &self,
        ids: &[String],
    ) -> Result<Vec<ContextHistoryTranscript>> {
        let records = self.qualified_transcripts_for_turns(ids)?;
        project_scoped_history_transcripts(records, self.transcript_history_mode())
    }

    fn history_brief_text(&self, brief: &BriefRecord) -> Result<ContextHistoryBriefText> {
        let fallback = || {
            let evidence = self
                .qualified_by_id_checked(Family::Brief, &brief.id)?
                .ok_or_else(|| anyhow::anyhow!("scoped history Brief source missing"))?;
            ensure!(
                matches!(&evidence.record, PreparedInputEvidence::Brief(record) if record == brief),
                "scoped history Brief source changed"
            );
            ContextHistoryBriefText::qualified(evidence)
        };
        if let crate::types::BriefContentSource::TranscriptEntry { entry_id, .. } =
            &brief.content_source
        {
            if let Some(evidence) = self.qualified_by_id_checked(Family::Transcript, entry_id)? {
                let PreparedInputEvidence::Transcript(entry) = &evidence.record else {
                    anyhow::bail!("scoped evidence family mismatch");
                };
                let message = if entry.kind == crate::types::TranscriptEntryKind::IncomingMessage {
                    match entry.related_message_id.as_deref() {
                        Some(id) => self.qualified_by_id_checked(Family::Message, id)?,
                        None => None,
                    }
                } else {
                    None
                };
                if let Some(ref msg_ev) = message {
                    ensure!(
                        matches!(msg_ev.record, PreparedInputEvidence::Message(_)),
                        "scoped evidence family mismatch"
                    );
                }
                let source = message.unwrap_or(evidence);
                if brief_text::borrowed_text(&source.record).is_some() {
                    return ContextHistoryBriefText::qualified(source);
                }
                let uses_fallback = match &source.record {
                    PreparedInputEvidence::Message(message) => matches!(
                        &message.body,
                        MessageBody::Text { .. } | MessageBody::Brief { .. }
                    ),
                    PreparedInputEvidence::Transcript(entry) => {
                        crate::object_resolver::transcript_text_projection(entry).is_none()
                    }
                    _ => anyhow::bail!("scoped evidence family mismatch"),
                };
                if !uses_fallback {
                    return self
                        .resolved_brief_text(brief)
                        .map(ContextHistoryBriefText::owned);
                }
            }
        }
        fallback()
    }

    fn recovery_source(
        &self,
        message: &MessageEnvelope,
    ) -> Result<Option<crate::runtime::provider_recovery::ProviderRecoverySource>> {
        CachedScopedEvidenceReader::recovery_source(self, message)
    }

    fn execution_protocol_state(&self, agent_id: &str) -> Result<Option<ExecutionProtocolState>> {
        CachedScopedEvidenceReader::execution_protocol_state(self, agent_id)
    }

    fn execution_attempt_by_id(
        &self,
        agent_id: &str,
        id: &str,
    ) -> Result<Option<crate::domain::execution_protocol::ExecutionAttempt>> {
        CachedScopedEvidenceReader::execution_attempt_by_id(self, agent_id, id)
    }

    fn current_input_projection(
        &self,
        agent_id: &str,
        message_id: &str,
    ) -> Result<Option<crate::types::IdleInputBatchItem>> {
        CachedScopedEvidenceReader::current_input_projection(self, agent_id, message_id)
    }

    fn active_waits(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        if let Some(waits) = self.active_waits_from_work(agent_id)? {
            return Ok(waits);
        }
        self.active_waits_fallback(agent_id)
    }

    fn work_queue(&self) -> Result<WorkQueueReadModel> {
        self.work_queue_model()
    }

    fn work_item(&self, id: &str) -> Result<Option<WorkItemRecord>> {
        self.work_item_by_id(id)
    }

    fn active_tasks(&self, agent_id: &str) -> Result<Vec<TaskRecord>> {
        CachedScopedEvidenceReader::active_tasks(self, agent_id)
    }

    fn completion_delivery_summaries<'a>(
        &self,
        agent_id: &str,
        work_item_ids: impl Iterator<Item = &'a str>,
    ) -> Result<Vec<(String, String)>> {
        CachedScopedEvidenceReader::completion_delivery_summaries(self, agent_id, work_item_ids)
    }

    fn admitted_settlement_inputs(
        &self,
        agent_id: &str,
        activation_id: &str,
        current_message_id: &str,
        reply_limit: usize,
    ) -> Result<Vec<AdmittedSettlementInput>> {
        self.prepare_admitted_settlement_rows(
            agent_id,
            activation_id,
            current_message_id,
            reply_limit,
            |id| self.history_message_by_id(id),
        )
    }

    fn admitted_settlements(
        &self,
        agent_id: &str,
        activation_id: &str,
    ) -> Result<Vec<TaskResultSettlementRecord>> {
        CachedScopedEvidenceReader::admitted_settlements(self, agent_id, activation_id)
    }
}

fn project_scoped_history_transcripts(
    records: Vec<std::sync::Arc<QualifiedInputEvidence>>,
    mode: TranscriptHistoryMode,
) -> Result<Vec<ContextHistoryTranscript>> {
    let mut entries = Vec::with_capacity(records.len());
    for evidence in records {
        let PreparedInputEvidence::Transcript(entry) = &evidence.record else {
            anyhow::bail!("scoped evidence family mismatch");
        };
        if mode == TranscriptHistoryMode::FullColdWindow
            || matches!(
                entry.kind,
                crate::types::TranscriptEntryKind::AssistantRound
                    | crate::types::TranscriptEntryKind::ToolResults
            )
        {
            entries.push(ContextHistoryTranscript::qualified(evidence)?);
        }
    }
    Ok(entries)
}

/// Input/evidence and Work reads use selected resident allocations.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct ResidentContextInputs<'a> {
    captured: &'a CapturedInputEvidence,
    work: &'a CapturedWork,
    completion_deliveries: Option<&'a WorkCompletionDeliveries>,
    tasks: Option<&'a crate::runtime::resident_task::CapturedTasks>,
    reference_warning_deduper: Option<&'a super::RecentTurnReferenceWarningDeduper>,
    state: &'a AgentState,
    triggers: &'a [ExternalTriggerRecord],
}
#[cfg_attr(not(test), allow(dead_code))]
impl<'a> ResidentContextInputs<'a> {
    pub(crate) fn new(
        captured: &'a CapturedInputEvidence,
        work: &'a CapturedWork,
        state: &'a AgentState,
        triggers: &'a [ExternalTriggerRecord],
    ) -> Result<Self> {
        ensure!(
            captured.scope.identity_incarnation > 0
                && work.scope == captured.scope
                && state.id == captured.scope.agent_id
                && triggers
                    .iter()
                    .all(|trigger| trigger.target_agent_id == state.id),
            "resident context input scope mismatch"
        );
        Ok(Self {
            captured,
            work,
            completion_deliveries: None,
            tasks: None,
            reference_warning_deduper: None,
            state,
            triggers,
        })
    }
    pub(crate) fn with_completion_deliveries(
        mut self,
        deliveries: Option<&'a WorkCompletionDeliveries>,
    ) -> Self {
        self.completion_deliveries = deliveries;
        self
    }

    pub(crate) fn with_tasks(
        mut self,
        tasks: &'a crate::runtime::resident_task::CapturedTasks,
    ) -> Result<Self> {
        ensure!(
            tasks.scope == self.captured.scope,
            "resident Task context scope mismatch"
        );
        self.tasks = Some(tasks);
        Ok(self)
    }

    pub(crate) fn with_reference_warning_deduper(
        mut self,
        deduper: &'a super::RecentTurnReferenceWarningDeduper,
    ) -> Self {
        self.reference_warning_deduper = Some(deduper);
        self
    }
    fn check_scope(&self, agent_id: &str) -> Result<()> {
        ensure!(
            agent_id == self.captured.scope.agent_id,
            "resident context input scope mismatch"
        );
        Ok(())
    }
    fn qualified_by_id(
        &self,
        family: Family,
        id: &str,
    ) -> Result<Option<&std::sync::Arc<QualifiedInputEvidence>>> {
        self.captured
            .lookup_borrowed(family, id)?
            .map(|evidence| {
                ensure!(
                    evidence.locator.scope == self.captured.scope,
                    "resident evidence scope mismatch"
                );
                Ok(evidence)
            })
            .transpose()
    }
    fn record_by_id(&self, family: Family, id: &str) -> Result<Option<&PreparedInputEvidence>> {
        Ok(self
            .qualified_by_id(family, id)?
            .map(|evidence| &evidence.record))
    }
    fn by_id<T>(
        &self,
        family: Family,
        id: &str,
        project: impl FnOnce(&PreparedInputEvidence) -> Option<T>,
    ) -> Result<Option<T>> {
        self.record_by_id(family, id)?
            .map(|record| {
                project(record).ok_or_else(|| anyhow::anyhow!("resident evidence family mismatch"))
            })
            .transpose()
    }
    fn records<T>(
        &self,
        records: Vec<std::sync::Arc<QualifiedInputEvidence>>,
        project: impl Fn(&PreparedInputEvidence) -> Option<T>,
    ) -> Result<Vec<T>> {
        records
            .into_iter()
            .map(|evidence| {
                ensure!(
                    evidence.locator.scope == self.captured.scope,
                    "resident evidence scope mismatch"
                );
                project(&evidence.record)
                    .ok_or_else(|| anyhow::anyhow!("resident evidence family mismatch"))
            })
            .collect()
    }
    fn history_records(
        &self,
        records: Vec<std::sync::Arc<QualifiedInputEvidence>>,
    ) -> Result<Vec<ContextHistoryTranscript>> {
        let mut entries = Vec::new();
        for evidence in records {
            ensure!(
                evidence.locator.scope == self.captured.scope,
                "resident evidence scope mismatch"
            );
            let PreparedInputEvidence::Transcript(entry) = &evidence.record else {
                anyhow::bail!("resident evidence family mismatch");
            };
            if matches!(
                entry.kind,
                crate::types::TranscriptEntryKind::AssistantRound
                    | crate::types::TranscriptEntryKind::ToolResults
            ) {
                entries.push(ContextHistoryTranscript::qualified(evidence)?);
            }
        }
        Ok(entries)
    }
}
impl ContextInputs for ResidentContextInputs<'_> {
    fn input_budget(
        &self,
    ) -> Option<(
        crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        crate::runtime::resident_input_evidence::InputEvidenceScope,
    )> {
        self.captured
            .budget
            .clone()
            .map(|budget| (budget, self.captured.scope.clone()))
    }
    fn reference_warning_deduper(&self) -> Option<&super::RecentTurnReferenceWarningDeduper> {
        self.reference_warning_deduper
    }
    fn anchor_messages(&self) -> Result<Vec<MessageEnvelope>> {
        self.records(
            self.captured
                .window(&InputWindowSelector::TrustedOperator, 1)?,
            |record| match record {
                PreparedInputEvidence::Message(value) => Some(value.clone()),
                _ => None,
            },
        )
    }
    fn message_by_id(&self, id: &str) -> Result<Option<MessageEnvelope>> {
        self.by_id(Family::Message, id, |record| match record {
            PreparedInputEvidence::Message(value) => Some(value.clone()),
            _ => None,
        })
    }
    fn message_exists(&self, id: &str) -> Result<bool> {
        match self.record_by_id(Family::Message, id)? {
            Some(PreparedInputEvidence::Message(_)) => Ok(true),
            Some(_) => anyhow::bail!("resident evidence family mismatch"),
            None => Ok(false),
        }
    }
    fn history_message_by_id(&self, id: &str) -> Result<Option<ContextHistoryMessage>> {
        let Some(evidence) = self.captured.lookup_borrowed(Family::Message, id)? else {
            return Ok(None);
        };
        ensure!(
            evidence.locator.scope == self.captured.scope,
            "resident history Message scope mismatch"
        );
        ContextHistoryMessage::qualified(evidence.clone()).map(Some)
    }
    fn history_turn_by_id(&self, id: &str) -> Result<Option<ContextHistoryTurn>> {
        let Some(evidence) = self.qualified_by_id(Family::Turn, id)? else {
            return Ok(None);
        };
        ContextHistoryTurn::qualified(evidence.clone()).map(Some)
    }
    fn execution_attempt_by_id(
        &self,
        agent_id: &str,
        id: &str,
    ) -> Result<Option<crate::domain::execution_protocol::ExecutionAttempt>> {
        self.check_scope(agent_id)?;
        self.by_id(Family::Attempt, id, |record| match record {
            PreparedInputEvidence::Attempt(attempt) => Some(attempt.clone()),
            _ => None,
        })
    }
    fn recovery_source(
        &self,
        message: &MessageEnvelope,
    ) -> Result<Option<crate::runtime::provider_recovery::ProviderRecoverySource>> {
        self.check_scope(&message.agent_id)?;
        crate::runtime::provider_recovery::resolve_for_context_from_captured(self.captured, message)
    }
    fn current_input_projection(
        &self,
        agent_id: &str,
        message_id: &str,
    ) -> Result<Option<crate::types::IdleInputBatchItem>> {
        self.check_scope(agent_id)?;
        for evidence in &self.captured.records {
            let PreparedInputEvidence::Attempt(attempt) = &evidence.record else {
                continue;
            };
            if attempt.state == crate::domain::execution_protocol::ExecutionAttemptState::Open
                && attempt.source_message_id.as_deref() == Some(message_id)
            {
                return Ok(attempt.input_projection.clone());
            }
        }
        Ok(None)
    }
    fn assigned_turn_for_message(&self, id: &str) -> Result<Option<String>> {
        let Some(assignment) = assignments::borrowed(self, id)? else {
            return Ok(None);
        };
        Ok(assignment.clone())
    }
    fn inspect_assigned_turn<T>(
        &self,
        id: &str,
        inspect: impl FnOnce(Option<&str>) -> T,
    ) -> Result<T> {
        let assignment = assignments::borrowed(self, id)?;
        Ok(inspect(assignment.and_then(|value| value.as_deref())))
    }
    fn history_message_assignments(
        &self,
        ids: BTreeSet<String>,
    ) -> Result<std::collections::BTreeMap<String, Option<String>>> {
        assignments::capture(self, ids)
    }
    fn history_assignment_view<'id>(
        &self,
        ids: impl Iterator<Item = &'id str> + Clone,
    ) -> Result<ContextHistoryAssignments> {
        assignments::capture_view(self, ids)
    }
    fn briefs(&self, limit: usize) -> Result<Vec<BriefRecord>> {
        self.records(
            self.captured
                .window(&InputWindowSelector::RecentBriefs, limit)?,
            |record| match record {
                PreparedInputEvidence::Brief(value) => Some(value.clone()),
                _ => None,
            },
        )
    }
    fn brief_by_id(&self, id: &str) -> Result<Option<BriefRecord>> {
        self.by_id(Family::Brief, id, |record| match record {
            PreparedInputEvidence::Brief(value) => Some(value.clone()),
            _ => None,
        })
    }
    fn history_briefs(&self, limit: usize) -> Result<Vec<ContextHistoryBrief>> {
        let records = self
            .captured
            .window(&InputWindowSelector::RecentBriefs, limit)?;
        records
            .into_iter()
            .map(|evidence| {
                ensure!(
                    evidence.locator.scope == self.captured.scope,
                    "resident history Brief scope mismatch"
                );
                ContextHistoryBrief::qualified(evidence)
            })
            .collect()
    }
    fn history_brief_by_id(&self, id: &str) -> Result<Option<ContextHistoryBrief>> {
        let Some(evidence) = self.captured.lookup_borrowed(Family::Brief, id)? else {
            return Ok(None);
        };
        ensure!(
            evidence.locator.scope == self.captured.scope,
            "resident history Brief scope mismatch"
        );
        ContextHistoryBrief::qualified(evidence.clone()).map(Some)
    }
    fn latest_completion_brief_for_work_item(
        &self,
        id: &str,
    ) -> Result<Option<CompletionBriefInput<'_>>> {
        work::completion_input(self.work, self.captured, id)
    }
    fn completion_brief_source(
        &self,
        input: CompletionBriefInput<'_>,
    ) -> Result<ContextHistoryBrief> {
        let source = self
            .history_brief_by_id(&input.brief.id)?
            .ok_or_else(|| anyhow::anyhow!("qualified completion Brief is absent"))?;
        ensure!(
            &*source == input.brief.as_ref(),
            "completion Brief source changed"
        );
        Ok(source)
    }
    fn tools(&self, limit: usize) -> Result<Vec<ToolContextProjection>> {
        self.records(
            self.captured
                .window(&InputWindowSelector::RecentTools, limit)?,
            |record| match record {
                PreparedInputEvidence::ToolExecution(value) => Some(value.clone()),
                _ => None,
            },
        )
    }
    fn tool_by_id(&self, id: &str) -> Result<Option<ToolContextProjection>> {
        self.by_id(Family::ToolExecution, id, |record| match record {
            PreparedInputEvidence::ToolExecution(value) => Some(value.clone()),
            _ => None,
        })
    }
    fn history_tools(&self, limit: usize) -> Result<Vec<ContextHistoryTool>> {
        let records = self
            .captured
            .window(&InputWindowSelector::RecentTools, limit)?;
        records
            .into_iter()
            .map(|evidence| {
                ensure!(
                    evidence.locator.scope == self.captured.scope,
                    "resident history ToolExecution scope mismatch"
                );
                ContextHistoryTool::qualified(evidence)
            })
            .collect()
    }
    fn history_tool_by_id(&self, id: &str) -> Result<Option<ContextHistoryTool>> {
        let Some(evidence) = self.qualified_by_id(Family::ToolExecution, id)? else {
            return Ok(None);
        };
        ContextHistoryTool::qualified(evidence.clone()).map(Some)
    }
    fn turns(&self, limit: usize) -> Result<Vec<TurnRecord>> {
        self.records(
            self.captured
                .window(&InputWindowSelector::GlobalTurns, limit)?,
            |record| match record {
                PreparedInputEvidence::Turn(value) => Some(value.clone()),
                _ => None,
            },
        )
    }
    fn turns_for_owner(&self, owner: &TurnOwner, limit: usize) -> Result<Vec<TurnRecord>> {
        if let TurnOwner::AgentLifecycle { agent_id } = owner {
            self.check_scope(agent_id)?
        }
        self.records(
            self.captured.window(
                &InputWindowSelector::OwnerTurns {
                    owner: owner.clone(),
                },
                limit,
            )?,
            |record| match record {
                PreparedInputEvidence::Turn(value) => Some(value.clone()),
                _ => None,
            },
        )
    }
    fn turn_by_id(&self, id: &str) -> Result<Option<TurnRecord>> {
        self.by_id(Family::Turn, id, |record| match record {
            PreparedInputEvidence::Turn(value) => Some(value.clone()),
            _ => None,
        })
    }
    #[cfg(test)]
    fn idle_input_batch_for_turn(
        &self,
        id: &str,
    ) -> Result<Option<crate::types::IdleInputBatchRecord>> {
        let Some(record) = self.record_by_id(Family::Turn, id)? else {
            return Ok(None);
        };
        let PreparedInputEvidence::Turn(turn) = record else {
            anyhow::bail!("resident evidence family mismatch")
        };
        Ok(turn.idle_input_batch.clone())
    }
    fn history_turns(
        &self,
        owner: Option<&TurnOwner>,
        message_id: &str,
        limit: usize,
    ) -> Result<Vec<ContextHistoryTurn>> {
        let selector = match owner {
            Some(owner) => {
                if let TurnOwner::AgentLifecycle { agent_id } = owner {
                    self.check_scope(agent_id)?;
                }
                InputWindowSelector::OwnerTurns {
                    owner: owner.clone(),
                }
            }
            None => InputWindowSelector::GlobalTurns,
        };
        let mut records = self.captured.window(&selector, limit.saturating_add(1))?;
        for evidence in &records {
            ensure!(
                evidence.locator.scope == self.captured.scope
                    && matches!(evidence.record, PreparedInputEvidence::Turn(_)),
                "resident history Turn scope/family mismatch"
            );
        }
        records.retain(|evidence| match &evidence.record {
            PreparedInputEvidence::Turn(turn) => {
                turn.terminal.is_some() || !turn.input_message_ids.iter().any(|id| id == message_id)
            }
            _ => unreachable!(),
        });
        records.drain(..records.len().saturating_sub(limit));
        records
            .into_iter()
            .map(ContextHistoryTurn::qualified)
            .collect()
    }
    fn history_pre_work_item_handoff_turn(
        &self,
        current_message_id: &str,
        target_turn_index: u64,
        recent_limit: usize,
    ) -> Result<Option<ContextHistoryTurn>> {
        let records = self.captured.window(
            &InputWindowSelector::GlobalTurns,
            recent_limit.saturating_add(1),
        )?;
        for evidence in &records {
            ensure!(
                evidence.locator.scope == self.captured.scope
                    && matches!(evidence.record, PreparedInputEvidence::Turn(_)),
                "resident history Turn scope/family mismatch"
            );
        }
        let found = records.into_iter().find(|evidence| match &evidence.record {
            PreparedInputEvidence::Turn(turn) => {
                turn.turn_index == target_turn_index
                    && (turn.terminal.is_some()
                        || !turn
                            .input_message_ids
                            .iter()
                            .any(|id| id == current_message_id))
            }
            _ => unreachable!(),
        });
        found.map(ContextHistoryTurn::qualified).transpose()
    }
    fn transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>> {
        self.records(
            self.captured
                .window(&InputWindowSelector::RecentTranscript, limit)?,
            |record| match record {
                PreparedInputEvidence::Transcript(value) => Some(value.clone()),
                _ => None,
            },
        )
    }
    fn transcript_for_turns(&self, ids: &[String]) -> Result<Vec<TranscriptEntry>> {
        self.records(
            self.captured.transcripts_for_turns(ids)?,
            |record| match record {
                PreparedInputEvidence::Transcript(value) => Some(value.clone()),
                _ => None,
            },
        )
    }
    fn transcript_by_id(&self, id: &str) -> Result<Option<TranscriptEntry>> {
        self.by_id(Family::Transcript, id, |record| match record {
            PreparedInputEvidence::Transcript(value) => Some(value.clone()),
            _ => None,
        })
    }
    fn history_transcript(&self, limit: usize) -> Result<Vec<ContextHistoryTranscript>> {
        self.history_records(
            self.captured
                .window(&InputWindowSelector::RecentTranscript, limit)?,
        )
    }
    fn history_transcript_for_turns(
        &self,
        ids: &[String],
    ) -> Result<Vec<ContextHistoryTranscript>> {
        self.history_records(self.captured.transcripts_for_turns(ids)?)
    }
    fn history_transcript_for_handoff_turn(
        &self,
        turn_id: &str,
        recent_limit: usize,
    ) -> Result<Vec<ContextHistoryTranscript>> {
        if self.captured.turn_transcript_keys.contains_key(turn_id) {
            return self.history_transcript_for_turns(&[turn_id.to_owned()]);
        }
        Ok(self
            .history_transcript(recent_limit)?
            .into_iter()
            .filter(|entry| {
                entry
                    .data
                    .get("turn_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(turn_id)
            })
            .collect())
    }
    fn history_brief_text(&self, brief: &BriefRecord) -> Result<ContextHistoryBriefText> {
        let fallback = || {
            let evidence = self
                .qualified_by_id(Family::Brief, &brief.id)?
                .ok_or_else(|| anyhow::anyhow!("resident history Brief source missing"))?;
            ensure!(
                matches!(&evidence.record, PreparedInputEvidence::Brief(record) if record == brief),
                "resident history Brief source changed"
            );
            ContextHistoryBriefText::qualified(evidence.clone())
        };
        if let crate::types::BriefContentSource::TranscriptEntry { entry_id, .. } =
            &brief.content_source
        {
            if let Some(evidence) = self.qualified_by_id(Family::Transcript, entry_id)? {
                let PreparedInputEvidence::Transcript(entry) = &evidence.record else {
                    anyhow::bail!("resident evidence family mismatch");
                };
                let message = if entry.kind == crate::types::TranscriptEntryKind::IncomingMessage {
                    match entry.related_message_id.as_deref() {
                        Some(id) => self.qualified_by_id(Family::Message, id)?,
                        None => None,
                    }
                } else {
                    None
                };
                if let Some(message) = message {
                    ensure!(
                        matches!(message.record, PreparedInputEvidence::Message(_)),
                        "resident evidence family mismatch"
                    );
                }
                let source = message.unwrap_or(evidence);
                if brief_text::borrowed_text(&source.record).is_some() {
                    return ContextHistoryBriefText::qualified(source.clone());
                }
                let uses_fallback = match &source.record {
                    PreparedInputEvidence::Message(message) => matches!(
                        &message.body,
                        MessageBody::Text { .. } | MessageBody::Brief { .. }
                    ),
                    PreparedInputEvidence::Transcript(entry) => {
                        crate::object_resolver::transcript_text_projection(entry).is_none()
                    }
                    _ => anyhow::bail!("resident evidence family mismatch"),
                };
                if !uses_fallback {
                    return self
                        .resolved_brief_text(brief)
                        .map(ContextHistoryBriefText::owned);
                }
            }
        }
        fallback()
    }
    fn resolved_brief_text(&self, brief: &BriefRecord) -> Result<String> {
        let entry = match &brief.content_source {
            crate::types::BriefContentSource::TranscriptEntry { entry_id, .. } => {
                match self.record_by_id(Family::Transcript, entry_id)? {
                    Some(PreparedInputEvidence::Transcript(entry)) => Some(entry),
                    Some(_) => anyhow::bail!("resident evidence family mismatch"),
                    None => None,
                }
            }
            _ => None,
        };
        let message = match entry {
            Some(entry) if entry.kind == crate::types::TranscriptEntryKind::IncomingMessage => {
                match entry.related_message_id.as_deref() {
                    Some(id) => match self.record_by_id(Family::Message, id)? {
                        Some(PreparedInputEvidence::Message(message)) => Some(message),
                        Some(_) => anyhow::bail!("resident evidence family mismatch"),
                        None => None,
                    },
                    None => None,
                }
            }
            _ => None,
        };
        super::resolved_brief_text_from_values(brief, entry, message)
    }
    fn execution_protocol_state(&self, agent_id: &str) -> Result<Option<ExecutionProtocolState>> {
        self.check_scope(agent_id)?;
        Ok(Some(self.captured.protocol_state()?))
    }
    fn active_waits(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.check_scope(agent_id)?;
        work::active_waits(self.work)
    }
    fn work_queue(&self) -> Result<WorkQueueReadModel> {
        self.work.work_queue(self.state, self.triggers.to_vec())
    }
    fn work_item(&self, id: &str) -> Result<Option<WorkItemRecord>> {
        work::work_item(self.work, id)
    }
    fn active_tasks(&self, agent_id: &str) -> Result<Vec<TaskRecord>> {
        self.resident_active_tasks(agent_id)
    }
    fn completion_delivery_summaries<'a>(
        &self,
        agent_id: &str,
        work_item_ids: impl Iterator<Item = &'a str>,
    ) -> Result<Vec<(String, String)>> {
        self.check_scope(agent_id)?;
        let mut selected = Vec::new();
        for id in work_item_ids {
            let text = self
                .completion_deliveries
                .and_then(|deliveries| deliveries.summaries.get(id))
                .ok_or_else(|| anyhow::anyhow!("completion delivery was not prepared"))?;
            if let Some(text) = text {
                selected.push((id.to_owned(), text.clone()));
            }
        }
        Ok(selected)
    }
    fn admitted_settlements(
        &self,
        agent_id: &str,
        activation_id: &str,
    ) -> Result<Vec<TaskResultSettlementRecord>> {
        self.resident_admitted_settlements(agent_id, activation_id)
    }
    fn admitted_settlement_inputs(
        &self,
        agent_id: &str,
        activation_id: &str,
        current_message_id: &str,
        reply_limit: usize,
    ) -> Result<Vec<AdmittedSettlementInput>> {
        self.resident_admitted_settlement_inputs(
            agent_id,
            activation_id,
            current_message_id,
            reply_limit,
        )
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod resident_tests;
