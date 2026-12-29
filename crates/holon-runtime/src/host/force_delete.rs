//! Host-level orchestration for explicit control-plane force delete (#5575):
//! read-only preview (`--force --dry-run`), live-execution gate, atomic
//! multi-agent barrier/job/audit commit, and durable job-record lookup.

use super::*;
use crate::runtime::force_delete_gate::LiveExecutionGateBlocked;
use crate::runtime_db::force_delete::{
    build_execution_blockers, commit_force_delete_tx, evaluate_force_delete_target_tx,
    preflight_force_delete_admission_tx, validate_force_delete_reason, CommitForceDeleteOutcome,
    CommitForceDeleteParams, ForceDeletePreflightOutcome, ForceDeleteScopeToken,
    ForceDeleteTargetEvaluation,
};
use crate::types::{
    AgentDeletionRecordView, ForceDeleteArchiveDisposition, ForceDeleteDescendantScope,
    ForceDeleteExternalResourceSummary, ForceDeletePendingWorkSummary, ForceDeletePreview,
};

#[derive(Debug, Clone)]
pub struct ForceDeleteSubmitOptions {
    pub expected_incarnation: u64,
    pub reason: String,
    pub confirm: bool,
    pub cascade_supervised_children: bool,
    pub archive: bool,
    pub confirmation_token: Option<String>,
    pub control_principal: String,
    pub declared_caller_agent_id: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ForceDeleteRejection {
    pub code: &'static str,
    pub not_found: bool,
    pub message: String,
    pub next_steps: Vec<String>,
    pub execution_blockers: Vec<crate::types::ForceDeleteExecutionBlocker>,
}

#[cfg(any(test, feature = "http-test-support"))]
impl RuntimeHost {
    /// Arm a one-shot fault that fails `agent_force_delete_audits` insertion
    /// inside the atomic force-delete transaction so tests can prove complete
    /// rollback of identity, job, handoff, and audit rows (#5575).
    pub fn fail_next_force_delete_audit_for_test(&self) {
        self.inner
            .force_delete_fail_audit_once
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl RuntimeHost {
    /// Read-only preview for `holon agent delete <id> --force --dry-run` and
    /// `DELETE /api/control/agents/{agent_id}` with `force=true, dry_run=true` (#5575).
    ///
    /// Performs zero database writes, zero audit writes, zero runtime wakes or
    /// loads, and zero filesystem mutations.
    pub async fn preview_force_delete_agent(
        &self,
        agent_id: &str,
        expected_incarnation: Option<u64>,
        cascade_supervised_children: bool,
        archive_enabled: bool,
    ) -> std::result::Result<ForceDeletePreview, PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let default_agent_id = self.config().default_agent_id.clone();
        let archive_root = self.config().data_dir.join("archives");
        let now = Utc::now();

        let evaluation = self
            .runtime_db()
            .with_read(|connection| {
                let tx = connection.unchecked_transaction()?;
                evaluate_force_delete_target_tx(
                    &tx,
                    agent_id,
                    &default_agent_id,
                    expected_incarnation,
                    cascade_supervised_children,
                    archive_enabled,
                    now,
                )
            })
            .map_err(PublicAgentError::Runtime)?;

        let home_dir = self.agent_data_dir(agent_id);
        let agents_root = self.config().data_dir.join("agents");
        let has_agent_home = home_dir.exists();
        let has_user_deliverables = has_agent_home
            && crate::deletion::ensure_agent_home_deletion_safe(
                &home_dir,
                &agents_root,
                crate::deletion::AgentDeletionPolicy::PreserveProtectedResources,
            )
            .is_err();

        let default_archive = ForceDeleteArchiveDisposition {
            enabled: archive_enabled,
            archive_root: archive_root.clone(),
            has_agent_home,
            has_user_deliverables,
            retry_hint: format!(
                "if archival fails, source files and history stay preserved; retry with: \
                 holon agent delete {agent_id} --resolve retry-archive --expected-incarnation <n> --deletion-id <job>"
            ),
        };
        let default_external = ForceDeleteExternalResourceSummary {
            execution_root_ids: Vec::new(),
            dirty_worktree_policy: "dirty worktrees stay on disk and are tracked via deletion_resources; ambiguous registrations stop in Workspace per #5574 without mutating Git or disk".into(),
            query_path: "holon agent deletions --resources".into(),
        };

        match evaluation {
            ForceDeleteTargetEvaluation::NotFound => Err(PublicAgentError::NotFound {
                agent_id: agent_id.to_owned(),
            }),
            ForceDeleteTargetEvaluation::NotApplicable {
                identity,
                reason_code,
                message,
                next_steps,
            } => Ok(ForceDeletePreview {
                agent_id: agent_id.to_owned(),
                incarnation: identity.as_ref().map_or(0, |i| i.incarnation),
                identity_status: identity
                    .as_ref()
                    .map_or(AgentRegistryStatus::Active, |i| i.status),
                eligible: false,
                verdict: "not_applicable".into(),
                reason_code: reason_code.into(),
                message,
                confirmation_token: None,
                execution_blockers: Vec::new(),
                pending_work: ForceDeletePendingWorkSummary::default(),
                descendants: ForceDeleteDescendantScope {
                    cascade_supervised_children,
                    ..Default::default()
                },
                archive: default_archive,
                external_resources: default_external,
                existing_job: None,
                next_steps,
            }),
            ForceDeleteTargetEvaluation::StaleIncarnation { identity, message } => {
                Ok(ForceDeletePreview {
                    agent_id: agent_id.to_owned(),
                    incarnation: identity.incarnation,
                    identity_status: identity.status,
                    eligible: false,
                    verdict: "stale_incarnation".into(),
                    reason_code: "force_delete_stale_incarnation".into(),
                    message,
                    confirmation_token: None,
                    execution_blockers: Vec::new(),
                    pending_work: ForceDeletePendingWorkSummary::default(),
                    descendants: ForceDeleteDescendantScope {
                        cascade_supervised_children,
                        ..Default::default()
                    },
                    archive: default_archive,
                    external_resources: default_external,
                    existing_job: None,
                    next_steps: vec![format!(
                        "re-run read-only preview with current incarnation {}: holon agent delete {agent_id} --force --dry-run",
                        identity.incarnation
                    )],
                })
            }
            ForceDeleteTargetEvaluation::ExistingMatchingForceJob { identity, job } => {
                Ok(ForceDeletePreview {
                    agent_id: agent_id.to_owned(),
                    incarnation: identity.incarnation,
                    identity_status: identity.status,
                    eligible: true,
                    verdict: "existing_job".into(),
                    reason_code: "existing_force_delete_job".into(),
                    message: format!(
                        "matching force-delete job {} already exists (status={:?}, phase={:?}); replaying the same request returns it idempotently",
                        job.deletion_id, job.status, job.phase
                    ),
                    confirmation_token: None,
                    execution_blockers: Vec::new(),
                    pending_work: ForceDeletePendingWorkSummary::default(),
                    descendants: ForceDeleteDescendantScope {
                        cascade_supervised_children,
                        ..Default::default()
                    },
                    archive: default_archive,
                    external_resources: default_external,
                    existing_job: Some(job.clone()),
                    next_steps: vec![format!(
                        "inspect job progress: holon agent deletions --deletion-id {}",
                        job.deletion_id
                    )],
                })
            }
            ForceDeleteTargetEvaluation::ExistingConflictingJob {
                identity,
                job,
                message,
                next_steps,
            } => Ok(ForceDeletePreview {
                agent_id: agent_id.to_owned(),
                incarnation: identity.incarnation,
                identity_status: identity.status,
                eligible: false,
                verdict: "existing_job_conflict".into(),
                reason_code: "force_delete_existing_job_conflict".into(),
                message,
                confirmation_token: None,
                execution_blockers: Vec::new(),
                pending_work: ForceDeletePendingWorkSummary::default(),
                descendants: ForceDeleteDescendantScope {
                    cascade_supervised_children,
                    ..Default::default()
                },
                archive: default_archive,
                external_resources: default_external,
                existing_job: Some(job),
                next_steps,
            }),
            ForceDeleteTargetEvaluation::Evaluated {
                mut target,
                direct_supervised_children,
                mut affected_descendants,
                scope_token,
            } => {
                let mut execution_blockers = Vec::new();
                let mut unabortable_live_mutex = false;
                let target_live = match self
                    .loaded_runtime_for_force_delete(&target.identity.agent_id)
                    .await
                {
                    Some(rt) => rt.peek_force_delete_live_execution(&mut target.execution).await,
                    None => None,
                };
                if target_live.as_ref().is_some_and(|l| {
                    matches!(
                        l.exiting_or_in_flight,
                        Some("resource_refresh_exit_pending" | "in_flight_admission" | "runtime_exiting")
                    ) && l.run_id.is_none()
                }) {
                    unabortable_live_mutex = true;
                }
                execution_blockers.extend(build_execution_blockers(
                    &target.execution,
                    target_live.as_ref(),
                ));
                for desc in &mut affected_descendants {
                    if desc.preserve_existing_in_flight_job.is_some() {
                        continue;
                    }
                    let desc_live = match self
                        .loaded_runtime_for_force_delete(&desc.identity.agent_id)
                        .await
                    {
                        Some(rt) => rt.peek_force_delete_live_execution(&mut desc.execution).await,
                        None => None,
                    };
                    if desc_live.as_ref().is_some_and(|l| {
                        matches!(
                            l.exiting_or_in_flight,
                            Some("resource_refresh_exit_pending" | "in_flight_admission" | "runtime_exiting")
                        ) && l.run_id.is_none()
                    }) {
                        unabortable_live_mutex = true;
                    }
                    execution_blockers.extend(build_execution_blockers(
                        &desc.execution,
                        desc_live.as_ref(),
                    ));
                }

                let blocking_descendants = if !cascade_supervised_children {
                    direct_supervised_children.clone()
                } else {
                    Vec::new()
                };
                let affected_descendant_targets: Vec<_> = affected_descendants
                    .iter()
                    .map(|d| crate::types::ForceDeleteScopeTarget {
                        agent_id: d.identity.agent_id.clone(),
                        incarnation: d.identity.incarnation,
                    })
                    .collect();

                let external_resources = ForceDeleteExternalResourceSummary {
                    execution_root_ids: scope_token.external_root_ids.clone(),
                    dirty_worktree_policy: default_external.dirty_worktree_policy,
                    query_path: default_external.query_path,
                };
                let descendants_scope = ForceDeleteDescendantScope {
                    cascade_supervised_children,
                    direct_supervised_children,
                    affected_descendants: affected_descendant_targets,
                    blocking_descendants: blocking_descendants.clone(),
                    next_step: (!blocking_descendants.is_empty()).then(|| {
                        format!(
                            "handle supervised children individually first, or re-preview with cascade: \
                             holon agent delete {agent_id} --force --cascade-supervised-children --dry-run"
                        )
                    }),
                };

                let (eligible, verdict, reason_code, message, confirmation_token, next_steps) =
                    if !blocking_descendants.is_empty() {
                        let names: Vec<String> = blocking_descendants
                            .iter()
                            .map(|c| format!("{}@{}", c.agent_id, c.incarnation))
                            .collect();
                        (
                            false,
                            "blocked_descendants".to_owned(),
                            "force_delete_blocked_descendants".to_owned(),
                            format!(
                                "target has actively supervised children ({}); pass --cascade-supervised-children after re-previewing or handle them first",
                                names.join(", ")
                            ),
                            None,
                            vec![descendants_scope.next_step.clone().unwrap_or_default()],
                        )
                    } else if unabortable_live_mutex {
                        let steps: Vec<String> = execution_blockers
                            .iter()
                            .flat_map(|b| b.recovery_steps.iter().cloned())
                            .collect();
                        let summary = execution_blockers
                            .iter()
                            .map(|b| b.message.as_str())
                            .collect::<Vec<_>>()
                            .join("; ");
                        (
                            false,
                            "blocked_active_execution".to_owned(),
                            "force_delete_active_execution".to_owned(),
                            summary,
                            None,
                            steps,
                        )
                    } else {
                        let token = scope_token
                            .encode()
                            .map_err(PublicAgentError::Runtime)?;
                        let cascade_flag = if cascade_supervised_children {
                            " --cascade-supervised-children"
                        } else {
                            ""
                        };
                        let no_archive_flag = if !archive_enabled { " --no-archive" } else { "" };
                        (
                            true,
                            "eligible".to_owned(),
                            "eligible".to_owned(),
                            format!(
                                "target {} (incarnation {}) is eligible for explicit force delete",
                                target.identity.agent_id, target.identity.incarnation
                            ),
                            Some(token.clone()),
                            vec![
                                format!(
                                    "interactive: holon agent delete {agent_id} --force{cascade_flag}{no_archive_flag} --reason \"<reason>\""
                                ),
                                format!(
                                    "non-interactive: holon agent delete {agent_id} --force{cascade_flag}{no_archive_flag} --expected-incarnation {} --yes --reason \"<reason>\" --confirmation-token {token}",
                                    target.identity.incarnation
                                ),
                            ],
                        )
                    };

                Ok(ForceDeletePreview {
                    agent_id: target.identity.agent_id,
                    incarnation: target.identity.incarnation,
                    identity_status: target.identity.status,
                    eligible,
                    verdict,
                    reason_code,
                    message,
                    confirmation_token,
                    execution_blockers,
                    pending_work: target.pending_work,
                    descendants: descendants_scope,
                    archive: default_archive,
                    external_resources,
                    existing_job: target.existing_stopped_job,
                    next_steps,
                })
            }
        }
    }

    /// Execute explicit control-plane force delete for a currently supervised
    /// private ephemeral child (#5575).
    ///
    /// Re-verifies target, incarnation, supervision, scope, confirmation token,
    /// and live+durable execution facts under bootstrap/mutation/runtime locks;
    /// atomically commits deletion barrier, job(s), handoff(s), and durable
    /// `agent_force_delete_requested` audit record(s); or rolls back completely
    /// with zero partial deletion.
    pub async fn begin_force_delete_agent(
        &self,
        agent_id: &str,
        options: ForceDeleteSubmitOptions,
    ) -> std::result::Result<(AgentIdentityRecord, AgentDeletionJob, bool), PublicAgentError> {
        let host = self.clone();
        let agent_id = agent_id.to_owned();
        self.run_owned_external_mutation(async move {
            Ok(host
                .begin_force_delete_agent_owned(&agent_id, options)
                .await)
        })
        .await
        .map_err(PublicAgentError::Runtime)?
    }

    async fn begin_force_delete_agent_owned(
        &self,
        agent_id: &str,
        options: ForceDeleteSubmitOptions,
    ) -> std::result::Result<(AgentIdentityRecord, AgentDeletionJob, bool), PublicAgentError> {
        let forbidden = |reason: String| PublicAgentError::DeleteForbidden {
            agent_id: agent_id.to_owned(),
            reason,
        };
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        if !options.confirm {
            return Err(forbidden(
                "force_delete_confirmation_required: force delete requires explicit confirm=true (or interactive confirmation / --yes in CLI)"
                    .into(),
            ));
        }
        let reason = validate_force_delete_reason(Some(&options.reason))
            .map_err(|err| forbidden(format!("force_delete_reason_required: {err:#}")))?;
        let parsed_token = options
            .confirmation_token
            .as_deref()
            .map(ForceDeleteScopeToken::decode)
            .transpose()
            .map_err(|err| forbidden(format!("{err:#}")))?;

        // Pre-discover candidate agent IDs so we lock bootstrap & mutation scopes
        // in deterministic sorted order.
        let default_agent_id = self.config().default_agent_id.clone();
        let scope_ids: Vec<(String, u64)> = self
            .runtime_db()
            .with_read(|connection| {
                let tx = connection.unchecked_transaction()?;
                let eval = evaluate_force_delete_target_tx(
                    &tx,
                    agent_id,
                    &default_agent_id,
                    Some(options.expected_incarnation),
                    options.cascade_supervised_children,
                    options.archive,
                    Utc::now(),
                )?;
                let mut scopes = vec![(agent_id.to_owned(), options.expected_incarnation)];
                if let ForceDeleteTargetEvaluation::Evaluated {
                    affected_descendants,
                    ..
                } = eval
                {
                    for desc in affected_descendants {
                        scopes.push((desc.identity.agent_id, desc.identity.incarnation));
                    }
                }
                scopes.sort();
                scopes.dedup();
                Ok(scopes)
            })
            .map_err(PublicAgentError::Runtime)?;

        // Acquire per-agent bootstrap locks in sorted order to avoid deadlock.
        let mut bootstrap_guards = Vec::with_capacity(scope_ids.len());
        for (id, _) in &scope_ids {
            let lock = self.agent_bootstrap_lock(id);
            bootstrap_guards.push(lock.lock_owned().await);
        }

        // Re-check if any cascaded descendant appeared or reincarnated before locking;
        // if so, reject cleanly and require re-preview so locks always cover 100% of scope.
        // Non-`Evaluated` rejections fall through to the under-lock preflight so their
        // exact conflict/eligibility error code is returned without aborting any run.
        if options.cascade_supervised_children {
            let latest_scopes: Option<Vec<(String, u64)>> = self
                .runtime_db()
                .with_read(|connection| {
                    let tx = connection.unchecked_transaction()?;
                    let eval = evaluate_force_delete_target_tx(
                        &tx,
                        agent_id,
                        &default_agent_id,
                        Some(options.expected_incarnation),
                        true,
                        options.archive,
                        Utc::now(),
                    )?;
                    let ForceDeleteTargetEvaluation::Evaluated {
                        affected_descendants,
                        ..
                    } = eval
                    else {
                        return Ok(None);
                    };
                    let mut scopes = vec![(agent_id.to_owned(), options.expected_incarnation)];
                    for desc in affected_descendants {
                        scopes.push((desc.identity.agent_id, desc.identity.incarnation));
                    }
                    scopes.sort();
                    scopes.dedup();
                    Ok(Some(scopes))
                })
                .map_err(PublicAgentError::Runtime)?;
            if let Some(latest_scopes) = latest_scopes {
                if latest_scopes != scope_ids {
                    return Err(forbidden(
                        "force_delete_scope_changed: supervised descendant set or incarnation changed before admission lock completed; re-run --force --dry-run and confirm again".into(),
                    ));
                }
            }
        }

        // Under-lock preflight BEFORE waiting on `MutationOwner` reservations or
        // aborting any live run: verify target existence/eligibility, existing-job
        // conflicts, cascade requirements, and `confirmation_token` scope so
        // rejected requests never block on or stop active turns.
        let preflight = self
            .runtime_db()
            .with_read(|connection| {
                let tx = connection.unchecked_transaction()?;
                preflight_force_delete_admission_tx(
                    &tx,
                    agent_id,
                    &default_agent_id,
                    options.expected_incarnation,
                    options.cascade_supervised_children,
                    options.archive,
                    parsed_token.as_ref(),
                    Utc::now(),
                )
            })
            .map_err(PublicAgentError::Runtime)?;

        let mut confirmed_facts = match preflight {
            ForceDeletePreflightOutcome::ExistingMatchingJob { identity, job } => {
                return Ok((identity, job, false));
            }
            ForceDeletePreflightOutcome::Rejected {
                code,
                not_found,
                message,
                next_steps,
            } => {
                if not_found {
                    return Err(PublicAgentError::NotFound {
                        agent_id: agent_id.to_owned(),
                    });
                }
                let suffix = if next_steps.is_empty() {
                    String::new()
                } else {
                    format!(" | next steps: {}", next_steps.join("; "))
                };
                return Err(forbidden(format!("{code}: {message}{suffix}")));
            }
            ForceDeletePreflightOutcome::Confirmed {
                target,
                affected_descendants,
            } => {
                let mut all = Vec::with_capacity(1 + affected_descendants.len());
                all.push(target);
                for desc in affected_descendants {
                    if desc.preserve_existing_in_flight_job.is_none() {
                        all.push(desc);
                    }
                }
                all.sort_by(|a, b| a.identity.agent_id.cmp(&b.identity.agent_id));
                all
            }
        };

        for facts_entry in &confirmed_facts {
            if scope_ids
                .binary_search(&(
                    facts_entry.identity.agent_id.clone(),
                    facts_entry.identity.incarnation,
                ))
                .is_err()
            {
                return Err(forbidden(
                    "force_delete_scope_changed: supervised descendant set or incarnation changed before admission lock completed; re-run --force --dry-run and confirm again".into(),
                ));
            }
        }

        // Pre-check non-abortable live execution blockers across the confirmed
        // scope before sending `StopAfterAbort` to any loaded runtime.
        let mut pre_abort_runtimes = Vec::new();
        let mut pre_abort_blockers = Vec::new();
        for facts_entry in &mut confirmed_facts {
            let id = facts_entry.identity.agent_id.clone();
            if let Some(runtime) = self.loaded_runtime_for_force_delete(&id).await {
                if let Some(live) = runtime
                    .peek_force_delete_live_execution(&mut facts_entry.execution)
                    .await
                {
                    let non_abortable = !live.live_task_ids.is_empty()
                        || live.exiting_or_in_flight == Some("runtime_exiting")
                        || (matches!(
                            live.exiting_or_in_flight,
                            Some("resource_refresh_exit_pending" | "in_flight_admission")
                        ) && live.run_id.is_none());
                    if non_abortable {
                        pre_abort_blockers.extend(build_execution_blockers(
                            &facts_entry.execution,
                            Some(&live),
                        ));
                    }
                }
                pre_abort_runtimes.push(runtime);
            }
        }
        if !pre_abort_blockers.is_empty() {
            let details = pre_abort_blockers
                .iter()
                .map(|b| format!("{} [steps: {}]", b.message, b.recovery_steps.join(" -> ")))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(forbidden(format!(
                "force_delete_active_execution: {details}"
            )));
        }

        // Only abort active LLM runs on the validated, token-confirmed scope.
        // Aborting releases each active turn's `MutationOwner` so the subsequent
        // reservation acquisition cannot deadlock on an active provider call.
        for runtime in &pre_abort_runtimes {
            runtime.abort_live_run_for_force_delete().await;
        }

        let mut mutation_scope_ids: Vec<(String, u64)> = confirmed_facts
            .iter()
            .map(|f| (f.identity.agent_id.clone(), f.identity.incarnation))
            .collect();
        mutation_scope_ids.sort();
        mutation_scope_ids.dedup();

        let mut reservations = if mutation_scope_ids.is_empty() {
            Vec::new()
        } else {
            self.reserve_mutation_scopes(&mutation_scope_ids)
                .await
                .map_err(PublicAgentError::Runtime)?
        };
        let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;

        let mut loaded_runtimes = Vec::new();
        for (id, _) in &mutation_scope_ids {
            if let Some(runtime) = self.loaded_runtime_for_force_delete(id).await {
                loaded_runtimes.push((id.clone(), runtime));
            }
        }

        let archive_root = self.config().data_dir.join("archives");
        #[cfg(any(test, feature = "http-test-support"))]
        let fail_audit_persistence = self
            .inner
            .force_delete_fail_audit_once
            .swap(false, std::sync::atomic::Ordering::SeqCst);

        let mut facts = self
            .external_identity_facts(&reservations)
            .map_err(PublicAgentError::Runtime)?;

        let commit_result = RuntimeHandle::admit_force_delete_reserved_many(&loaded_runtimes, |commands| {
            let run_sql = || -> Result<(AgentIdentityRecord, AgentDeletionJob, bool, Vec<AgentIdentityRecord>)> {
                self.runtime_db().transaction(|tx| {
                    let outcome = commit_force_delete_tx(
                        tx,
                        &CommitForceDeleteParams {
                            commands: &commands,
                            agent_id,
                            default_agent_id: &default_agent_id,
                            expected_incarnation: options.expected_incarnation,
                            cascade_supervised_children: options.cascade_supervised_children,
                            archive_enabled: options.archive,
                            archive_root: &archive_root,
                            control_principal: &options.control_principal,
                            declared_caller_agent_id: options.declared_caller_agent_id.as_deref(),
                            reason: &reason,
                            confirmation_token: parsed_token.as_ref(),
                            #[cfg(any(test, feature = "http-test-support"))]
                            fail_audit_persistence,
                        },
                    )?;
                    match outcome {
                        CommitForceDeleteOutcome::Committed {
                            target_identity,
                            target_job,
                            created,
                            fenced_identities,
                            ..
                        } => {
                            if created
                                && fenced_identities.iter().any(|identity| {
                                    mutation_scope_ids
                                        .binary_search(&(
                                            identity.agent_id.clone(),
                                            identity.incarnation,
                                        ))
                                        .is_err()
                                })
                            {
                                return Err(anyhow::Error::new(ForceDeleteRejection {
                                    code: "force_delete_scope_changed",
                                    not_found: false,
                                    message: "supervised descendant set or incarnation changed before commit; re-run --force --dry-run and confirm again".into(),
                                    next_steps: Vec::new(),
                                    execution_blockers: Vec::new(),
                                }));
                            }
                            Ok((target_identity, target_job, created, fenced_identities))
                        }
                        CommitForceDeleteOutcome::Rejected {
                            code,
                            not_found,
                            message,
                            next_steps,
                            execution_blockers,
                        } => Err(anyhow::Error::new(ForceDeleteRejection {
                            code,
                            not_found,
                            message,
                            next_steps,
                            execution_blockers,
                        })),
                    }
                })
            };

            let committed = if reservations.is_empty() {
                run_sql()
            } else {
                self.acknowledge_external_metadata(&mut reservations, ids::audit_event_id(), || {
                    let committed = run_sql()?;
                    for identity in &committed.3 {
                        for fact in &mut facts {
                            if fact
                                .identity
                                .as_ref()
                                .is_some_and(|existing| existing.agent_id == identity.agent_id)
                            {
                                fact.identity = Some(Arc::new(identity.clone()));
                            }
                        }
                    }
                    Ok((committed, facts))
                })
            }?;
            if committed.2 && !commands.is_empty() {
                // Only signal the original monitor after the entire scope committed.
                let mut retained = self.inner.deletion_commands.lock().expect("deletion commands poisoned");
                for command in commands.into_values() {
                    command.stop();
                    retained.insert(command.lease_id().to_owned(),command);
                }
            }
            Ok(committed)
        })
        .await;

        let (target_identity, target_job, created, _) = match commit_result {
            Ok(committed) => {
                self.runtime_db()
                    .evidence_cache()
                    .evict_agent(&committed.0.agent_id);
                for identity in &committed.3 {
                    self.runtime_db()
                        .evidence_cache()
                        .evict_agent(&identity.agent_id);
                }
                committed
            }
            Err(error) => {
                if let Some(rejection) = error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<ForceDeleteRejection>())
                {
                    if rejection.not_found {
                        return Err(PublicAgentError::NotFound {
                            agent_id: agent_id.to_owned(),
                        });
                    }
                    let suffix = if rejection.next_steps.is_empty() {
                        String::new()
                    } else {
                        format!(" | next steps: {}", rejection.next_steps.join("; "))
                    };
                    return Err(forbidden(format!(
                        "{}: {}{}",
                        rejection.code, rejection.message, suffix
                    )));
                }
                if let Some(blocked) = error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<LiveExecutionGateBlocked>())
                {
                    let durable = crate::runtime_db::force_delete::DurableExecutionFacts {
                        stale_projection: false,
                        agent_id: blocked.agent_id.clone(),
                        incarnation: scope_ids
                            .iter()
                            .find(|(id, _)| id == &blocked.agent_id)
                            .map_or(options.expected_incarnation, |(_, inc)| *inc),
                        status_running: blocked.snapshot.exiting_or_in_flight
                            == Some("live_execution"),
                        current_run_id: blocked.snapshot.run_id.clone(),
                        current_turn_id: blocked.snapshot.turn_id.clone(),
                        has_execution_binding: false,
                        open_turn_ids: Vec::new(),
                        open_attempt_ids: Vec::new(),
                        active_command_tasks: Vec::new(),
                    };
                    let blockers = build_execution_blockers(&durable, Some(&blocked.snapshot));
                    let details = blockers
                        .iter()
                        .map(|b| {
                            format!("{} [steps: {}]", b.message, b.recovery_steps.join(" -> "))
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    return Err(forbidden(format!(
                        "force_delete_active_execution: {details}"
                    )));
                }
                return Err(PublicAgentError::Runtime(error));
            }
        };

        drop(_home_guard);
        if !reservations.is_empty() {
            self.reconcile_external_mutations(&mut reservations)
                .await
                .map_err(PublicAgentError::Runtime)?;
        }
        drop(reservations);
        drop(bootstrap_guards);

        if created {
            // Only the coordinator may turn accepted fencing into completed deletion.
            self.notify_deletion_coordinator();
        }
        Ok((target_identity, target_job, created))
    }

    async fn loaded_runtime_for_force_delete(&self, agent_id: &str) -> Option<RuntimeHandle> {
        let registry = self.inner.runtimes.read().await;
        registry
            .agents
            .get(agent_id)
            .filter(|entry| !entry.task.is_finished())
            .map(|entry| entry.runtime.clone())
    }

    /// Read a durable deletion record (including `agent_force_delete_requested`
    /// audit, linked terminal status, recovery decisions, and resource counts)
    /// by `deletion_id` (#5575).
    pub fn operator_agent_deletion_record(
        &self,
        deletion_id: &str,
    ) -> std::result::Result<Option<AgentDeletionRecordView>, PublicAgentError> {
        let mut record = self
            .runtime_db()
            .agent_deletions()
            .record_by_deletion_id(deletion_id)
            .map_err(PublicAgentError::Runtime)?;
        if let Some(ref mut view) = record {
            view.resources = self
                .runtime_db()
                .deletion_resource_counts(deletion_id)
                .map_err(PublicAgentError::Runtime)?;
        }
        Ok(record)
    }
}
