use super::*;

impl RuntimeHost {
    pub(crate) async fn spawn_temporary_runtime(
        &self,
        category: &str,
    ) -> Result<(String, RuntimeHandle, JoinHandle<()>)> {
        let host = self.clone();
        let category = category.to_string();
        let request_cancelled = CancellationToken::new();
        let _cancel_on_drop = request_cancelled.clone().drop_guard();
        let pending = self
            .start_runtime_operation(async move {
                host.spawn_temporary_runtime_owned(&category, &request_cancelled)
                    .await
            })?
            .await??;
        let spawned = {
            let operations = self.inner.runtime_operations.lock().unwrap();
            if operations.closing {
                return Err(anyhow::Error::new(RuntimeAdmissionClosed));
            }
            pending
                .spawned
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| anyhow::Error::new(RuntimeAdmissionClosed))?
        };
        Ok(spawned)
    }

    pub(super) async fn spawn_temporary_runtime_owned(
        &self,
        category: &str,
        request_cancelled: &CancellationToken,
    ) -> Result<PendingTemporaryRuntime> {
        let bootstrap_handoff_guard = self
            .wait_for_runtime_operation(request_cancelled, self.inner.bootstrap_handoff_lock.lock())
            .await?;
        let agent_id = match category {
            "run" => ids::runtime_id(TEMP_RUN_AGENT_PREFIX.trim_end_matches('_')),
            other => ids::runtime_id(&format!("{TEMP_AGENT_PREFIX}{other}")),
        };
        self.validate_agent_id(&agent_id)?;
        let (admission_closed, signal) = {
            let mut registry = self
                .wait_for_runtime_operation(request_cancelled, self.inner.runtimes.write())
                .await?;
            if registry.phase != HostRuntimePhase::Open
                || self.inner.runtime_operations.lock().unwrap().closing
                || self.inner.runtime_operations_token.is_cancelled()
                || request_cancelled.is_cancelled()
            {
                return Err(anyhow::Error::new(RuntimeAdmissionClosed));
            }
            registry.ever_activated = true;
            let admission_closed = Arc::new(AtomicBool::new(false));
            let (signal, completed) = ConstructingSlotSignal::new();
            registry.constructing.insert(
                agent_id.clone(),
                ConstructingRuntimeSlot {
                    incarnation: 1,
                    generation: 0,
                    admission_closed: admission_closed.clone(),
                    completed,
                },
            );
            (admission_closed, signal)
        };
        let mut identity = AgentIdentityRecord::new(
            agent_id.clone(),
            AgentKind::Named,
            AgentVisibility::Private,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        identity.durability = Some(AgentDurability::Ephemeral);
        let relations =
            independent_creation_records(&identity, None, AgentCanonicalDurability::Ephemeral);
        if let Err(error) = self
            .runtime_db()
            .agent_identities()
            .create_with_relations(&identity, &relations)
            .and_then(|()| self.cache_agent_identity(&identity))
        {
            self.inner
                .runtimes
                .write()
                .await
                .constructing
                .remove(&agent_id);
            drop(signal);
            return Err(error);
        }
        let constructed = self.construct_runtime_blocking(&agent_id, None, None).await;
        enum TempPostConstruct {
            Failed(anyhow::Error),
            AbortedBeforeStart {
                runtime: RuntimeHandle,
                error: anyhow::Error,
            },
            StartFailed {
                task: JoinHandle<()>,
                error: anyhow::Error,
            },
            Installed {
                runtime: RuntimeHandle,
                runtime_task: JoinHandle<()>,
            },
        }
        let post_construct = {
            let mut registry = self.inner.runtimes.write().await;
            registry.constructing.remove(&agent_id);
            drop(signal);
            match constructed {
                Err(error) => TempPostConstruct::Failed(error),
                Ok((runtime, agent_observation)) => {
                    if registry.phase != HostRuntimePhase::Open
                        || admission_closed.load(Ordering::Acquire)
                        || !self.inner.registry.matches_agent_identity(&identity)
                    {
                        TempPostConstruct::AbortedBeforeStart {
                            runtime,
                            error: anyhow::Error::new(RuntimeAdmissionClosed),
                        }
                    } else {
                        match self.start_constructed_runtime(
                            &agent_id,
                            runtime,
                            None,
                            agent_observation,
                        ) {
                            Err((error, task)) => TempPostConstruct::StartFailed { task, error },
                            Ok((runtime, runtime_task, phase)) => {
                                registry.temporary_runtimes.insert(
                                    agent_id.clone(),
                                    TemporaryRuntimeEntry {
                                        runtime: runtime.clone(),
                                        abort: runtime_task.abort_handle(),
                                        phase,
                                    },
                                );
                                TempPostConstruct::Installed {
                                    runtime,
                                    runtime_task,
                                }
                            }
                        }
                    }
                }
            }
        };
        let (runtime, runtime_task) = match post_construct {
            TempPostConstruct::Failed(error) => {
                drop(bootstrap_handoff_guard);
                if let Err(cleanup_error) = self
                    .archive_temporary_runtime_identity_owned(&agent_id)
                    .await
                {
                    tracing::warn!(agent_id, error = %cleanup_error, "temporary bootstrap identity retirement failed");
                }
                return Err(error);
            }
            TempPostConstruct::AbortedBeforeStart { runtime, error } => {
                drop(bootstrap_handoff_guard);
                runtime
                    .retire_instance_locally("temporary_activation_aborted_before_start")
                    .await;
                let _ = runtime.join_retiring_resources().await;
                if let Err(cleanup_error) = self
                    .archive_temporary_runtime_identity_owned(&agent_id)
                    .await
                {
                    tracing::warn!(agent_id, error = %cleanup_error, "temporary bootstrap identity retirement failed");
                }
                return Err(error);
            }
            TempPostConstruct::StartFailed { task, error } => {
                let _ = task.await;
                drop(bootstrap_handoff_guard);
                if let Err(cleanup_error) = self
                    .archive_temporary_runtime_identity_owned(&agent_id)
                    .await
                {
                    tracing::warn!(agent_id, error = %cleanup_error, "temporary bootstrap identity retirement failed");
                }
                return Err(error);
            }
            TempPostConstruct::Installed {
                runtime,
                runtime_task,
            } => (runtime, runtime_task),
        };
        drop(bootstrap_handoff_guard);
        let spawned = Arc::new(Mutex::new(Some((agent_id, runtime, runtime_task))));
        let (handoff, handed_off) = tokio::sync::oneshot::channel();
        let cleanup_spawned = spawned.clone();
        let host = self.clone();
        // This is a continuation of the admitted construction, so it must be
        // registered even if shutdown has closed admission in the meantime.
        self.inner
            .runtime_operations
            .lock()
            .unwrap()
            .tasks
            .spawn(async move {
                tokio::select! {
                    _ = handed_off => {}
                    _ = host.inner.runtime_operations_token.cancelled() => {}
                }
                let unclaimed = cleanup_spawned.lock().unwrap().take();
                let Some((agent_id, runtime, task)) = unclaimed else {
                    return;
                };
                runtime.retire_instance_locally("cancelled_temporary_runtime_handoff").await;
                task.abort();
                let _ = task.await;
                if let Err(error) = runtime.join_retiring_resources().await {
                    tracing::warn!(agent_id, error = %error, "cancelled temporary runtime drain failed");
                    return;
                }
                if let Err(error) = host.archive_temporary_runtime_identity_owned(&agent_id).await {
                    tracing::warn!(agent_id, error = %error, "cancelled temporary runtime cleanup failed");
                } else {
                    host.inner.runtimes.write().await.temporary_runtimes.remove(&agent_id);
                }
            });
        Ok(PendingTemporaryRuntime {
            spawned,
            _handoff: handoff,
        })
    }

    pub(super) async fn archive_temporary_runtime_identity_owned(
        &self,
        agent_id: &str,
    ) -> Result<()> {
        if !Self::is_temporary_agent_id(agent_id) {
            bail!("agent {agent_id} is not a temporary runtime");
        }
        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let _bootstrap_guard = bootstrap_lock.lock().await;
        let mut reservations = self
            .reserve_agent_mutations(&[agent_id.to_string()])
            .await?;
        let identity = self
            .runtime_db()
            .agent_identities()
            .latest(agent_id)?
            .with_context(|| {
                format!("temporary runtime {agent_id} is missing its host identity")
            })?;
        if identity.status != AgentRegistryStatus::Deleted {
            let mut facts = self.external_identity_facts(&reservations)?;
            let mut acknowledged = false;
            let committed = self
                .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
                    let identity = self
                        .runtime_db()
                        .agent_identities()
                        .tombstone_with_closed_supervision(agent_id)?;
                    for fact in &mut facts {
                        fact.identity = Some(Arc::new(identity.clone()));
                    }
                    acknowledged = true;
                    Ok(((), facts))
                })
                .await;
            if let Err(error) = committed {
                if !acknowledged {
                    return Err(error);
                }
                self.reconcile_external_mutations(&mut reservations).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn cleanup_temporary_runtime(
        &self,
        agent_id: String,
        runtime: RuntimeHandle,
        runtime_task: JoinHandle<()>,
    ) -> Result<()> {
        let host = self.clone();
        self.run_owned_external_mutation(async move {
            let _ = runtime.control(crate::types::ControlAction::Stop).await;
            // The Host also retains this instance until successful cleanup, so
            // Closing can take over if this cleanup is not admitted in time.
            let _ = runtime.request_service_shutdown().await;
            runtime_task.abort();
            let _ = runtime_task.await;
            let producer_exit = runtime.join_retiring_resources_with_process_exit().await?;
            host.archive_temporary_runtime_identity_owned(&agent_id)
                .await?;
            let data_dir = host.agent_data_dir(&agent_id);
            if data_dir.exists() {
                fs::remove_dir_all(&data_dir)?;
            }
            if producer_exit.is_some() {
                host.inner
                    .runtimes
                    .write()
                    .await
                    .temporary_runtimes
                    .remove(&agent_id);
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn create_child_identity(
        &self,
        parent_agent_id: &str,
        task: &TaskRecord,
        template: Option<&str>,
        name: Option<&str>,
        catalog_agent_home: &Path,
    ) -> Result<AgentIdentityRecord> {
        let child_agent_id = ids::runtime_id(SUBAGENT_AGENT_PREFIX.trim_end_matches('_'));
        self.validate_agent_id(&child_agent_id)?;
        let config = self.config();
        let template_home = config
            .user_home_dir
            .as_deref()
            .unwrap_or(config.home_dir.as_path());
        let home_dir = self.agent_data_dir(&child_agent_id);
        let created_home_dir = !home_dir.exists();
        if let Some(template) = template {
            initialize_agent_home_from_template_with_catalog(
                &home_dir,
                template_home,
                catalog_agent_home,
                template,
            )
            .await?;
        } else {
            initialize_agent_home_without_template_with_home(&home_dir, template_home).await?;
        }
        let mut record = AgentIdentityRecord::new(
            child_agent_id,
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(parent_agent_id.to_string()),
            Some(task.id.clone()),
        )
        .with_lineage_parent_agent_id(Some(parent_agent_id.to_string()));
        record.name = name.map(normalize_agent_name).transpose()?;
        record.durability = Some(AgentDurability::Ephemeral);
        let relations = supervised_creation_records(
            &record,
            parent_agent_id,
            &task.id,
            task.effective_work_item_id(),
        );
        if let Err(error) = self
            .runtime_db()
            .agent_identities()
            .create_child_with_active_task_relations(&record, &relations, parent_agent_id, &task.id)
        {
            if created_home_dir {
                if let Err(cleanup_err) = tokio::fs::remove_dir_all(&home_dir).await {
                    tracing::warn!(
                        agent_id = %record.agent_id,
                        path = %home_dir.display(),
                        error = %cleanup_err,
                        "failed to clean up newly created child home after identity creation error"
                    );
                }
            }
            return Err(error);
        }
        self.inner.registry.cache_agent_identity(&record)?;
        Ok(record)
    }

    #[cfg(test)]
    pub(super) async fn archive_private_agent(&self, agent_id: &str) -> Result<()> {
        let host = self.clone();
        let agent_id = agent_id.to_string();
        self.run_owned_external_mutation(async move {
            host.archive_private_agent_owned(&agent_id).await
        })
        .await
    }

    #[cfg(test)]
    async fn archive_private_agent_owned(&self, agent_id: &str) -> Result<()> {
        self.archive_private_agent_owned_with_original(agent_id, None)
            .await
            .map(|_| ())
    }

    pub(super) async fn archive_private_agent_owned_with_original(
        &self,
        agent_id: &str,
        original: Option<&crate::runtime_db::task_stop::TaskStopRecord>,
    ) -> Result<(
        Option<crate::runtime_db::task_stop::PreparedTaskStopChildIdentity>,
        Option<task_stop_worktree_exit::CompleteOriginalChildProducerExit>,
    )> {
        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let bootstrap_guard = bootstrap_lock.lock().await;
        let mut reservations = if let Some(record) = original {
            let child = record
                .intent
                .child
                .as_ref()
                .context("TaskStop original child unavailable")?;
            anyhow::ensure!(
                child.scope.agent_id == agent_id,
                "TaskStop child cleanup address differs"
            );
            self.reserve_mutation_scopes(&[
                (
                    record.intent.task.scope.agent_id.clone(),
                    record.intent.task.scope.identity_incarnation,
                ),
                (
                    child.scope.agent_id.clone(),
                    child.scope.identity_incarnation,
                ),
            ])
            .await?
        } else {
            self.reserve_agent_mutations(&[agent_id.to_string()])
                .await?
        };
        let original_identity = original
            .map(|record| {
                self.runtime_db().transaction(|tx| {
                    crate::runtime_db::task_stop::prepare_task_stop_child_identity_tx(
                        tx, record, false,
                    )
                })
            })
            .transpose()?;
        let identity = if let Some(evidence) = &original_identity {
            Some(evidence.identity.clone())
        } else {
            self.runtime_db().agent_identities().latest(agent_id)?
        };
        let incarnation = identity.as_ref().map_or(1, |identity| identity.incarnation);
        let mut original_tombstone_evidence = None;
        if identity
            .as_ref()
            .is_some_and(|identity| identity.status != AgentRegistryStatus::Deleted)
        {
            // Parent is only a held read dependency; only the child enters the
            // metadata ACK group and receives the child identity candidate.
            let child_index = reservations
                .iter()
                .position(|reservation| {
                    reservation.agent_id() == agent_id
                        && reservation.identity_incarnation() == incarnation
                })
                .context("TaskStop child write reservation missing")?;
            let child_reservations = &mut reservations[child_index..child_index + 1];
            let mut facts = self.external_identity_facts(child_reservations)?;
            let mut acknowledged = false;
            let committed = self
                .commit_external_metadata(child_reservations, ids::audit_event_id(), || {
                    let identity = if let Some(record) = original {
                        let evidence = self.runtime_db().transaction(|tx| {
                            crate::runtime_db::task_stop::tombstone_task_stop_child_tx(tx, record)
                        })?;
                        let identity = evidence.identity.clone();
                        original_tombstone_evidence = Some(evidence);
                        identity
                    } else {
                        self.runtime_db()
                            .agent_identities()
                            .tombstone_with_closed_supervision(agent_id)?
                    };
                    for fact in &mut facts {
                        fact.identity = Some(Arc::new(identity.clone()));
                    }
                    acknowledged = true;
                    Ok(((), facts))
                })
                .await;
            if let Err(error) = committed {
                if !acknowledged {
                    return Err(error);
                }
                self.reconcile_external_mutations(child_reservations)
                    .await?;
            }
        }
        drop(reservations);
        drop(bootstrap_guard);
        let producer_exit = if let Some(record) = original {
            self.drain_original_task_stop_child_producers(
                &record
                    .intent
                    .child
                    .as_ref()
                    .context("TaskStop original child unavailable")?
                    .scope,
            )
            .await?
        } else {
            self.drain_retired_runtime(agent_id, incarnation).await?;
            None
        };
        // Drain without owner/bootstrap locks; then fence this original scope
        // again before touching durable rows or the shared agent home.
        let _cleanup_bootstrap_guard = bootstrap_lock.lock().await;
        let cleanup_reservations = if let Some(record) = original {
            self.reserve_mutation_scopes(&[
                (
                    record.intent.task.scope.agent_id.clone(),
                    record.intent.task.scope.identity_incarnation,
                ),
                (agent_id.to_owned(), incarnation),
            ])
            .await?
        } else {
            self.reserve_mutation_scopes(&[(agent_id.to_owned(), incarnation)])
                .await?
        };
        let _cleanup_reservation = cleanup_reservations
            .iter()
            .find(|reservation| {
                reservation.agent_id() == agent_id
                    && reservation.identity_incarnation() == incarnation
            })
            .context("private archive lost its original identity scope")?;
        // Recheck this original generation after drain, before shared home data.
        let cleanup_original = original
            .map(|record| {
                self.runtime_db().transaction(|tx| {
                    crate::runtime_db::task_stop::prepare_task_stop_child_identity_tx(
                        tx, record, true,
                    )
                })
            })
            .transpose()?;
        // Cancel any active wait conditions before removing the data directory.
        // This produces audit events and avoids orphaned active waits.
        let now = chrono::Utc::now();
        if let Ok(storage) = self.agent_storage(agent_id) {
            if let Ok(active) = storage.active_wait_conditions_for_agent(agent_id) {
                let mut cancelled_ids = Vec::new();
                for condition in active {
                    let mut cancelled = condition.clone();
                    cancelled.status = crate::types::WaitConditionStatus::Cancelled;
                    cancelled.updated_at = now;
                    cancelled.cancelled_at = Some(now);
                    if storage.append_wait_condition(&cancelled).is_ok() {
                        cancelled_ids.push(condition.id);
                    }
                }
                if !cancelled_ids.is_empty() {
                    // Archival observations remain raw in the retiring namespace.
                    let _ = storage.append_event(&crate::types::AuditEvent::legacy(
                        "wait_conditions_cancelled",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "reason": "agent_archived",
                            "wait_condition_ids": cancelled_ids,
                        }),
                    ));
                }
            }
        }
        // Abort pending queue entries to prevent orphaned queued messages
        // that would never be consumed after the agent is removed.
        if let Ok(aborted_count) = self
            .runtime_db()
            .queue_entries()
            .abort_pending_for_agent(agent_id)
        {
            if aborted_count > 0 {
                if let Ok(storage) = self.agent_storage(agent_id) {
                    let _ = storage.append_event(&crate::types::AuditEvent::legacy(
                        "queue_entries_aborted",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "reason": "agent_archived",
                            "count": aborted_count,
                        }),
                    ));
                }
            }
        }

        let data_dir = self.agent_data_dir(agent_id);
        if data_dir.exists() {
            fs::remove_dir_all(&data_dir)?;
        }
        // Preserve this Stop's sealed transition only if the post-drain
        // readback still names that exact identity revision.
        let cleanup_original = match (original, original_tombstone_evidence, cleanup_original) {
            (Some(record), Some(teardown), Some(current))
                if teardown.proves_original_teardown(record, current.identity.revision) =>
            {
                Some(teardown)
            }
            (_, _, current) => current,
        };
        Ok((cleanup_original, producer_exit))
    }

    #[cfg(test)]
    pub(super) async fn stop_private_agent_for_task_stop(
        &self,
        original: Arc<crate::runtime_db::task_stop::TaskStopRecord>,
    ) -> Result<TaskStopChildRetirement> {
        let host = self.clone();
        self.run_owned_external_mutation(async move {
            host.stop_private_agent_for_owned_task_stop_record(original)
                .await
        })
        .await
    }
}
