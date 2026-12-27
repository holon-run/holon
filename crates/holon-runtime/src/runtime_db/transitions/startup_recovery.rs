use super::*;
use crate::runtime_db as db;

mod resolved_wait;

#[derive(Debug, Default)]
struct OrphanedQueueRecovery {
    recovered_agents: Vec<String>,
    changed: usize,
    interrupted_messages: BTreeSet<(String, String)>,
    writes: Vec<QueueEntryRecord>,
}

impl RuntimeDb {
    #[cfg(test)]
    pub(crate) fn recover_interrupted_runtime_state_at_startup(
        &self,
    ) -> Result<StartupRuntimeRecoveryReport> {
        self.recover_interrupted_runtime_state_at_startup_with_fault(None)
    }

    /// Read-only reservation inventory; the original recovery transaction
    /// validates every exact identity/seed again under the startup capability.
    pub(crate) fn startup_input_recovery_scopes(
        &self,
        agents: &[String],
    ) -> Result<Vec<StartupInputRecoveryScope>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        let mut scopes = Vec::new();
        for agent in agents.iter().collect::<BTreeSet<_>>() {
            let payload: Option<String> = tx
                .query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
                    [agent],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(payload) = payload {
                let identity: crate::types::AgentIdentityRecord = serde_json::from_str(&payload)?;
                anyhow::ensure!(
                    identity.agent_id == *agent && identity.incarnation > 0,
                    "startup identity projection mismatch"
                );
                if identity.status == crate::types::AgentRegistryStatus::Active {
                    scopes.push(StartupInputRecoveryScope::Current(InputEvidenceScope {
                        agent_id: agent.clone(),
                        identity_incarnation: identity.incarnation,
                    }));
                } else {
                    scopes.push(StartupInputRecoveryScope::Retired {
                        agent_id: agent.clone(),
                        identity_incarnation: identity.incarnation,
                        status: identity.status,
                    });
                }
            } else {
                anyhow::bail!(
                    "startup recovery scope requires a canonical agent identity for {agent}"
                );
            }
        }
        tx.commit()?;
        Ok(scopes)
    }

    /// Append a historical observation without granting live Current authority.
    pub(crate) fn append_offline_observation_event(
        &self,
        agent_id: &str,
        event: &AuditEvent,
    ) -> Result<()> {
        self.transaction(|tx| {
            db::evidence::append_audit_event_tx(tx, Some(agent_id), event)?;
            Ok(())
        })
    }

    #[cfg(test)]
    pub(crate) fn recover_interrupted_runtime_state_at_startup_in_scopes(
        &self,
        scopes: &[StartupInputRecoveryScope],
        admission: &db::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<'_>,
    ) -> Result<StartupInputRecoveryCommit> {
        admission.validate_database(self)?;
        self.recover_interrupted_runtime_state_at_startup_inner(None, Some(scopes), None, None)
    }

    pub(crate) fn recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes(
        &self,
        scopes: &[StartupInputRecoveryScope],
        admission: &db::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<'_>,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        accounting: Option<&[InputEvidenceScope]>,
    ) -> Result<StartupInputRecoveryCommit> {
        admission.validate_database(self)?;
        self.recover_interrupted_runtime_state_at_startup_inner(
            None,
            Some(scopes),
            Some((admission, ledger, accounting)),
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes_at(
        &self,
        scopes: &[StartupInputRecoveryScope],
        admission: &db::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<'_>,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        accounting: Option<&[InputEvidenceScope]>,
        recovered_at: chrono::DateTime<Utc>,
    ) -> Result<StartupInputRecoveryCommit> {
        admission.validate_database(self)?;
        self.recover_interrupted_runtime_state_at_startup_inner(
            None,
            Some(scopes),
            Some((admission, ledger, accounting)),
            Some(recovered_at),
        )
    }

    #[cfg(test)]
    pub(crate) fn recover_interrupted_runtime_state_at_startup_with_fault(
        &self,
        fault: Option<TransitionFaultPoint>,
    ) -> Result<StartupRuntimeRecoveryReport> {
        Ok(self
            .recover_interrupted_runtime_state_at_startup_inner(fault, None, None, None)?
            .report)
    }

    pub(super) fn recover_interrupted_runtime_state_at_startup_inner(
        &self,
        fault: Option<TransitionFaultPoint>,
        input_scopes: Option<&[StartupInputRecoveryScope]>,
        task_metadata: Option<(
            &db::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<'_>,
            &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
            Option<&[InputEvidenceScope]>,
        )>,
        recovered_at: Option<chrono::DateTime<Utc>>,
    ) -> Result<StartupInputRecoveryCommit> {
        let commit = self.transaction_with_context(
            db::RuntimeDbWriteContext::sync(STARTUP_RUNTIME_RECOVERY_OPERATION, "runtime_state"),
            |tx| {
            let started = std::time::Instant::now();
            let mut input_facts=BTreeMap::<String,Vec<db::input_evidence_snapshot::CanonicalInputEvidence>>::new();
            let mut input_deltas = Vec::new();
            let mut input_commands=BTreeMap::<String,Vec<crate::domain::execution_protocol::ExecutionProtocolCommand>>::new();
            let mut current_members=BTreeMap::<String,BTreeSet<crate::runtime::resident_input_evidence::InputEvidenceKey>>::new();
            let mut deleting_proofs=BTreeMap::<String,db::input_evidence_snapshot::ExistingAdmissionInputProof>::new();
            // Every sweep uses the validated inventory before decoding or
            // mutating candidates. NULL is test-only; [] matches no agents.
            let mut recovery_agent_ids_json = None;
            if let Some(scopes)=input_scopes {
                let mut agents=BTreeSet::new();
                for authority in scopes {
                    let agent=authority.agent_id();
                    anyhow::ensure!(agents.insert(agent.to_owned()),"duplicate startup input scope");
                    match authority {
                        StartupInputRecoveryScope::Current(scope)=>{
                            db::input_evidence_writes::validate_input_evidence_scope_tx(tx,scope,agent)?;
                            let mut members=BTreeSet::new();
                            for key in startup_input_recovery_targets_tx(tx,agent,Some(scope),false)? {
                                if db::input_evidence_snapshot::existing_input_evidence_member_tx(tx,scope,&key)? {members.insert(key);}
                            }
                            current_members.insert(agent.into(),members);
                        }
                        StartupInputRecoveryScope::Retired{identity_incarnation,status,..}=>{
                            anyhow::ensure!(*identity_incarnation>0 && *status!=crate::types::AgentRegistryStatus::Active,"invalid retired startup scope");
                            let payload:String=tx.query_row("SELECT payload_json FROM agent_identities WHERE agent_id=?1",[agent],|r|r.get(0))?;
                            let actual:crate::types::AgentIdentityRecord=serde_json::from_str(&payload)?;
                            anyhow::ensure!(actual.agent_id==agent && actual.incarnation==*identity_incarnation && actual.status==*status,"retired startup identity changed");
                            if *status == crate::types::AgentRegistryStatus::Deleting {
                                let scope=InputEvidenceScope{agent_id:agent.into(),identity_incarnation:*identity_incarnation};
                                let members=startup_input_recovery_targets_tx(tx,agent,Some(&scope),true)?.into_iter().collect::<BTreeSet<_>>();
                                let proof=db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(tx,&scope,members.clone(),BTreeSet::new())?;
                                current_members.insert(agent.into(),members);
                                deleting_proofs.insert(agent.into(),proof);
                            }
                        }
                    }
                }
                recovery_agent_ids_json = Some(serde_json::to_string(&agents)?);
            }
            let recovery_agent_ids_json = recovery_agent_ids_json.as_deref();
            let current_ledger = task_metadata.map(|(_, ledger, _)| ledger);
            let mut task_metadata = task_metadata.map(|(capability, ledger, accounting)|
                db::task_snapshot::prepare_exclusive_startup_task_metadata_tx(tx, capability,
                    input_scopes.context("startup Task metadata requires original scopes")?, ledger, accounting)
            ).transpose()?;
            // Retain original Queue address authority before any startup CAS.
            // The post-write readback alone must never qualify a raw body.
            let mut current_preparations = Vec::new();
            if let Some(ledger) = current_ledger {
                for authority in input_scopes.context("startup Current scopes missing")? {
                    let StartupInputRecoveryScope::Current(scope) = authority else { continue };
                    let original = db::current_read_writes::OriginalCurrentWrites::prepare(
                        tx, scope, ledger, |visit| {
                            let mut statement = tx.prepare(
                                "SELECT message_id FROM queue_entries WHERE agent_id=?1 AND status IN ('queued','dequeued','interrupted') ORDER BY message_id",
                            )?;
                            let mut rows = statement.query([&scope.agent_id])?;
                            while let Some(row) = rows.next()? {
                                visit(db::current_read_writes::CurrentFamily::Queue, row.get_ref(0)?.as_str()?)?;
                            }
                            // Reserve possible new addresses before mutating any claims.
                            let mut turns = tx.prepare(
                                "SELECT turn_id FROM turn_records WHERE agent_id=?1 AND terminal_kind IS NULL",
                            )?;
                            let mut rows = turns.query([&scope.agent_id])?;
                            while let Some(row) = rows.next()? {
                                let id = db::restart_review::message_id(scope, row.get_ref(0)?.as_str()?);
                                visit(db::current_read_writes::CurrentFamily::Queue, &id)?;
                            }
                            Ok(())
                        },
                    )?;
                    current_preparations.push((scope, original));
                }
            }
            let recovered_at = recovered_at.unwrap_or_else(Utc::now);
            inject_fault(fault, TransitionFaultPoint::AfterValidation)?;
            let preflight = started.elapsed();
            let mut terminal_sources = StartupTerminalLookups::default();
            let phase = std::time::Instant::now();
            // Inspect the original evidence, before crash recovery can turn an
            // open activation or parent into an interrupted replay source.
            let historical_admissions_settled = reconcile_historical_admissions_tx(
                tx, recovery_agent_ids_json, recovered_at, task_metadata.as_mut(),
            )?;
            let mut queue_recovery =
                reconcile_orphaned_dequeued_claims_tx(tx, recovery_agent_ids_json, recovered_at)?;
            let aborted_recovery =
                converge_operator_aborted_inputs_tx(tx, recovery_agent_ids_json, recovered_at)?;
            queue_recovery.changed += aborted_recovery.changed;
            for agent in aborted_recovery.recovered_agents {
                if !queue_recovery.recovered_agents.contains(&agent) {
                    queue_recovery.recovered_agents.push(agent);
                }
            }
            queue_recovery.writes.extend(aborted_recovery.writes);
            let queue_recovery_time = phase.elapsed();
            let phase = std::time::Instant::now();
            let mut active_turns = {
                let mut statement = tx.prepare(
                    "SELECT payload_json
                     FROM turn_records
                     WHERE terminal_kind IS NULL
                       AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
                     ORDER BY agent_id, turn_index, turn_id",
                )?;
                let records = statement
                    .query_map([recovery_agent_ids_json], |row| row.get::<_, String>(0))?
                    .map(|row| Ok(serde_json::from_str::<TurnRecord>(&row?)?))
                    .collect::<Result<Vec<_>>>()?;
                records
            };
            let mut replacement_sources = BTreeSet::new();
            {
                let mut replay_statement = tx.prepare(
                    "SELECT EXISTS(
                         SELECT 1
                         FROM turn_records
                         WHERE agent_id = ?1
                           AND replay_source_turn_id = ?2
                     )",
                )?;
                let mut brief_statement = tx.prepare(
                    "SELECT evidence_id
                     FROM briefs
                     WHERE agent_id = ?1
                       AND turn_id = ?2
                     ORDER BY created_at, evidence_id",
                )?;
                for turn in &mut active_turns {
                    let is_replaced = replay_statement
                        .query_row(params![&turn.agent_id, &turn.turn_id], |row| {
                            row.get::<_, bool>(0)
                        })?;
                    if is_replaced {
                        replacement_sources.insert((turn.agent_id.clone(), turn.turn_id.clone()));
                    }
                    turn.produced_brief_ids = brief_statement
                        .query_map(params![&turn.agent_id, &turn.turn_id], |row| {
                            row.get::<_, String>(0)
                        })?
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                }
            }

            let mut current_queue_writes = queue_recovery.writes.into_iter()
                .map(|record| (record.message_id.clone(), record))
                .collect::<BTreeMap<_, _>>();
            let mut report = StartupRuntimeRecoveryReport {
                historical_admissions_settled,
                recovered_queue_agent_ids: queue_recovery.recovered_agents,
                queue_entries_changed: queue_recovery.changed,
                ..StartupRuntimeRecoveryReport::default()
            };
            for mut turn in active_turns {
                let trigger_message_id = turn
                    .trigger
                    .as_ref()
                    .and_then(|trigger| trigger.message_id.clone());
                let superseded = replacement_sources
                    .contains(&(turn.agent_id.clone(), turn.turn_id.clone()));
                let attempt_scope = match input_scopes {
                    Some(scopes) => scopes.iter().find(|scope| scope.agent_id() == turn.agent_id).and_then(|authority| {
                        match authority {
                            StartupInputRecoveryScope::Current(scope) => Some(scope.clone()),
                            StartupInputRecoveryScope::Retired { identity_incarnation, status: crate::types::AgentRegistryStatus::Deleting, .. } => Some(InputEvidenceScope {
                                agent_id: turn.agent_id.clone(),
                                identity_incarnation: *identity_incarnation,
                            }),
                            _ => None,
                        }
                    }),
                    None => active_input_scope_tx(tx, &turn.agent_id)?,
                };
                let mut pending_call_id = None;
                if let Some(scope) = &attempt_scope {
                    if let Some(id) = db::external_command_attempts::pending_id_tx(tx, scope, &turn.turn_id)? {
                        use crate::runtime::resident_input_evidence::{InputEvidenceFamily as Family, InputEvidenceKey as Key};
                        anyhow::ensure!(input_scopes.is_none() || current_members.get(&turn.agent_id)
                            .is_some_and(|members| members.contains(&Key::new(Family::ToolExecution, &id))),
                            "startup external command attempt lacks its original writer qualification");
                        let record = db::evidence::committed_tool_tx(tx, &turn.agent_id, &id)?;
                        pending_call_id = record.call_binding.as_ref().map(|binding| binding.tool_call_id.clone());
                    }
                }
                if let (Some(scope), Some(ledger)) = (
                    startup_current_recovery_scope(input_scopes, &turn.agent_id), current_ledger,
                ) {
                    let deltas = db::external_command_attempts::recover_missing_results_tx(tx, scope, &mut turn, ledger)?;
                    input_deltas.extend(deltas.into_iter().map(|delta| (scope.clone(), delta)));
                }
                let unknown_external_outcome = turn.external_side_effect_possible || pending_call_id.is_some();
                let operator_dispatch_uncertain = !superseded
                    && !unknown_external_outcome
                    && startup_operator_dispatch_uncertain_tx(tx, &turn, &mut terminal_sources)?;
                let operator_aborted = !superseded
                    && db::current_run_abort::turn_abort_intent_tx(
                        tx,
                        &turn.agent_id,
                        &turn.turn_id,
                        trigger_message_id.as_deref(),
                    )?;
                let mut settled_indeterminate = false;
                let (reason, reason_class) = if operator_aborted {
                    report.operator_aborted_turns += 1;
                    ("operator_aborted", "operator_aborted")
                } else if superseded {
                    report.superseded_turns += 1;
                    (
                        "startup_recovery/superseded_by_replay",
                        "superseded_by_replay",
                    )
                } else if unknown_external_outcome || operator_dispatch_uncertain {
                    if let Some(message_id) = trigger_message_id.as_deref() {
                        let queue = tx
                            .query_row(
                                "SELECT payload_json
                                 FROM queue_entries
                                 WHERE agent_id = ?1
                                   AND message_id = ?2
                                   AND status IN ('queued', 'dequeued', 'interrupted')",
                                rusqlite::params![turn.agent_id, message_id],
                                |row| row.get::<_, String>(0),
                            )
                            .optional()?
                            .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
                            .transpose()?;
                        if let Some(mut queue) = queue {
                            let expected = queue.clone();
                            queue.status = if operator_dispatch_uncertain {
                                QueueEntryStatus::Quarantined
                            } else {
                                QueueEntryStatus::Aborted
                            };
                            queue.updated_at = recovered_at;
                            if queue::settle_queue_claim_with_delivery_tx(
                                tx,
                                &expected,
                                &queue,
                                "startup recovery settled indeterminate external side effect",
                            )? {
                                settled_indeterminate = true;
                                let previous = current_queue_writes.insert(queue.message_id.clone(), queue);
                                if operator_dispatch_uncertain && previous.is_none() {
                                    report.queue_entries_changed += 1;
                                }
                            }
                        }
                    }
                    report.daemon_restart_turns += 1;
                    (
                        "startup_recovery/external_side_effect_indeterminate",
                        "external_side_effect_indeterminate",
                    )
                } else if trigger_message_id.as_deref().is_some_and(|message_id| {
                    queue_recovery
                        .interrupted_messages
                        .contains(&(turn.agent_id.clone(), message_id.to_string()))
                }) {
                    report.orphaned_claim_turns += 1;
                    (
                        "startup_recovery/orphaned_queue_claim",
                        "orphaned_queue_claim",
                    )
                } else {
                    report.daemon_restart_turns += 1;
                    ("startup_recovery/daemon_restart", "daemon_restart")
                };
                let duration_ms = recovered_at
                    .signed_duration_since(turn.created_at)
                    .num_milliseconds()
                    .max(0) as u64;
                turn.terminal = Some(TurnTerminalSummary {
                    kind: if operator_aborted {
                        TurnTerminalKind::Aborted
                    } else {
                        TurnTerminalKind::Interrupted
                    },
                    reason: Some(reason.to_string()),
                    no_brief_reason: turn
                        .produced_brief_ids
                        .is_empty()
                        .then_some(if operator_aborted {
                            TurnNoBriefReason::Aborted
                        } else {
                            TurnNoBriefReason::Interrupted
                        }),
                    completed_at: recovered_at,
                    duration_ms,
                });
                let interrupted_tools = turn_lifecycle::persist_terminal_turn_and_interrupt_open_tools_tx(
                    tx,
                    &turn.agent_id,
                    &turn,
                    &[],
                )?;
                if input_scopes.is_some() {
                    let actual = db::repositories::committed_turn_record_tx(tx, &turn.agent_id, &turn.turn_id)?.record;
                    let entry = input_facts.entry(turn.agent_id.clone()).or_default();
                    entry.push(db::input_evidence_snapshot::CanonicalInputEvidence::Turn(actual));
                    for tool in interrupted_tools {
                        let actual = db::evidence::committed_tool_tx(tx, &turn.agent_id, &tool.id)?;
                        entry.push(db::input_evidence_snapshot::CanonicalInputEvidence::ToolExecution(actual));
                    }
                }
                if settled_indeterminate {
                    if let Some(scope) = startup_current_recovery_scope(input_scopes, &turn.agent_id) {
                        if let Some((message, queue)) = db::restart_review::enqueue_tx(
                            tx, scope, &turn, pending_call_id.as_deref(), recovered_at,
                        )? {
                            current_queue_writes.insert(queue.message_id.clone(), queue);
                            input_facts.entry(turn.agent_id.clone()).or_default().push(
                                db::input_evidence_snapshot::CanonicalInputEvidence::Message(message),
                            );
                            report.queue_entries_changed += 1;
                            if !report.recovered_queue_agent_ids.contains(&turn.agent_id) {
                                report.recovered_queue_agent_ids.push(turn.agent_id.clone());
                            }
                        }
                    }
                }
                let event = AuditEvent {
                    id: format!("audit:startup-interrupted-turn:{}", turn.turn_id),
                    event_seq: 0,
                    event_log_epoch: String::new(),
                    created_at: recovered_at,
                    kind: "startup_interrupted_turn_recovered".into(),
                    contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                    payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                    payload_schema_version: 1,
                    data: serde_json::json!({
                        "agent_id": &turn.agent_id,
                        "turn_id": &turn.turn_id,
                        "turn_index": turn.turn_index,
                        "reason": reason,
                        "reason_class": reason_class,
                        "trigger_message_id": &trigger_message_id,
                    }),
                };
                append_audit_event_tx(tx, Some(&turn.agent_id), &event)?;
                if unknown_external_outcome || operator_dispatch_uncertain {
                    append_audit_event_tx(
                        tx,
                        Some(&turn.agent_id),
                        &AuditEvent {
                            id: format!(
                                "audit:startup-external-side-effect-indeterminate:{}",
                                turn.turn_id
                            ),
                            event_seq: 0,
                            event_log_epoch: String::new(),
                            created_at: recovered_at,
                            kind: "startup_external_side_effect_indeterminate".into(),
                            contract_version:
                                crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                            payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                            payload_schema_version: 1,
                            data: serde_json::json!({
                                "agent_id": &turn.agent_id,
                                "turn_id": &turn.turn_id,
                                "tool_call_id": turn.external_side_effect_tool_call_id.as_ref().or(pending_call_id.as_ref()),
                                "recovery_policy": "never_replay_unknown_external_side_effect",
                                "operator_action": "inspect_external_state_before_retry",
                            }),
                        },
                    )?;
                }
                report.interrupted_turns += 1;
            }
            let active_turn_recovery = phase.elapsed().saturating_sub(terminal_sources.elapsed);
            let operator_terminal_lookup = terminal_sources.elapsed;
            let phase = std::time::Instant::now();
            // Startup owns open attempts within the reserved scopes, including
            // retained dequeued claims.
            let open_attempts: Vec<(String, String)> = {
                let mut statement = tx.prepare(
                    "SELECT a.agent_id, a.attempt_id
                     FROM execution_protocol_attempts a
                     WHERE a.lifecycle_state = 'open'
                       AND (?1 IS NULL OR a.agent_id IN (SELECT value FROM json_each(?1)))
                     ORDER BY a.agent_id, a.attempt_id",
                )?;
                let rows = statement
                    .query_map([recovery_agent_ids_json], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            for (agent_id, attempt_id) in open_attempts {
                let (recovery_command, queue_change) =
                    startup_claim_recovery_tx(tx, &agent_id, &attempt_id, recovered_at, &mut terminal_sources)
                        .with_context(|| format!("startup recovery could not classify open execution attempt {attempt_id} for agent {agent_id}"))?;
                let command = recovery_command.unwrap_or_else(|| {
                    crate::domain::execution_protocol::ExecutionProtocolCommand::Interrupt(
                        crate::domain::execution_protocol::InterruptExecution {
                            attempt_id: attempt_id.clone(),
                            outcome_id: format!("outcome:startup_interrupted:{attempt_id}"),
                            reason: "startup_recovery/daemon_restart".into(),
                            interrupted_at: recovered_at.to_rfc3339(),
                        },
                    )
                });
                let applied = apply_startup_execution_command_tx(
                    tx,
                    &agent_id,
                    &command,
                    input_scopes.is_some(),
                    deleting_proofs.get_mut(&agent_id).filter(|_| {
                        use crate::runtime::resident_input_evidence::{
                            InputEvidenceFamily as Family, InputEvidenceKey as Key,
                        };
                        current_members
                            .get(&agent_id)
                            .is_some_and(|members| members.contains(&Key::new(Family::Attempt, &attempt_id)))
                    }),
                )?;
                match applied {
                    StartupExecutionCommandOutcome::Applied(facts) => {
                        if input_scopes.is_some() {
                            input_facts.entry(agent_id.clone()).or_default().extend(facts);
                            input_commands.entry(agent_id.clone()).or_default().push(command.clone());
                        }
                        if matches!(&command,
                            crate::domain::execution_protocol::ExecutionProtocolCommand::Settle(
                                crate::domain::execution_protocol::SettleExecution {
                                    outcome: crate::domain::execution_protocol::ExecutionOutcomeRecord {
                                        outcome,
                                        ..
                                    }
                                }
                            )
                            if matches!(
                                outcome.model_turn().map(|turn| turn.outcome),
                                Some(crate::domain::execution_protocol::TurnOutcome::Interrupted {
                                    interruption: crate::domain::execution_protocol::TurnInterruption::Aborted { .. },
                                })
                            )
                        ) {
                            settle_startup_activation_tx(
                                tx,
                                &agent_id,
                                &attempt_id,
                                db::TaskResultSettlementDisposition::InvalidOrStale,
                                recovered_at,
                                task_metadata.as_mut(),
                            )?;
                        }
                        if let Some((expected, recovered)) = queue_change {
                            if !queue::settle_queue_claim_with_delivery_tx(
                                tx,
                                &expected,
                                &recovered,
                                "startup recovery quarantined execution claim",
                            )? {
                                bail!("startup execution claim changed inside transaction");
                            }
                            report.queue_entries_changed += 1;
                            if !report.recovered_queue_agent_ids.contains(&agent_id) {
                                report.recovered_queue_agent_ids.push(agent_id.clone());
                            }
                            current_queue_writes.insert(recovered.message_id.clone(), recovered);
                        }
                        append_audit_event_tx(
                            tx,
                            Some(&agent_id),
                            &AuditEvent {
                                id: format!(
                                    "audit:startup-interrupted-attempt:{agent_id}:{attempt_id}"
                                ),
                                event_seq: 0,
                                event_log_epoch: String::new(),
                                created_at: recovered_at,
                                kind: "startup_interrupted_execution_attempt_recovered".into(),
                                contract_version:
                                    crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                                payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA
                                    .to_string(),
                                payload_schema_version: 1,
                                data: serde_json::json!({
                                    "agent_id": &agent_id,
                                    "attempt_id": &attempt_id,
                                    "reason": "startup_recovery/daemon_restart",
                                }),
                            },
                        )?;
                        report.interrupted_execution_attempts += 1;
                        if !report.recovered_execution_agent_ids.contains(&agent_id) {
                            report.recovered_execution_agent_ids.push(agent_id.clone());
                        }
                    }
                    StartupExecutionCommandOutcome::NoWrites => {}
                    StartupExecutionCommandOutcome::ValidationRejected(error) => {
                        // Fail closed: continuing startup with an attempt we
                        // could not settle would leave later admissions
                        // blocked by a non-retryable protocol error.
                        return Err(anyhow!(
                            "startup recovery could not settle open execution attempt \
                             {attempt_id} for agent {agent_id}: {error:#}"
                        ));
                    }
                }
            }
            let open_attempt_recovery = phase.elapsed().saturating_sub(terminal_sources.elapsed - operator_terminal_lookup);
            let phase = std::time::Instant::now();
            // Repair pairs left inconsistent by a crash between the runtime
            // abort write and its attempt settlement (#3607).
            let mut finalized = finalize_interrupted_replay_sources_at_startup_tx(
                tx, recovery_agent_ids_json, recovered_at, &mut report, task_metadata.as_mut(),
            )?;
            resolved_wait::reconcile_tx(
                tx, input_scopes, recovery_agent_ids_json, recovered_at, &mut finalized, &mut report, &mut current_members,
            )?;
            let interrupted_finalization = phase.elapsed();
            let phase = std::time::Instant::now();
            if input_scopes.is_some() {
                for (agent, facts) in finalized.input_facts {
                    input_facts.entry(agent).or_default().extend(facts);
                }
                for (agent, commands) in finalized.input_commands {
                    input_commands.entry(agent).or_default().extend(commands);
                }
            }
            for record in finalized.queue_writes {
                current_queue_writes.insert(record.message_id.clone(), record);
            }
            // #4698 (operator ruling A): the same startup transaction must
            // converge agent-side WorkItem source revisions that ended up
            // behind their durable revisions, by re-issuing the existing
            // evidence-fenced ReconcileWorkItemSourceRevision command (#3816).
            // Anything without complete per-revision attribution stays
            // fail-closed for the offline repair tool.
            let reconciled = reconcile_work_item_source_revisions_at_startup_tx(
                tx,
                recovery_agent_ids_json,
                recovered_at,
                &mut report,
            )?;
            if input_scopes.is_some() {
                for (agent, facts) in reconciled.input_facts {
                    input_facts.entry(agent).or_default().extend(facts);
                }
            }
            // Post-recovery lightweight invariant self-check (#5087): surface
            // any residual source_revision drift or dangling active claims with
            // explicit attribution instead of letting agents silently deadlock.
            report.invariant_violations =
                verify_post_recovery_invariants_tx(tx, recovery_agent_ids_json)?;
            for violation in &report.invariant_violations {
                tracing::warn!(
                    agent_id = %violation.agent_id,
                    violation_kind = violation.kind.as_str(),
                    entity_id = %violation.entity_id,
                    detail = %violation.detail,
                    operator_action = violation.kind.operator_action(),
                    "startup recovery post-commit invariant violation detected"
                );
            }
            if let Some(metadata) = task_metadata { metadata.finish(tx, &input_commands)?; }
            if let Some(scopes)=input_scopes {
                for (agent,facts) in input_facts {
                    // One startup may interrupt and then finalize the same
                    // Attempt. Only the final canonical readback is a fact.
                    let facts = facts.into_iter().map(|fact| (fact.key(), fact))
                        .collect::<BTreeMap<_, _>>().into_values().collect::<Vec<_>>();
                    let authority=scopes.iter().find(|scope|scope.agent_id()==agent).with_context(||format!("startup recovery has no reserved canonical scope for {agent}"))?;
                    match authority {
                        StartupInputRecoveryScope::Current(scope)=>{
                            let members=current_members.get(&agent).context("missing startup current qualification footprint")?;
                            let facts=facts.into_iter().filter(|fact| {
                                use db::input_evidence_snapshot::CanonicalInputEvidence as Fact;
                                use crate::runtime::resident_input_evidence::{InputEvidenceKey as Key,InputEvidenceFamily as Family};
                                match fact {
                                    // The scoped writer above inserted this new address.
                                    Fact::Message(_)=>true,
                                    Fact::Turn(x)=>members.contains(&Key::new(Family::Turn,&x.turn_id)),
                                    Fact::ToolExecution(x)=>members.contains(&Key::new(Family::ToolExecution,&x.id)),
                                    Fact::Attempt(x)=>members.contains(&Key::new(Family::Attempt,&x.attempt_id)),
                                    Fact::Outcome(x)=>members.contains(&Key::new(Family::Attempt,&x.attempt_id)),
                                    Fact::WorkExecution{work_item_id,..}=>members.contains(&Key::new(Family::WorkExecution,work_item_id)),
                                    _=>false,
                                }
                            }).collect::<Vec<_>>();
                            let delta=db::input_evidence_snapshot::register_committed_input_evidence_tx(tx,scope,&facts)?;
                            input_deltas.push((scope.clone(),delta));
                        }
                        // This is the original exclusive historical cleanup
                        // authority, not evidence qualification for a successor.
                        StartupInputRecoveryScope::Retired{identity_incarnation,status:crate::types::AgentRegistryStatus::Deleting,..}=>{
                            let scope=InputEvidenceScope{agent_id:agent.clone(),identity_incarnation:*identity_incarnation};
                            let members=current_members.get(&agent).context("missing startup deleting qualification footprint")?;
                            let facts=facts.into_iter().filter(|fact| {
                                use db::input_evidence_snapshot::CanonicalInputEvidence as Fact;
                                use crate::runtime::resident_input_evidence::{InputEvidenceKey as Key,InputEvidenceFamily as Family};
                                match fact {
                                    Fact::Turn(x)=>members.contains(&Key::new(Family::Turn,&x.turn_id)),
                                    Fact::ToolExecution(x)=>members.contains(&Key::new(Family::ToolExecution,&x.id)),
                                    Fact::Attempt(x)=>members.contains(&Key::new(Family::Attempt,&x.attempt_id)),
                                    Fact::Outcome(x)=>members.contains(&Key::new(Family::Attempt,&x.attempt_id)),
                                    Fact::WorkExecution{work_item_id,..}=>members.contains(&Key::new(Family::WorkExecution,work_item_id)),
                                    _=>false,
                                }
                            }).collect::<Vec<_>>();
                            let proof=deleting_proofs.get(&agent).context("missing original startup deleting proof")?;
                            // Retain aliases for the original cleanup only. No
                            // active root or successor is installed here.
                            let delta=db::input_evidence_snapshot::register_committed_cleanup_input_evidence_tx(tx,&scope,&facts,proof)?;
                            input_deltas.push((scope,delta));
                        }
                        StartupInputRecoveryScope::Retired{..}=>{}
                    }
                }
            }
            let current_queue_writes = current_queue_writes.into_values().collect::<Vec<_>>();
            let mut current_writes = Vec::new();
            for (scope, original) in current_preparations {
                if let Some(original) = original {
                    current_writes.push(original.finish_with_shared_records(
                        &[], &current_queue_writes, |visit| {
                            for record in &current_queue_writes {
                                if record.agent_id == scope.agent_id {
                                    visit(db::current_read_writes::CurrentFamily::Queue, &record.message_id)?;
                                }
                            }
                            Ok(())
                        },
                    )?);
                }
            }
            inject_fault(fault, TransitionFaultPoint::AfterCanonicalWrites)?;
            inject_fault(fault, TransitionFaultPoint::AfterAuditWrites)?;
            inject_fault(fault, TransitionFaultPoint::BeforeCommit)?;
            tracing::info!(
                preflight_us = preflight.as_micros(),
                terminal_lookup_us = terminal_sources.elapsed.as_micros(),
                queue_recovery_us = queue_recovery_time.as_micros(),
                active_turn_recovery_us = active_turn_recovery.as_micros(),
                open_attempt_recovery_us = open_attempt_recovery.as_micros(),
                interrupted_finalization_us = interrupted_finalization.as_micros(),
                publication_us = phase.elapsed().as_micros(),
                terminal_lookup_count = terminal_sources.count,
                active_turns_recovered = report.interrupted_turns,
                open_attempts_recovered = report.interrupted_execution_attempts,
                interrupted_attempts_finalized = report.interrupted_attempts_finalized,
                historical_admissions_settled = report.historical_admissions_settled,
                invariant_violations = report.invariant_violations.len(),
                "startup runtime recovery transaction phases"
            );
            Ok(StartupInputRecoveryCommit {report,input_deltas,_current_writes:current_writes})
        })?;
        for detail in &commit.report.resolved_wait_recovery {
            tracing::info!(candidate=%detail, "resolved_wait_recovery");
        }
        inject_fault(fault, TransitionFaultPoint::BeforeCacheUpdate)?;
        Ok(commit)
    }
}

/// Normalize interrupted execution attempts whose attached turn already
/// reached a different terminal state. A persisted (interrupted attempt,
/// terminal turn) pair permanently fails the interrupted-replay invariant on
/// every later claim, which before this pass killed the runtime loop as a
/// non-retryable failure (#3607). Finalization keeps outcome history intact
/// and settles queue, settlement, and delivery records in the same
/// transaction so the recovery scanner cannot re-enqueue the poisoned claim.
#[derive(Default)]
struct FinalizedInterruptedWrites {
    input_facts: BTreeMap<String, Vec<db::input_evidence_snapshot::CanonicalInputEvidence>>,
    input_commands:
        BTreeMap<String, Vec<crate::domain::execution_protocol::ExecutionProtocolCommand>>,
    queue_writes: Vec<QueueEntryRecord>,
}

fn finalize_interrupted_replay_sources_at_startup_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
    report: &mut StartupRuntimeRecoveryReport,
    mut task_metadata: Option<&mut db::task_snapshot::StartupTaskMetadataProof<'_, '_, '_>>,
) -> Result<FinalizedInterruptedWrites> {
    use crate::domain::execution_protocol::{
        ExecutionAttemptState, ExecutionProtocolCommand, FinalizeInterruptedExecution,
    };
    use crate::runtime_db::task_result_settlement::live_turn::{
        attached_turn_by_id_tx, unique_interrupted_turn_attachments_tx,
    };
    use crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition;

    let mut writes = FinalizedInterruptedWrites::default();
    let interrupted_agents: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT DISTINCT agent_id FROM execution_protocol_attempts
             WHERE lifecycle_state = 'interrupted'
               AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
             ORDER BY agent_id",
        )?;
        let agents = statement
            .query_map([recovery_agent_ids_json], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        agents
    };
    for agent_id in interrupted_agents {
        let state = execution_protocol_repository::load_state_tx(tx, &agent_id)?;
        for (attempt_id, turn_id) in unique_interrupted_turn_attachments_tx(tx, &agent_id)? {
            let Some(attempt) = state
                .attempts
                .get(&attempt_id)
                .filter(|attempt| attempt.state == ExecutionAttemptState::Interrupted)
            else {
                continue;
            };
            let Some(turn) = attached_turn_by_id_tx(tx, attempt, &turn_id)? else {
                continue;
            };
            let Some(terminal) = turn.terminal.as_ref() else {
                continue;
            };
            if terminal.kind == TurnTerminalKind::Interrupted {
                continue;
            }
            // External runtime failures require the stronger, owner-scoped
            // proof below. Don't discard their anchor on ambiguous evidence.
            if terminal.kind == TurnTerminalKind::Aborted
                && terminal.reason.as_deref() == Some("runtime_error")
                && resolved_wait::is_external_owner_tx(tx, attempt)?
            {
                continue;
            }
            let completed = terminal.kind == TurnTerminalKind::Completed;
            let terminal_kind = serde_json::to_value(terminal.kind)?
                .as_str()
                .unwrap_or("unknown")
                .to_string();
            let reason = format!("startup_recovery/interrupted_replay_source_{terminal_kind}");
            let command =
                ExecutionProtocolCommand::FinalizeInterrupted(FinalizeInterruptedExecution {
                    command_id: format!("startup_finalize_interrupted:{}", attempt.attempt_id),
                    consumed_wait: None,
                    attempt_id: attempt.attempt_id.clone(),
                    reason: reason.clone(),
                    finalized_at: recovered_at.to_rfc3339(),
                });
            let facts = match apply_startup_execution_command_tx(
                tx, &agent_id, &command, true, None,
            )? {
                StartupExecutionCommandOutcome::Applied(facts) => facts,
                StartupExecutionCommandOutcome::NoWrites => Vec::new(),
                StartupExecutionCommandOutcome::ValidationRejected(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "startup finalization rejected for interrupted attempt {} of agent {agent_id}",
                            attempt.attempt_id
                        )
                    });
                }
            };
            writes
                .input_facts
                .entry(agent_id.clone())
                .or_default()
                .extend(facts);
            writes
                .input_commands
                .entry(agent_id.clone())
                .or_default()
                .push(command);

            let disposition = if completed {
                TaskResultSettlementDisposition::ModelDelivered
            } else {
                TaskResultSettlementDisposition::InterruptedReplaySourceFinal
            };
            let settled = settle_startup_activation_tx(
                tx,
                &agent_id,
                &attempt.attempt_id,
                disposition,
                recovered_at,
                task_metadata.as_deref_mut(),
            )?;

            let mut queue_status: Option<String> = None;
            if let Some(message_id) = attempt.source_message_id.as_deref() {
                let queue = tx
                    .query_row(
                        "SELECT payload_json FROM queue_entries
                         WHERE agent_id = ?1 AND message_id = ?2",
                        [&agent_id, message_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
                    .transpose()?;
                if let Some(expected) = queue.filter(|entry| {
                    matches!(
                        entry.status,
                        QueueEntryStatus::Queued
                            | QueueEntryStatus::Dequeued
                            | QueueEntryStatus::Interrupted
                    )
                }) {
                    let mut recovered = expected.clone();
                    recovered.status = if completed {
                        QueueEntryStatus::Processed
                    } else {
                        QueueEntryStatus::Aborted
                    };
                    recovered.updated_at = recovered_at;
                    if !queue::settle_queue_claim_with_delivery_tx(
                        tx,
                        &expected,
                        &recovered,
                        "startup recovery finalized interrupted replay source",
                    )? {
                        bail!("startup finalization queue claim changed inside transaction");
                    }
                    queue_status = Some(
                        serde_json::to_value(&recovered.status)?
                            .as_str()
                            .unwrap_or("unknown")
                            .to_string(),
                    );
                    report.queue_entries_changed += 1;
                    if !report.recovered_queue_agent_ids.contains(&agent_id) {
                        report.recovered_queue_agent_ids.push(agent_id.clone());
                    }
                    writes.queue_writes.push(recovered);
                }
            }

            append_audit_event_tx(
                tx,
                Some(&agent_id),
                &AuditEvent {
                    id: format!(
                        "audit:startup-finalized-interrupted-attempt:{agent_id}:{}",
                        attempt.attempt_id
                    ),
                    event_seq: 0,
                    event_log_epoch: String::new(),
                    created_at: recovered_at,
                    kind: "startup_interrupted_attempt_finalized".into(),
                    contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                    payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                    payload_schema_version: 1,
                    data: serde_json::json!({
                        "agent_id": &agent_id,
                        "attempt_id": &attempt.attempt_id,
                        "turn_id": &turn.turn_id,
                        "turn_terminal_kind": &terminal_kind,
                        "queue_status": queue_status.as_deref(),
                        "settlement_disposition": disposition.as_str(),
                        "settled_settlements": settled,
                        "reason": &reason,
                    }),
                },
            )?;
            report.interrupted_attempts_finalized += 1;
        }
    }
    Ok(writes)
}

/// #4698 (operator ruling A): converge WorkItem registrations stranded behind
/// their durable revision inside the startup recovery transaction. Re-issues
/// the existing evidence-fenced `ReconcileWorkItemSourceRevision` command
/// (#3816) for every open WorkItem whose registration `source_revision` is
/// behind `work_items.revision` and whose per-revision attribution evidence
/// (`work_item_written`) is complete for the whole gap. Anything else stays
/// fail-closed: startup never invents attribution evidence, and the offline
/// repair tool remains the only path for those rows.
fn reconcile_work_item_source_revisions_at_startup_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
    report: &mut StartupRuntimeRecoveryReport,
) -> Result<FinalizedInterruptedWrites> {
    let drifted: Vec<(String, String, u64, u64)> = {
        let mut statement = tx.prepare(
            "SELECT w.agent_id, w.work_item_id, w.payload_json, e.payload_json
             FROM work_items w JOIN execution_protocol_work_items e
               ON e.agent_id = w.agent_id AND e.work_item_id = w.work_item_id
             WHERE (?1 IS NULL OR w.agent_id IN (SELECT value FROM json_each(?1)))
             ORDER BY w.agent_id, w.work_item_id",
        )?;
        let rows = statement
            .query_map([recovery_agent_ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .map(|row| {
                let (agent_id, work_item_id, work, execution) = row?;
                let work: crate::types::WorkItemRecord = serde_json::from_str(&work)?;
                let execution: crate::domain::execution_protocol::WorkItemExecutionRecord =
                    serde_json::from_str(&execution)?;
                Ok::<_, anyhow::Error>((agent_id, work_item_id, work, execution))
            })
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .filter(|(_, _, work, execution)| {
                work.state == crate::types::WorkItemState::Open
                    && execution.source_revision < work.revision
            })
            .map(|(agent_id, work_item_id, work, execution)| {
                (
                    agent_id,
                    work_item_id,
                    execution.source_revision,
                    work.revision,
                )
            })
            .collect()
    };
    let mut writes = FinalizedInterruptedWrites::default();
    if drifted.is_empty() {
        return Ok(writes);
    }
    // All open attempts were interrupted or settled earlier in this
    // transaction, but a per-agent registration state is still loaded once
    // here so the pre-checks see the exact rows the JOIN observed.
    let mut last_agent: Option<String> = None;
    let mut state: Option<crate::domain::execution_protocol::ExecutionProtocolState> = None;
    for (agent_id, work_item_id, source_revision, durable_revision) in drifted {
        if last_agent.as_deref() != Some(agent_id.as_str()) {
            state = Some(execution_protocol_repository::load_state_tx(tx, &agent_id)?);
            last_agent = Some(agent_id.clone());
        }
        let Some(current) = state.as_ref() else {
            bail!("startup reconcile lost the state for {agent_id}");
        };
        let Some(registration) = current.work_items.get(&work_item_id) else {
            bail!("startup reconcile lost the registration for {agent_id}/{work_item_id}");
        };
        if current.open_attempt().is_some()
            || matches!(
                registration.state,
                crate::domain::execution_protocol::WorkItemExecutionState::Terminal { .. }
            )
        {
            tracing::warn!(
                agent_id = %agent_id,
                work_item_id = %work_item_id,
                source_revision,
                durable_revision,
                "startup WorkItem source revision reconcile skipped: \
                 non-reconcilable registration state"
            );
            continue;
        }
        let missing = execution_protocol_repository::missing_revision_attribution_tx(
            tx,
            &agent_id,
            &work_item_id,
            source_revision + 1,
            durable_revision,
        )?;
        if !missing.is_empty() {
            // Fail closed: the reconcile command is evidence-fenced, so a
            // gap without attribution evidence stays for the offline
            // repair tool instead of being adopted by startup.
            tracing::warn!(
                agent_id = %agent_id,
                work_item_id = %work_item_id,
                missing = missing
                    .iter()
                    .map(|revision| revision.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                "startup WorkItem source revision reconcile skipped: \
                 missing attribution evidence"
            );
            continue;
        }
        let reconcile =
            db::work_item_source_revision_repair::build_reconcile_work_item_source_revision_command_tx(
                tx,
                &agent_id,
                &work_item_id,
                source_revision,
                durable_revision,
            )?;
        let fingerprint = reconcile.evidence_fingerprint.clone();
        let command =
            crate::domain::execution_protocol::ExecutionProtocolCommand::ReconcileWorkItemSourceRevision(
                reconcile,
            );
        let facts = match apply_startup_execution_command_tx(tx, &agent_id, &command, true, None)? {
            StartupExecutionCommandOutcome::Applied(facts) => facts,
            StartupExecutionCommandOutcome::NoWrites => continue,
            StartupExecutionCommandOutcome::ValidationRejected(error) => {
                // Fail closed: recovery never widens reconcile authority.
                // Persistence/readback errors propagate via `?` above so the
                // outer transaction rolls back rather than committing partial state.
                tracing::warn!(
                    agent_id = %agent_id,
                    work_item_id = %work_item_id,
                    error = %error,
                    "startup WorkItem source revision reconcile rejected"
                );
                continue;
            }
        };
        append_audit_event_tx(
            tx,
            Some(&agent_id),
            &AuditEvent {
                id: format!(
                    "audit:startup-work-item-source-revision-reconciled:{agent_id}:{}:{durable_revision}",
                    work_item_id
                ),
                event_seq: 0,
                event_log_epoch: String::new(),
                created_at: recovered_at,
                kind: "work_item_source_revision_reconciled".into(),
                contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                payload_schema_version: 1,
                data: serde_json::json!({
                    "agent_id": &agent_id,
                    "work_item_id": &work_item_id,
                    "source_revision": source_revision,
                    "durable_revision": durable_revision,
                    "evidence_fingerprint": fingerprint,
                    "repair": "startup_recovery",
                }),
            },
        )?;
        report.work_item_source_revisions_reconciled += 1;
        writes
            .input_facts
            .entry(agent_id)
            .or_default()
            .extend(facts);
    }
    Ok(writes)
}

#[derive(Default)]
pub(super) struct StartupTerminalLookups {
    elapsed: std::time::Duration,
    count: usize,
}

impl StartupTerminalLookups {
    // Descending rowid retains the old table-scan order for equal times.
    pub(super) const SQL: &str = "SELECT terminal_kind FROM turn_records
                 WHERE agent_id = ?1 AND trigger_message_id = ?2
                   AND terminal_kind IS NOT NULL AND terminal_kind <> 'interrupted'
                 ORDER BY completed_at DESC, rowid DESC LIMIT 1";

    pub(super) fn lookup(
        &mut self,
        tx: &Transaction<'_>,
        agent_id: &str,
        message_id: &str,
    ) -> Result<Option<QueueEntryStatus>> {
        let started = std::time::Instant::now();
        // Startup writes Interrupted Turns before both consumers finish. Those
        // writes are recovery lineage and cannot add terminal source evidence.
        let kind = tx
            .prepare_cached(Self::SQL)?
            .query_row([agent_id, message_id], |row| row.get::<_, String>(0))
            .optional()?;
        self.elapsed += started.elapsed();
        self.count += 1;
        Ok(kind.map(|kind| {
            if kind == "completed" {
                QueueEntryStatus::Processed
            } else {
                QueueEntryStatus::Aborted
            }
        }))
    }
}

/// A cold boot also owns the original dispatch. Check before the open-attempt
/// recovery can make its Dequeued source runnable.
fn startup_operator_dispatch_uncertain_tx(
    tx: &Transaction<'_>,
    turn: &TurnRecord,
    terminal_sources: &mut StartupTerminalLookups,
) -> Result<bool> {
    let Some(source) = turn
        .trigger
        .as_ref()
        .filter(|trigger| trigger.kind == crate::types::MessageKind::OperatorPrompt)
        .and_then(|trigger| trigger.message_id.as_deref())
    else {
        return Ok(false);
    };
    let actual_dispatch = turn.operator_dispatch_fenced
        || holon_storage::dispatch_memory::has_checkpoint_for_source_on(
            tx,
            &turn.agent_id,
            &turn.turn_id,
            source,
        )?;
    if !actual_dispatch
        || db::dispatch_memory::operator_dispatch_can_replay_tx(tx, turn)?
        || terminal_sources
            .lookup(tx, &turn.agent_id, source)?
            .is_some()
    {
        return Ok(false);
    }
    // A persisted result or failure already owns settlement for this source.
    Ok(tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM briefs
          WHERE agent_id=?1 AND message_id=?2 AND kind IN ('result', 'failure'))",
        params![turn.agent_id, source],
        |row| row.get(0),
    )?)
}

fn startup_claim_recovery_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    attempt_id: &str,
    recovered_at: chrono::DateTime<Utc>,
    terminal_sources: &mut StartupTerminalLookups,
) -> Result<(
    Option<crate::domain::execution_protocol::ExecutionProtocolCommand>,
    Option<(QueueEntryRecord, QueueEntryRecord)>,
)> {
    use crate::runtime::{TaskResultClaimRecovery, TaskResultClaimRecoveryAuthority};
    let state = execution_protocol_repository::load_state_tx(tx, agent_id)?;
    let attempt = &state.attempts[attempt_id];
    let source_message_id = attempt.source_message_id.as_deref().or_else(|| {
        use crate::domain::execution_protocol::ExecutionSourceIdentity;
        match &attempt.source.identity {
            ExecutionSourceIdentity::QueueMessage { message_id }
            | ExecutionSourceIdentity::InternalFollowup { message_id } => Some(message_id.as_str()),
            ExecutionSourceIdentity::TaskResult {
                result_message_id, ..
            }
            | ExecutionSourceIdentity::ChildResult {
                result_message_id, ..
            } => Some(result_message_id.as_str()),
            ExecutionSourceIdentity::TriggeredWait {
                trigger_message_id, ..
            } => Some(trigger_message_id.as_str()),
            _ => None,
        }
    });
    let Some(message_id) = source_message_id else {
        return Ok((None, None));
    };
    let queue = tx
        .query_row(
            "SELECT payload_json FROM queue_entries WHERE agent_id = ?1 AND message_id = ?2",
            [agent_id, message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
        .transpose()?;
    if queue
        .as_ref()
        .is_some_and(|entry| entry.status != QueueEntryStatus::Processed)
        && db::current_run_abort::input_aborted_tx(tx, agent_id, message_id)?
    {
        return Ok((
            Some(db::current_run_abort::settle_attempt(attempt, recovered_at)),
            None,
        ));
    }
    let Some(expected) = queue.filter(|q| q.status == QueueEntryStatus::Dequeued) else {
        return Ok((None, None));
    };
    let message = tx
        .query_row(
            "SELECT payload_json FROM messages WHERE agent_id = ?1 AND message_id = ?2",
            [agent_id, message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<MessageEnvelope>(&payload))
        .transpose()?;
    let delivery = delivery_by_message_id_tx(tx, message_id)?;
    let terminal_status = terminal_sources.lookup(tx, agent_id, message_id)?;
    let terminal = terminal_status.is_some()
        || state.outcomes.values().any(|outcome| outcome.attempt_id == attempt_id)
        || delivery.as_ref().is_some_and(|delivery| delivery.state == AgentMessageDeliveryState::Consumed)
        || tx.query_row("SELECT EXISTS(SELECT 1 FROM briefs WHERE agent_id = ?1 AND message_id = ?2 AND kind IN ('result', 'failure'))", [agent_id, message_id], |row| row.get::<_, bool>(0))?;
    let mut command = None;
    let status = if terminal {
        terminal_status.unwrap_or(QueueEntryStatus::Processed)
    } else if attempt.source_message_id.as_deref() != Some(message_id) {
        QueueEntryStatus::Quarantined
    } else if attempt.recovery_of_attempt_id.is_some() && !attempt.binding.is_agent_lifecycle() {
        QueueEntryStatus::Quarantined
    } else if let Some(message) = message.as_ref() {
        match attempt.binding.work_item_id() {
            Some(work_item_id) if message.kind == crate::types::MessageKind::TaskResult => {
                let task = message
                    .task_id
                    .as_deref()
                    .map(|id| {
                        tx.query_row(
                            "SELECT payload_json FROM tasks WHERE task_id = ?1",
                            [id],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()?
                        .map(|p| serde_json::from_str::<TaskRecord>(&p))
                        .transpose()
                        .map_err(anyhow::Error::from)
                    })
                    .transpose()?
                    .flatten();
                let work_item = tx.query_row(
                    "SELECT payload_json FROM work_items WHERE agent_id = ?1 AND work_item_id = ?2",
                    [agent_id, work_item_id], |row| row.get::<_, String>(0),
                ).optional()?.map(|p| serde_json::from_str::<WorkItemRecord>(&p)).transpose()?;
                let mut statement =
                    tx.prepare("SELECT payload_json FROM wait_conditions WHERE agent_id = ?1")?;
                let waits = statement
                    .query_map([agent_id], |row| row.get::<_, String>(0))?
                    .map(|row| Ok(serde_json::from_str::<WaitConditionRecord>(&row?)?))
                    .collect::<Result<Vec<_>>>()?;
                if startup_idle_task_result_is_admitted_tx(
                    tx,
                    message,
                    attempt,
                    work_item_id,
                    task.as_ref(),
                    work_item.as_ref(),
                    &waits,
                )? {
                    QueueEntryStatus::Interrupted
                } else {
                    match crate::runtime::exact_task_result_claim_recovery_from_facts(
                        message,
                        attempt,
                        work_item_id,
                        recovered_at,
                        TaskResultClaimRecoveryAuthority::RuntimeTerminatedBootstrap,
                        task.as_ref(),
                        &waits,
                        work_item.as_ref(),
                    )? {
                        TaskResultClaimRecovery::Replayable { transition, .. } => {
                            command = transition.commands.into_iter().next();
                            QueueEntryStatus::Queued
                        }
                        _ => QueueEntryStatus::Quarantined,
                    }
                }
            }
            _ if attempt.recovery_of_attempt_id.is_none()
                && attempt.attempt_id == format!("activation:message:{}", message.id) =>
            {
                if startup_triggered_wait_is_exact_tx(tx, message, attempt)? {
                    QueueEntryStatus::Interrupted
                } else {
                    QueueEntryStatus::Quarantined
                }
            }
            None if attempt.binding.is_agent_lifecycle() => {
                let valid = crate::runtime::scheduler_executor::canonical_lifecycle_scenario_for_attempt(message, attempt)
                    .is_some_and(|scenario| crate::runtime::scheduler_executor::canonical_lifecycle_attempt_lineage_is_valid(
                        &state, message, &scenario, attempt_id,
                    ));
                // Runtime-owned exact recovery has no agent-message delivery.
                let exact_recovery = match &attempt.source.identity {
                    crate::domain::execution_protocol::ExecutionSourceIdentity::TriggeredWait {
                        wait_id,
                        ..
                    } => db::task_result_settlement::exact_waiter_recovery_wait_tx(
                        tx,
                        message,
                        Some(attempt_id),
                    )?
                    .is_some_and(|wait| wait.id == *wait_id),
                    _ => false,
                };
                let valid = valid
                    && (attempt.attempt_id == format!("activation:message:{}", message.id)
                        || exact_recovery
                        || delivery.as_ref().is_some_and(|delivery| {
                            delivery.target_agent_id == agent_id
                                && delivery.activation_id.as_deref() == Some(attempt_id)
                        }));
                if valid && startup_triggered_wait_is_exact_tx(tx, message, attempt)? {
                    QueueEntryStatus::Interrupted
                } else {
                    QueueEntryStatus::Quarantined
                }
            }
            Some(work_item_id)
                if matches!((&message.kind, &message.origin), (crate::types::MessageKind::SystemTick, crate::types::MessageOrigin::System { subsystem }) if subsystem == "work_queue")
                    && message.work_item_id.as_deref() == Some(work_item_id) =>
            {
                QueueEntryStatus::Interrupted
            }
            Some(_) if matches!(&attempt.source.identity, crate::domain::execution_protocol::ExecutionSourceIdentity::TriggeredWait { trigger_message_id, .. } if trigger_message_id == &message.id) => {
                if startup_triggered_wait_is_exact_tx(tx, message, attempt)? {
                    QueueEntryStatus::Interrupted
                } else {
                    QueueEntryStatus::Quarantined
                }
            }
            _ if attempt.attempt_id == format!("activation:message:{}", message.id)
                && matches!(&attempt.source.identity, crate::domain::execution_protocol::ExecutionSourceIdentity::QueueMessage { message_id } | crate::domain::execution_protocol::ExecutionSourceIdentity::InternalFollowup { message_id } if message_id == &message.id) =>
            {
                QueueEntryStatus::Interrupted
            }
            _ => QueueEntryStatus::Quarantined,
        }
    } else {
        QueueEntryStatus::Quarantined
    };
    let mut recovered = expected.clone();
    recovered.status = status;
    recovered.updated_at = recovered_at;
    Ok((command, Some((expected, recovered))))
}

/// An idle admission is a distinct durable grant, not a missing exact waiter.
/// Exclusive startup may preserve only the first canonical source's own row.
fn startup_idle_task_result_is_admitted_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    owner: &str,
    task: Option<&TaskRecord>,
    work: Option<&WorkItemRecord>,
    waits: &[WaitConditionRecord],
) -> Result<bool> {
    use crate::domain::execution_protocol::ExecutionSourceIdentity;
    let Some(task) = task else { return Ok(false) };
    let Ok(fence) = task.rejoin_fence() else {
        return Ok(false);
    };
    if attempt.attempt_id != format!("activation:message:{}", message.id)
        || attempt.recovery_of_attempt_id.is_some()
        || attempt.source_message_id.as_deref() != Some(message.id.as_str())
        || !matches!(&attempt.source.identity,
            ExecutionSourceIdentity::TaskResult { task_id, result_message_id }
            | ExecutionSourceIdentity::ChildResult { task_id, result_message_id, .. }
                if task_id == &task.id && result_message_id == &message.id)
        || attempt.admitted_fences.rejoin.as_ref() != Some(&fence)
        || task.agent_id != message.agent_id
        || task.effective_work_item_id() != Some(owner)
        || task.parent_message_id.as_deref() != Some(message.id.as_str())
        || message.task_id.as_deref() != Some(task.id.as_str())
        || message.work_item_id.as_deref() != Some(owner)
        || !matches!(&message.origin, crate::types::MessageOrigin::Task { task_id } if task_id == &task.id)
        || message.authority_class != crate::types::AuthorityClass::RuntimeInstruction
        || message.admission_context != Some(crate::types::AdmissionContext::RuntimeOwned)
        || message.delivery_surface != Some(crate::types::MessageDeliverySurface::TaskRejoin)
        || !matches!(
            task.status,
            crate::types::TaskStatus::Completed
                | crate::types::TaskStatus::Failed
                | crate::types::TaskStatus::Cancelled
                | crate::types::TaskStatus::Interrupted
        )
        || !work.is_some_and(|work| {
            work.agent_id == message.agent_id && work.id == owner && work.is_runnable()
        })
        || waits
            .iter()
            .any(|wait| wait.trigger_message_id() == Some(message.id.as_str()))
    {
        return Ok(false);
    }
    // Scalar proof avoids materializing the result body during global recovery.
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_result_settlements
         WHERE agent_id=?1 AND message_id=?2 AND task_id=?3 AND work_item_id=?4
           AND activation_id=?5 AND state='caller_admitted'
           AND rejoin_generation=?6 AND parent_turn_id=?7 AND command_creation_id IS ?8
           AND json_extract(payload_json,'$.agent_id') IS agent_id
           AND json_extract(payload_json,'$.message_id') IS message_id
           AND json_extract(payload_json,'$.task_id') IS task_id
           AND json_extract(payload_json,'$.work_item_id') IS work_item_id
           AND json_extract(payload_json,'$.activation_id') IS activation_id
           AND json_extract(payload_json,'$.state') IS state
           AND json_extract(payload_json,'$.rejoin_generation') IS rejoin_generation
           AND COALESCE(json_extract(payload_json,'$.parent_turn_id'),'') IS parent_turn_id
           AND json_extract(payload_json,'$.command_creation_id') IS command_creation_id
           AND json_extract(payload_json,'$.result_identity') IS result_identity)",
        params![
            message.agent_id,
            message.id,
            task.id,
            owner,
            attempt.attempt_id,
            fence.generation,
            fence.source.parent_turn_id().unwrap_or(""),
            fence.source.command_creation_id()
        ],
        |row| row.get(0),
    )?)
}

fn startup_triggered_wait_is_exact_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
) -> Result<bool> {
    use crate::domain::execution_protocol::ExecutionSourceIdentity;
    let ExecutionSourceIdentity::TriggeredWait {
        wait_id,
        trigger_message_id,
        ..
    } = &attempt.source.identity
    else {
        return Ok(true);
    };
    let wait = tx.query_row(
        "SELECT payload_json FROM wait_conditions WHERE wait_condition_id = ?1 AND agent_id = ?2",
        [wait_id, &attempt.agent_id], |row| row.get::<_, String>(0),
    ).optional()?.map(|payload| serde_json::from_str::<WaitConditionRecord>(&payload)).transpose()?;
    let owner = match attempt.binding.work_item_id() {
        Some(work_item_id) => Some(work_item_id),
        None if attempt.binding.is_agent_lifecycle() => None,
        _ => return Ok(false),
    };
    let exact_ref = match message.source_refs.get("wait_id") {
        Some(source_wait_id) => source_wait_id == wait_id,
        // Immutable scanner sources may predate registration. Only validated
        // task-result recovery sources may use their durable trigger join.
        None => db::task_result_settlement::exact_waiter_recovery_wait_tx(
            tx,
            message,
            Some(&attempt.attempt_id),
        )?
        .is_some_and(|wait| wait.id == *wait_id),
    };
    Ok(wait.is_some_and(|wait| {
        wait.status == WaitConditionStatus::Resolved
            && wait.work_item_id.as_deref() == owner
            && wait.trigger_message_id() == Some(message.id.as_str())
            && trigger_message_id == &message.id
            && exact_ref
    }))
}

fn converge_operator_aborted_inputs_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
) -> Result<OrphanedQueueRecovery> {
    let mut recovery = OrphanedQueueRecovery::default();
    let mut statement = tx.prepare(
        "SELECT payload_json FROM queue_entries
         WHERE status IN ('queued', 'dequeued', 'interrupted')
           AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
           AND (EXISTS(
             SELECT 1 FROM turn_records t
             WHERE t.agent_id = queue_entries.agent_id
               AND t.trigger_message_id = queue_entries.message_id
               AND t.terminal_kind IN ('interrupted', 'aborted')
               AND json_extract(t.payload_json, '$.terminal.reason') = 'operator_aborted')
           OR EXISTS(
             SELECT 1 FROM current_run_abort_intents i
             WHERE i.agent_id = queue_entries.agent_id
               AND i.source_message_id = queue_entries.message_id))",
    )?;
    let entries = statement
        .query_map([recovery_agent_ids_json], |row| row.get::<_, String>(0))?
        .map(|row| Ok(serde_json::from_str::<QueueEntryRecord>(&row?)?))
        .collect::<Result<Vec<_>>>()?;
    drop(statement);
    for expected in entries {
        let mut recovered = expected.clone();
        recovered.status = QueueEntryStatus::Aborted;
        recovered.updated_at = recovered_at;
        if !queue::settle_queue_claim_with_delivery_tx(
            tx,
            &expected,
            &recovered,
            "startup recovery settled operator-aborted input",
        )? {
            continue;
        }
        append_audit_event_tx(
            tx,
            Some(&expected.agent_id),
            &AuditEvent {
                id: format!(
                    "audit:operator-aborted-input-settled:{}",
                    expected.message_id
                ),
                event_seq: 0,
                event_log_epoch: String::new(),
                created_at: recovered_at,
                kind: "operator_aborted_input_settled".into(),
                contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                payload_schema_version: 1,
                data: serde_json::json!({
                    "agent_id": &expected.agent_id,
                    "message_id": &expected.message_id,
                    "from_status": format!("{:?}", expected.status),
                }),
            },
        )?;
        recovery.changed += 1;
        if !recovery.recovered_agents.contains(&expected.agent_id) {
            recovery.recovered_agents.push(expected.agent_id.clone());
        }
        recovery.writes.push(recovered);
    }
    Ok(recovery)
}

fn reconcile_orphaned_dequeued_claims_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
) -> Result<OrphanedQueueRecovery> {
    let mut statement = tx.prepare(
        "WITH dequeued_claims AS (
             SELECT q.payload_json,
                    q.agent_id,
                    q.updated_at,
                    q.message_id,
                    EXISTS (
                      SELECT 1
                      FROM execution_protocol_attempts a
                      WHERE a.agent_id = q.agent_id
                        AND (a.attempt_id = 'activation:message:' || q.message_id
                             OR (a.lifecycle_state = 'open'
                                 AND json_extract(a.payload_json, '$.source_message_id') = q.message_id))
                    ) AS has_attempt,
                    EXISTS (
                      SELECT 1
                      FROM agent_identities i
                      WHERE i.agent_id = q.agent_id
                        AND i.status = 'active'
                    ) AS identity_active
             FROM queue_entries q
             WHERE q.status = 'dequeued'
               AND (?1 IS NULL OR q.agent_id IN (SELECT value FROM json_each(?1)))
           )
           SELECT payload_json, has_attempt
           FROM dequeued_claims
           WHERE NOT identity_active OR NOT has_attempt
           ORDER BY agent_id, updated_at, message_id",
    )?;
    let candidates = statement
        .query_map([recovery_agent_ids_json], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .map(|row| {
            let (payload, has_attempt) = row?;
            Ok((
                serde_json::from_str::<QueueEntryRecord>(&payload)?,
                has_attempt,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    drop(statement);

    let mut recovery = OrphanedQueueRecovery::default();
    for (expected, has_attempt) in candidates {
        let mut recovered = expected.clone();
        let terminal_kind = tx
            .query_row(
                "SELECT terminal_kind
                         FROM turn_records
                         WHERE agent_id = ?1
                           AND trigger_message_id = ?2
                           AND terminal_kind IS NOT NULL
                         ORDER BY completed_at DESC
                         LIMIT 1",
                rusqlite::params![expected.agent_id, expected.message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let terminal_brief_kind = tx
            .query_row(
                "SELECT kind
                         FROM briefs
                         WHERE agent_id = ?1
                           AND message_id = ?2
                           AND kind IN ('result', 'failure')
                         ORDER BY created_at DESC
                         LIMIT 1",
                rusqlite::params![expected.agent_id, expected.message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let delivered = tx.query_row(
            "SELECT EXISTS(
                         SELECT 1
                         FROM delivery_summaries d
                         JOIN turn_records t
                           ON t.agent_id = d.agent_id
                          AND t.turn_id = d.turn_id
                         WHERE d.agent_id = ?1
                           AND t.trigger_message_id = ?2
                     )",
            rusqlite::params![expected.agent_id, expected.message_id],
            |row| row.get::<_, bool>(0),
        )?;
        let (next_status, reason) = if terminal_kind.as_deref() == Some("completed")
            || terminal_brief_kind.as_deref() == Some("result")
            || delivered
        {
            (
                QueueEntryStatus::Processed,
                "terminal_or_result_completion_evidence",
            )
        } else if terminal_kind.is_some() || terminal_brief_kind.as_deref() == Some("failure") {
            (
                QueueEntryStatus::Aborted,
                "terminal_failure_completion_evidence",
            )
        } else if has_attempt {
            // Deletion window: no active identity owns a runtime that
            // would ever reconcile this claim, so the startup attempt
            // sweep later in the same transaction interrupts the attempt
            // and the claim follows it as interrupted.
            (
                QueueEntryStatus::Interrupted,
                "identity_inactive_attempt_interrupted_at_startup",
            )
        } else {
            (
                QueueEntryStatus::Interrupted,
                "no_execution_attempt_or_completion_evidence",
            )
        };
        recovered.status = next_status.clone();
        recovered.updated_at = recovered_at;
        if !queue::settle_queue_claim_with_delivery_tx(
            tx,
            &expected,
            &recovered,
            "startup recovery settled orphaned queue claim",
        )? {
            continue;
        }
        recovery.changed += 1;
        let event = AuditEvent {
            id: format!("audit:orphaned-queue-claim:{}", expected.message_id),
            event_seq: 0,
            event_log_epoch: String::new(),
            created_at: recovered_at,
            kind: "orphaned_queue_claim_recovered".into(),
            contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
            payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
            payload_schema_version: 1,
            data: serde_json::json!({
                "message_id": expected.message_id,
                "agent_id": expected.agent_id,
                "reason": reason,
                "previous_status": "dequeued",
                "next_status": next_status,
                "terminal_kind": terminal_kind,
                "terminal_brief_kind": terminal_brief_kind,
                "delivery_evidence": delivered,
            }),
        };
        append_audit_event_tx(tx, Some(&recovered.agent_id), &event)?;
        if recovered.status == QueueEntryStatus::Interrupted {
            recovery
                .interrupted_messages
                .insert((recovered.agent_id.clone(), recovered.message_id.clone()));
            recovery.recovered_agents.push(recovered.agent_id.clone());
        }
        recovery.writes.push(recovered);
    }
    recovery.recovered_agents.sort();
    recovery.recovered_agents.dedup();
    Ok(recovery)
}

fn startup_input_recovery_targets_tx(
    tx: &Transaction<'_>,
    agent: &str,
    current_scope: Option<&InputEvidenceScope>,
    original_cleanup: bool,
) -> Result<Vec<crate::runtime::resident_input_evidence::InputEvidenceKey>> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key,
    };
    let mut keys = BTreeSet::new();
    let mut key_bytes = 0usize;
    let mut add = |key: Key| -> Result<()> {
        if let Some(scope) = current_scope {
            let member = if original_cleanup {
                db::input_evidence_snapshot::existing_cleanup_input_evidence_member_tx(
                    tx, scope, &key,
                )?
            } else {
                db::input_evidence_snapshot::existing_input_evidence_member_tx(tx, scope, &key)?
            };
            if !member {
                return Ok(());
            }
        }
        if !keys.contains(&key) {
            key_bytes = key_bytes
                .checked_add(key.id.len() + 32)
                .context("startup metadata bytes overflow")?;

            keys.insert(key);
        }
        Ok(())
    };
    let mut statement = tx.prepare(
        "SELECT payload_json FROM turn_records WHERE agent_id=?1 AND terminal_kind IS NULL",
    )?;
    for row in statement.query_map([agent], |row| row.get::<_, String>(0))? {
        let turn: TurnRecord = serde_json::from_str(&row?)?;
        anyhow::ensure!(turn.agent_id == agent, "startup Turn scope mismatch");
        add(Key::new(Family::Turn, &turn.turn_id))?;
        if let Some(scope) = current_scope {
            if let Some(id) =
                db::external_command_attempts::pending_id_tx(tx, scope, &turn.turn_id)?
            {
                add(Key::new(Family::ToolExecution, id))?;
            }
        }
        let mut open_tools = tx.prepare(
            "SELECT evidence_id FROM tool_executions
             WHERE agent_id=?1 AND turn_id=?2
               AND json_extract(payload_json,'$.status') IN ('deferred','pending')
             ORDER BY created_at, evidence_id",
        )?;
        for tool_id in
            open_tools.query_map(params![agent, &turn.turn_id], |row| row.get::<_, String>(0))?
        {
            add(Key::new(Family::ToolExecution, tool_id?))?;
        }
        for message in turn.input_message_ids {
            add(Key::new(Family::Message, &message))?;
            let assigned:Option<String>=tx.query_row("SELECT turn_id FROM conversation_input_assignments WHERE agent_id=?1 AND message_id=?2",params![agent,message],|row|row.get(0)).optional()?;
            if let Some(turn) = assigned {
                add(Key::new(Family::Turn, turn))?;
            }
        }
    }
    let mut statement=tx.prepare("SELECT payload_json FROM execution_protocol_attempts WHERE agent_id=?1 AND lifecycle_state IN ('open','interrupted')")?;
    for row in statement.query_map([agent], |row| row.get::<_, String>(0))? {
        let attempt: crate::domain::execution_protocol::ExecutionAttempt =
            serde_json::from_str(&row?)?;
        anyhow::ensure!(attempt.agent_id == agent, "startup Attempt scope mismatch");
        add(Key::new(Family::Attempt, &attempt.attempt_id))?;
        if let Some(message_id) = attempt.source_message_id.as_deref() {
            add(Key::new(Family::Message, message_id))?;
        }
        if let Some(work_item_id) = attempt.binding.work_item_id() {
            add(Key::new(Family::WorkExecution, work_item_id))?;
        }
    }

    Ok(keys.into_iter().collect())
}

/// The live Current scope of an agent within startup recovery input scopes.
fn startup_current_recovery_scope<'a>(
    scopes: Option<&'a [StartupInputRecoveryScope]>,
    agent_id: &str,
) -> Option<&'a InputEvidenceScope> {
    scopes?.iter().find_map(|scope| match scope {
        StartupInputRecoveryScope::Current(scope) if scope.agent_id == agent_id => Some(scope),
        _ => None,
    })
}

enum StartupExecutionCommandOutcome {
    Applied(Vec<db::input_evidence_snapshot::CanonicalInputEvidence>),
    NoWrites,
    ValidationRejected(anyhow::Error),
}

/// Shared execution-protocol command validator and persistence helper used across
/// startup recovery phases (open attempt settlement, interrupted finalization,
/// and WorkItem source_revision reconciliation).
///
/// Validation rejections (before any SQL writes) are returned as
/// `Ok(StartupExecutionCommandOutcome::ValidationRejected(_))`, while any
/// persistence or readback failure propagates as `Err(_)` so the outer startup
/// transaction always rolls back rather than committing partial state.
fn apply_startup_execution_command_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    command: &crate::domain::execution_protocol::ExecutionProtocolCommand,
    collect_input_facts: bool,
    deleting_proof: Option<&mut db::input_evidence_snapshot::ExistingAdmissionInputProof>,
) -> Result<StartupExecutionCommandOutcome> {
    let prepared = match execution_protocol_repository::validate_execution_commands_tx(
        tx,
        agent_id,
        None,
        std::slice::from_ref(command),
        &[],
        &[],
        &[],
    ) {
        Ok(Some(prepared)) => prepared,
        Ok(None) => return Ok(StartupExecutionCommandOutcome::NoWrites),
        Err(error) => return Ok(StartupExecutionCommandOutcome::ValidationRejected(error)),
    };
    if let Some(proof) = deleting_proof {
        proof.allow_execution_recovery_tx(tx, command)?;
    }
    if collect_input_facts {
        let (_, facts) =
            execution_protocol_repository::persist_execution_commands_with_touched_facts_tx(
                tx,
                Some(prepared),
            )?;
        Ok(StartupExecutionCommandOutcome::Applied(facts))
    } else {
        execution_protocol_repository::persist_execution_commands_tx(tx, Some(prepared))?;
        Ok(StartupExecutionCommandOutcome::Applied(Vec::new()))
    }
}

/// Retire stranded admissions before startup changes any live evidence.
fn reconcile_historical_admissions_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    recovered_at: chrono::DateTime<Utc>,
    mut task_metadata: Option<&mut db::task_snapshot::StartupTaskMetadataProof<'_, '_, '_>>,
) -> Result<usize> {
    use db::task_result_settlement::ADMISSION_EVIDENCE_SQL;

    // The metadata-aware writer settles an entire activation. Never select
    // one by a single stale member of a mixed batch. Leave scheduled probes,
    // paused recovery and replayable queue sources to their existing owners.
    let candidates = {
        let mut statement = tx.prepare(&format!(
            "WITH admissions AS ({ADMISSION_EVIDENCE_SQL}
               AND (?1 IS NULL OR s.agent_id IN (SELECT value FROM json_each(?1))))
             SELECT agent_id, activation_id, COUNT(*) FROM admissions r
             GROUP BY agent_id, activation_id
             HAVING MIN(historical = 1 AND parent_turn_id IS NOT NULL
                        AND next_recheck_at IS NULL AND recovery_paused_at IS NULL
                        AND NOT EXISTS (
                            SELECT 1 FROM tasks k WHERE k.owner_agent_id = r.agent_id
                              AND k.task_id = r.task_id AND k.status IN ('running','cancelling'))
                        AND NOT EXISTS (
                            SELECT 1 FROM queue_entries q WHERE q.agent_id = r.agent_id
                              AND q.message_id IN (
                                  r.message_id,
                                  json_extract(r.attempt_payload, '$.source_message_id'),
                                  json_extract(r.attempt_source, '$.message_id'),
                                  json_extract(r.attempt_source, '$.result_message_id'),
                                  json_extract(r.attempt_source, '$.trigger_message_id'))
                              AND q.status IN ('queued','dequeued','interrupted'))) = 1"
        ))?;
        let rows = statement.query_map([recovery_agent_ids_json], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, usize>(2)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let disposition = db::TaskResultSettlementDisposition::InvalidOrStale;
    let mut total = 0;
    for (agent, activation, expected) in candidates {
        let count = settle_startup_activation_tx(
            tx,
            &agent,
            &activation,
            disposition,
            recovered_at,
            task_metadata.as_deref_mut(),
        )?;
        anyhow::ensure!(count == expected, "historical admission batch changed");
        append_audit_event_tx(
            tx,
            Some(&agent),
            &AuditEvent {
                id: format!("audit:startup-historical-admission:{agent}:{activation}"),
                event_seq: 0,
                event_log_epoch: String::new(),
                created_at: recovered_at,
                kind: "startup_historical_admission_settled".into(),
                contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
                payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.to_string(),
                payload_schema_version: 1,
                data: serde_json::json!({
                    "agent_id": agent,
                    "attempt_id": activation,
                    "settlement_disposition": disposition.as_str(),
                    "settled_settlements": count,
                    "reason": "startup_recovery/historical_caller_admitted",
                }),
            },
        )?;
        total += count;
    }
    Ok(total)
}

/// Share the metadata-aware settlement path across startup recovery phases.
fn settle_startup_activation_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    attempt_id: &str,
    disposition: db::TaskResultSettlementDisposition,
    settled_at: chrono::DateTime<Utc>,
    task_metadata: Option<&mut db::task_snapshot::StartupTaskMetadataProof<'_, '_, '_>>,
) -> Result<usize> {
    if let Some(metadata) = task_metadata {
        metadata.settle_finalized_activation(tx, agent_id, attempt_id, disposition, settled_at)
    } else {
        db::task_result_settlement::settle_activation_tx(
            tx,
            agent_id,
            attempt_id,
            disposition,
            settled_at,
        )
    }
}

/// Read-only post-recovery invariant self-check (#5087).
///
/// Inspects the recovered scopes before commit for residual inconsistencies
/// that would otherwise cause silent post-startup deadlocks:
/// 1. Active agent open WorkItems whose execution `source_revision` diverges
///    from durable `work_items.revision`.
/// 2. Dangling non-terminal `turn_records` (`terminal_kind IS NULL`).
/// 3. Dangling open `execution_protocol_attempts` (`lifecycle_state = 'open'`).
/// 4. Dangling active `queue_entries` (`status = 'dequeued'`).
/// 5. Interrupted attempts still attached to a non-interrupted terminal turn.
pub(super) fn verify_post_recovery_invariants_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
) -> Result<Vec<StartupRecoveryInvariantViolation>> {
    let mut violations = Vec::new();

    // 1. Active agent open WorkItem source_revision drift.
    // Filter on the indexed scalar `state` / `revision` / `source_revision`
    // columns so closed history rows and JSON payloads are never loaded.
    {
        let mut statement = tx.prepare(
            "SELECT w.agent_id, w.work_item_id, e.source_revision, w.revision
             FROM work_items w
             JOIN execution_protocol_work_items e
               ON e.agent_id = w.agent_id AND e.work_item_id = w.work_item_id
             WHERE w.state = 'open'
               AND e.source_revision <> w.revision
               AND (?1 IS NULL OR w.agent_id IN (SELECT value FROM json_each(?1)))
               AND NOT EXISTS (
                 SELECT 1 FROM agent_identities i
                 WHERE i.agent_id = w.agent_id AND i.status <> 'active'
               )
             ORDER BY w.agent_id, w.work_item_id",
        )?;
        let rows = statement
            .query_map([recovery_agent_ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, u64>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (agent_id, work_item_id, source_revision, durable_revision) in rows {
            violations.push(StartupRecoveryInvariantViolation {
                agent_id,
                kind: StartupRecoveryInvariantViolationKind::WorkItemSourceRevisionDrift,
                entity_id: work_item_id,
                detail: format!(
                    "source_revision={source_revision} durable_revision={durable_revision}"
                ),
            });
        }
    }

    // 2. Dangling non-terminal turns.
    {
        let mut statement = tx.prepare(
            "SELECT agent_id, turn_id
             FROM turn_records
             WHERE terminal_kind IS NULL
               AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
             ORDER BY agent_id, turn_id",
        )?;
        let rows = statement
            .query_map([recovery_agent_ids_json], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (agent_id, turn_id) in rows {
            violations.push(StartupRecoveryInvariantViolation {
                agent_id,
                kind: StartupRecoveryInvariantViolationKind::DanglingNonTerminalTurn,
                entity_id: turn_id,
                detail: "turn_records.terminal_kind IS NULL after startup recovery".into(),
            });
        }
    }

    // 3. Dangling open execution attempts.
    {
        let mut statement = tx.prepare(
            "SELECT agent_id, attempt_id
             FROM execution_protocol_attempts
             WHERE lifecycle_state = 'open'
               AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
             ORDER BY agent_id, attempt_id",
        )?;
        let rows = statement
            .query_map([recovery_agent_ids_json], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (agent_id, attempt_id) in rows {
            violations.push(StartupRecoveryInvariantViolation {
                agent_id,
                kind: StartupRecoveryInvariantViolationKind::DanglingOpenExecutionAttempt,
                entity_id: attempt_id,
                detail: "execution_protocol_attempts.lifecycle_state='open' after startup recovery"
                    .into(),
            });
        }
    }

    // 4. Dangling active (dequeued) queue claims.
    {
        let mut statement = tx.prepare(
            "SELECT agent_id, message_id
             FROM queue_entries
             WHERE status = 'dequeued'
               AND (?1 IS NULL OR agent_id IN (SELECT value FROM json_each(?1)))
             ORDER BY agent_id, message_id",
        )?;
        let rows = statement
            .query_map([recovery_agent_ids_json], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (agent_id, message_id) in rows {
            violations.push(StartupRecoveryInvariantViolation {
                agent_id,
                kind: StartupRecoveryInvariantViolationKind::DanglingDequeuedQueueClaim,
                entity_id: message_id,
                detail: "queue_entries.status='dequeued' after startup recovery".into(),
            });
        }
    }

    // 5. Interrupted attempts still uniquely paired with a non-interrupted terminal turn (#3607).
    {
        let mut statement = tx.prepare(
            "SELECT a.agent_id, a.attempt_id, MIN(t.turn_id), MIN(t.terminal_kind)
             FROM execution_protocol_attempts a
             JOIN turn_activation_attachments att
               ON att.agent_id = a.agent_id AND att.activation_id = a.attempt_id
             JOIN turn_records t
               ON t.agent_id = att.agent_id AND t.turn_id = att.turn_id
             WHERE a.lifecycle_state = 'interrupted'
               AND (?1 IS NULL OR a.agent_id IN (SELECT value FROM json_each(?1)))
             GROUP BY a.agent_id, a.attempt_id
             HAVING MIN(att.turn_id) = MAX(att.turn_id)
                AND MIN(t.terminal_kind) IS NOT NULL
                AND MIN(t.terminal_kind) <> 'interrupted'
             ORDER BY a.agent_id, a.attempt_id",
        )?;
        let rows = statement
            .query_map([recovery_agent_ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (agent_id, attempt_id, turn_id, terminal_kind) in rows {
            violations.push(StartupRecoveryInvariantViolation {
                agent_id,
                kind: StartupRecoveryInvariantViolationKind::InterruptedAttemptTerminalTurnMismatch,
                entity_id: attempt_id,
                detail: format!("turn_id={turn_id} terminal_kind={terminal_kind}"),
            });
        }
    }

    violations.sort();
    violations.dedup();
    Ok(violations)
}
