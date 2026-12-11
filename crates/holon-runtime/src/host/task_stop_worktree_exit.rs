//! Combines actual original child retirement with registered producer exit.
use super::*;
use crate::runtime::RetiredProducerExit;
use crate::runtime_db::{
    input_mutation_receipts::TaskStopReceiptBinding,
    task_stop::{TaskStopChildTarget, TaskStopWorktreeTarget},
};

pub(crate) struct TaskStopWorktreeProducerExit {
    original: TaskStopReceiptBinding,
    original_nonce: String,
    child: TaskStopChildTarget,
    worktree: TaskStopWorktreeTarget,
    original_teardown: Option<OriginalTaskStopChildTeardown>,
    expected: BTreeMap<uuid::Uuid, u64>,
    instances: BTreeMap<uuid::Uuid, RetiredProducerExit>,
}
/// Minted only from this Stop's sealed identity transition, never a readback.
struct OriginalTaskStopChildTeardown {
    identity_revision: u64,
}
impl TaskStopWorktreeProducerExit {
    /// Only the sealed actual Host collector can supply the complete fleet.
    /// There is no constructor accepting a caller-selected Vec of exit caps.
    pub(super) fn from_complete_original_child_drain(
        retired: &TaskStopChildRetirement,
        complete: CompleteOriginalChildProducerExit,
        _ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Result<Option<Self>> {
        let record = &retired.original;
        let Some(child) = record.intent.child.as_ref() else {
            return Ok(None);
        };
        let Some(worktree) = record.intent.worktree.as_ref() else {
            return Ok(None);
        };
        if complete.scope != child.scope || !complete.is_exact_complete() {
            return Ok(None);
        }
        let identity_revision = retired._identity.identity.revision;
        let original_teardown = if retired
            ._identity
            .proves_original_teardown(record, identity_revision)
        {
            Some(OriginalTaskStopChildTeardown { identity_revision })
        } else {
            None
        };
        Ok(Some(Self {
            original: record.receipt_binding(),
            original_nonce: record.prepared.command_nonce().to_owned(),
            child: child.clone(),
            worktree: worktree.clone(),
            original_teardown,
            expected: complete.expected,
            instances: complete.instances,
        }))
    }
    pub(crate) fn proves_original_child_teardown(
        &self,
        record: &crate::runtime_db::task_stop::TaskStopRecord,
        identity_revision: u64,
    ) -> bool {
        self.matches(record)
            && self
                .original_teardown
                .as_ref()
                .is_some_and(|proof| proof.identity_revision == identity_revision)
    }
    pub(crate) fn matches(&self, record: &crate::runtime_db::task_stop::TaskStopRecord) -> bool {
        self.original.scope == record.intent.task.scope
            && self.original.effect_seq == record.effect_seq
            && self.original.intent_digest == record.intent_digest
            && self.original.generation_digest == record.generation_digest
            && self.original.task_ack_digest == record.ack_task_digest
            && self.original_nonce == record.prepared.command_nonce()
            && record.intent.child.as_ref() == Some(&self.child)
            && record.intent.worktree.as_ref() == Some(&self.worktree)
            && !self.expected.is_empty()
            && self.instances.len() == self.expected.len()
            && self.instances.iter().all(|(id, instance)| {
                *id == instance.registry_id()
                    && self.expected.get(id) == Some(&instance.registration_revision())
                    && instance.scope() == &self.child.scope
                    && instance.registered_groups_still_empty()
            })
    }
}

/// Minted only by the actual closed-fleet collection below. No Runtime/body
/// references escape the completed drain, and no raw subset factory exists.
pub(super) struct CompleteOriginalChildProducerExit {
    scope: crate::runtime::resident_input_evidence::InputEvidenceScope,
    expected: BTreeMap<uuid::Uuid, u64>,
    instances: BTreeMap<uuid::Uuid, RetiredProducerExit>,
}
impl CompleteOriginalChildProducerExit {
    fn is_exact_complete(&self) -> bool {
        !self.expected.is_empty()
            && self.instances.len() == self.expected.len()
            && self.instances.iter().all(|(id, exit)| {
                *id == exit.registry_id()
                    && exit.owner_epoch() > 0
                    && exit.scope() == &self.scope
                    && self.expected.get(id) == Some(&exit.registration_revision())
                    && exit.registered_groups_still_empty()
            })
    }
}
struct OriginalChildProcessInstance {
    runtime: RuntimeHandle,
    generation: Option<u64>,
    temporary: bool,
    monitor: Option<(tokio::task::AbortHandle, watch::Receiver<AgentRuntimePhase>)>,
    main_task: Option<JoinHandle<()>>,
}
impl HostRuntimeRegistry {
    pub(super) fn validate_retiring_process_instance_budget(
        &self,
        _agent_id: &str,
        _incarnation: u64,
        _ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Result<()> {
        Ok(())
    }
    // Every release path must preserve an instance whose original registered
    // OS groups remain live/unknown. Reuse the existing unloading inventory.
    pub(super) fn retain_unproved_original_processes(&mut self, entry: &AgentEntry) {
        entry.runtime.close_execution_admission();
        if !entry.runtime.original_registered_groups_quiescent() {
            self.unloading_mutations
                .insert(entry.generation, entry.runtime.clone());
            self.unloading_exits.insert(
                entry.generation,
                (entry.task.abort_handle(), entry.phase.clone()),
            );
        }
    }
}
impl RuntimeHost {
    pub(super) async fn ensure_task_worktree_activation_open(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<()> {
        anyhow::ensure!(
            !self
                .runtime_db()
                .task_worktree_settlements()
                .has_for_activating_child(agent_id, incarnation)
                .await?,
            RuntimeError::policy(
                "task_worktree_settling",
                "one-shot child execution admission is closed for worktree settlement",
            )
        );
        Ok(())
    }

    pub(super) async fn drain_task_worktree_child(
        &self,
        child_id: &str,
        child_incarnation: u64,
    ) -> Result<bool> {
        let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: child_id.to_owned(),
            identity_incarnation: child_incarnation,
        };
        // A constructor that passed admission may still need to register.
        let _activation = self.cold_activation_gate(child_id).lock_owned().await;
        anyhow::ensure!(
            self.runtime_db()
                .task_worktree_settlements()
                .has_for_child(child_id, child_incarnation)?,
            "task worktree drain requires a durable admission fence"
        );
        Ok(self
            .drain_original_child_producers(&scope, true)
            .await?
            .is_some())
    }

    pub(super) fn drain_original_task_stop_child_producers<'a>(
        &'a self,
        scope: &'a crate::runtime::resident_input_evidence::InputEvidenceScope,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Option<CompleteOriginalChildProducerExit>>>
                + Send
                + 'a,
        >,
    > {
        self.drain_original_child_producers(scope, false)
    }

    fn drain_original_child_producers<'a>(
        &'a self,
        scope: &'a crate::runtime::resident_input_evidence::InputEvidenceScope,
        graceful: bool,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Option<CompleteOriginalChildProducerExit>>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let matches = |runtime: &RuntimeHandle| {
                runtime.instance_agent_id() == scope.agent_id
                    && runtime.instance_incarnation() == scope.identity_incarnation
            };
            let (expected, instances) = {
                let mut registry = self.inner.runtimes.write().await;
                let count = registry
                    .agents
                    .get(&scope.agent_id)
                    .filter(|entry| matches(&entry.runtime))
                    .map_or(0, |_| 1usize)
                    .checked_add(
                        registry
                            .unloading_mutations
                            .values()
                            .filter(|runtime| matches(runtime))
                            .count(),
                    )
                    .and_then(|n| {
                        n.checked_add(
                            registry
                                .temporary_runtimes
                                .values()
                                .filter(|entry| matches(&entry.runtime))
                                .count(),
                        )
                    })
                    .context("TaskStop original fleet count overflow")?;
                if count == 0 {
                    return Ok(None);
                }
                let current = if registry
                    .agents
                    .get(&scope.agent_id)
                    .is_some_and(|entry| matches(&entry.runtime))
                {
                    registry.agents.remove(&scope.agent_id)
                } else {
                    None
                };
                let mut main_task = None;
                if let Some(entry) = current {
                    if !graceful {
                        entry.runtime.close_execution_admission();
                    }
                    registry
                        .unloading_mutations
                        .insert(entry.generation, entry.runtime.clone());
                    registry.unloading_exits.insert(
                        entry.generation,
                        (entry.task.abort_handle(), entry.phase.clone()),
                    );
                    main_task = Some((entry.runtime.original_process_registry_id(), entry.task));
                }
                let mut expected = BTreeMap::new();
                let mut instances = BTreeMap::new();
                for (generation, runtime) in registry
                    .unloading_mutations
                    .iter()
                    .filter(|(_, runtime)| matches(runtime))
                {
                    if graceful {
                        runtime.notify_task_worktree_admission_closed();
                    } else {
                        runtime.close_execution_admission();
                    }
                    let id = runtime.original_process_registry_id();
                    expected
                        .entry(id)
                        .or_insert_with(|| runtime.original_process_registration_revision());
                    instances
                        .entry(id)
                        .or_insert_with(|| OriginalChildProcessInstance {
                            runtime: runtime.clone(),
                            generation: Some(*generation),
                            temporary: false,
                            monitor: registry.unloading_exits.get(generation).cloned(),
                            main_task: None,
                        });
                }
                for entry in registry
                    .temporary_runtimes
                    .values()
                    .filter(|entry| matches(&entry.runtime))
                {
                    if graceful {
                        entry.runtime.notify_task_worktree_admission_closed();
                    } else {
                        entry.runtime.close_execution_admission();
                    }
                    let id = entry.runtime.original_process_registry_id();
                    expected
                        .entry(id)
                        .or_insert_with(|| entry.runtime.original_process_registration_revision());
                    instances
                        .entry(id)
                        .or_insert_with(|| OriginalChildProcessInstance {
                            runtime: entry.runtime.clone(),
                            generation: None,
                            temporary: true,
                            monitor: Some((entry.abort.clone(), entry.phase.clone())),
                            main_task: None,
                        });
                }
                if let Some((id, task)) = main_task {
                    instances
                        .get_mut(&id)
                        .context("TaskStop original main instance disappeared")?
                        .main_task = Some(task);
                }
                (expected, instances)
            };
            let mut all_proved = true;
            let mut observations = BTreeMap::new();
            for (id, mut instance) in instances {
                if graceful {
                    let Some((_, phase)) = instance.monitor.as_mut() else {
                        all_proved = false;
                        continue;
                    };
                    let exited = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                        while *phase.borrow_and_update() != AgentRuntimePhase::Terminated {
                            if phase.changed().await.is_err() {
                                return false;
                            }
                        }
                        true
                    })
                    .await
                    .unwrap_or(false);
                    if !exited {
                        all_proved = false;
                        continue;
                    }
                }
                instance
                    .runtime
                    .retire_instance_locally("runtime_unloaded")
                    .await;
                if graceful
                    && tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        instance.runtime.wait_for_closed_execution_leases(),
                    )
                    .await
                    .is_err()
                {
                    all_proved = false;
                    continue;
                }
                let monitor_known = instance.monitor.is_some();
                if let Some((abort, mut phase)) = instance.monitor.take() {
                    if !graceful {
                        abort.abort();
                    }
                    if let Some(task) = instance.main_task.take() {
                        let _ = task.await;
                    } else {
                        while *phase.borrow_and_update() != AgentRuntimePhase::Terminated {
                            if phase.changed().await.is_err() {
                                break;
                            }
                        }
                    }
                    self.acknowledge_registered_loop_exit(&instance.runtime, &abort)
                        .await?;
                }
                let proof = instance
                    .runtime
                    .join_retiring_resources_with_process_exit()
                    .await?;
                let valid = monitor_known
                    && proof.as_ref().is_some_and(|proof| {
                        proof.scope() == scope
                            && proof.registry_id() == id
                            && expected.get(&id) == Some(&proof.registration_revision())
                            && proof.registered_groups_still_empty()
                    });
                if valid {
                    observations.insert(id, proof.expect("validated original instance"));
                    let mut registry = self.inner.runtimes.write().await;
                    if let Some(generation) = instance.generation {
                        if registry
                            .unloading_mutations
                            .get(&generation)
                            .is_some_and(|runtime| runtime.original_process_registry_id() == id)
                        {
                            registry.unloading_mutations.remove(&generation);
                            registry.unloading_exits.remove(&generation);
                        }
                    }
                    if instance.temporary
                        && registry
                            .temporary_runtimes
                            .get(&scope.agent_id)
                            .is_some_and(|entry| entry.runtime.original_process_registry_id() == id)
                    {
                        registry.temporary_runtimes.remove(&scope.agent_id);
                    }
                } else {
                    all_proved = false;
                }
            }
            // TaskStop uses the identity tombstone; completion uses the durable
            // fence and cold-activation gate. In either case recheck the fleet.
            let registry = self.inner.runtimes.read().await;
            let unexpected = registry
                .agents
                .values()
                .map(|entry| &entry.runtime)
                .chain(registry.unloading_mutations.values())
                .chain(
                    registry
                        .temporary_runtimes
                        .values()
                        .map(|entry| &entry.runtime),
                )
                .filter(|runtime| matches(runtime))
                .any(|runtime| {
                    !expected.contains_key(&runtime.original_process_registry_id())
                        || expected.get(&runtime.original_process_registry_id())
                            != Some(&runtime.original_process_registration_revision())
                });
            drop(registry);
            self.notify_runtime_recovery(&scope.agent_id).await;
            if !all_proved || unexpected {
                return Ok(None);
            }
            let complete = CompleteOriginalChildProducerExit {
                scope: scope.clone(),
                expected,
                instances: observations,
            };
            Ok(complete.is_exact_complete().then_some(complete))
        })
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    fn host() -> (tempfile::TempDir, RuntimeHost) {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )
        .unwrap();
        let mut config =
            crate::config::AppConfig::load_with_home(Some(home.path().into())).unwrap();
        config.user_home_dir = Some(home.path().into());
        let host = RuntimeHost::new_with_provider(
            config,
            Arc::new(crate::provider::StubProvider::new("done")),
        )
        .unwrap();
        host.ensure_default_agent_identity().unwrap();
        (home, host)
    }
    async fn loaded(host: &RuntimeHost, id: &str) -> Result<(RuntimeHandle, InputEvidenceScope)> {
        host.create_named_agent(id, None).await?;
        let runtime = host.get_public_agent(id).await?;
        runtime.wait_for_bootstrap().await?;
        let scope = InputEvidenceScope {
            agent_id: id.into(),
            identity_incarnation: runtime.instance_incarnation(),
        };
        Ok((runtime, scope))
    }

    #[tokio::test]
    async fn task_worktree_fence_blocks_new_admission_and_drains_existing_lease() -> Result<()> {
        use crate::runtime_db::task_worktree_settlement::{
            TaskWorktreeIntentWrite, TaskWorktreeSettlementBinding,
        };
        let (_home, host) = host();
        let (runtime, scope) = loaded(&host, "fleet-worktree").await?;
        let lease = runtime.execution_admission_lease()?;
        let binding = TaskWorktreeSettlementBinding {
            parent_id: "parent".into(),
            parent_incarnation: 1,
            task_id: "task-worktree-fleet".into(),
            child_id: scope.agent_id.clone(),
            child_incarnation: scope.identity_incarnation,
            execution_root_id: "root-worktree-fleet".into(),
            nonce: uuid::Uuid::new_v4(),
        };
        assert_eq!(
            host.runtime_db()
                .task_worktree_settlements()
                .write_intent(&binding)?,
            TaskWorktreeIntentWrite::Inserted
        );
        assert!(runtime.execution_admission_lease().is_err());
        let mut drain =
            Box::pin(host.drain_task_worktree_child(&scope.agent_id, scope.identity_incarnation));
        tokio::select! {
            result = &mut drain => panic!("drain returned with an outstanding lease: {result:?}"),
            result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while runtime.accepts_execution_admission() {
                    tokio::task::yield_now().await;
                }
            }) => result?,
        }
        // After closing local admission, a second poll must still not settle.
        // The outstanding pre-fence lease is released only after this check.
        tokio::select! {
            biased;
            result = &mut drain => panic!("drain returned before releasing the lease: {result:?}"),
            _ = std::future::ready(()) => {}
        }
        drop(lease);
        assert!(tokio::time::timeout(std::time::Duration::from_secs(5), drain).await??);
        assert!(host.get_public_agent(&scope.agent_id).await.is_err());
        host.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn actual_host_complete_fleet_rejects_subset_and_changed_registration_revision(
    ) -> Result<()> {
        let (_home, host) = host();
        let (runtime, scope) = loaded(&host, "fleet-exact").await?;
        let id = runtime.original_process_registry_id();
        // Existing agents + unloading inventories may temporarily name one
        // instance twice. They must retain one original UUID, not two epochs.
        {
            let mut registry = host.inner.runtimes.write().await;
            let entry = registry.agents.get(&scope.agent_id).unwrap();
            let (generation, runtime, abort, phase) = (
                entry.generation,
                entry.runtime.clone(),
                entry.task.abort_handle(),
                entry.phase.clone(),
            );
            registry.unloading_mutations.insert(generation, runtime);
            registry.unloading_exits.insert(generation, (abort, phase));
        }
        let mut complete = host
            .drain_original_task_stop_child_producers(&scope)
            .await?
            .expect("actual closed fleet");
        assert_eq!(complete.expected.len(), 1);
        assert_eq!(complete.instances.len(), 1);
        assert!(complete.is_exact_complete());
        let original = complete.instances.remove(&id).unwrap();
        assert!(
            !complete.is_exact_complete(),
            "a supplied partial cap set cannot certify the frozen complete inventory"
        );
        complete.instances.insert(id, original);
        *complete.expected.get_mut(&id).unwrap() += 1;
        assert!(
            !complete.is_exact_complete(),
            "same UUID with a changed producer frontier is not the original set"
        );
        drop(complete);
        host.shutdown().await?;
        Ok(())
    }
    #[tokio::test]
    async fn original_inflight_instance_is_retained_and_only_exact_retry_can_complete() -> Result<()>
    {
        let (_home, host) = host();
        let (runtime, scope) = loaded(&host, "fleet-inflight").await?;
        let id = runtime.original_process_registry_id();
        let original_admission = runtime.execution_admission_lease()?;
        assert!(host
            .drain_original_task_stop_child_producers(&scope)
            .await?
            .is_none());
        assert!(host
            .inner
            .runtimes
            .read()
            .await
            .unloading_mutations
            .values()
            .any(|r| r.original_process_registry_id() == id));
        {
            let mut limits = crate::config::StateMemoryLimits::default();
            limits.record_limit = 1;
            let limited =
                crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(limits)?;
            let registry = host.inner.runtimes.read().await;
            registry.validate_retiring_process_instance_budget(
                &scope.agent_id,
                scope.identity_incarnation,
                &limited,
            )?;
            assert!(
                registry
                    .unloading_mutations
                    .values()
                    .any(|r| r.original_process_registry_id() == id),
                "a structural gate cannot drop old responsibility"
            );
        }
        drop(original_admission);
        let complete = host
            .drain_original_task_stop_child_producers(&scope)
            .await?
            .expect("same original instance is now quiescent");
        assert!(complete.is_exact_complete());
        assert_eq!(complete.expected.len(), 1);
        assert!(complete.expected.contains_key(&id));
        assert!(!host
            .inner
            .runtimes
            .read()
            .await
            .unloading_mutations
            .values()
            .any(|r| r.original_process_registry_id() == id));
        drop(complete);
        host.shutdown().await?;
        Ok(())
    }
    #[tokio::test]
    async fn missing_or_foreign_incarnation_fleet_never_proves_an_empty_child() -> Result<()> {
        let (_home, host) = host();
        let (runtime, scope) = loaded(&host, "fleet-current").await?;
        let foreign = InputEvidenceScope {
            agent_id: scope.agent_id.clone(),
            identity_incarnation: scope.identity_incarnation + 1,
        };
        assert!(host
            .drain_original_task_stop_child_producers(&foreign)
            .await?
            .is_none());
        assert!(host
            .drain_original_task_stop_child_producers(&InputEvidenceScope {
                agent_id: "no-original-runtime".into(),
                identity_incarnation: 1
            })
            .await?
            .is_none());
        assert!(runtime.accepts_execution_admission());
        assert!(host
            .inner
            .runtimes
            .read()
            .await
            .agents
            .contains_key(&scope.agent_id));
        host.shutdown().await?;
        Ok(())
    }
    #[tokio::test]
    async fn ordinary_unload_preserves_unknown_process_instance_in_existing_inventory() -> Result<()>
    {
        let (_home, host) = host();
        let (runtime, scope) = loaded(&host, "fleet-release").await?;
        let id = runtime.original_process_registry_id();
        let admission = runtime.execution_admission_lease()?;
        host.drain_retired_runtime(&scope.agent_id, scope.identity_incarnation)
            .await?;
        assert!(host
            .inner
            .runtimes
            .read()
            .await
            .unloading_mutations
            .values()
            .any(|r| r.original_process_registry_id() == id));
        drop(admission);
        host.drain_retired_runtime(&scope.agent_id, scope.identity_incarnation)
            .await?;
        assert!(!host
            .inner
            .runtimes
            .read()
            .await
            .unloading_mutations
            .values()
            .any(|r| r.original_process_registry_id() == id));
        host.shutdown().await?;
        Ok(())
    }
}
