use super::*;
use crate::types::{AgentCleanupPreflight, AgentCleanupPreflightVerdict};

#[cfg(any(test, feature = "http-test-support"))]
#[derive(Default)]
struct SyncGate {
    reached: tokio::sync::Notify,
    released: std::sync::Mutex<bool>,
    condvar: std::sync::Condvar,
}

#[cfg(any(test, feature = "http-test-support"))]
impl SyncGate {
    fn wait_sync(&self) {
        self.reached.notify_one();
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.condvar.wait(released).unwrap();
        }
    }

    async fn wait_reached(&self) {
        self.reached.notified().await;
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.condvar.notify_all();
    }
}

#[cfg(any(test, feature = "http-test-support"))]
#[derive(Default)]
struct AsyncGate {
    reached: tokio::sync::Notify,
    released: std::sync::atomic::AtomicBool,
    release: tokio::sync::Notify,
}

#[cfg(any(test, feature = "http-test-support"))]
impl AsyncGate {
    async fn wait_async(&self) {
        self.reached.notify_one();
        while !self.released.load(std::sync::atomic::Ordering::SeqCst) {
            self.release.notified().await;
        }
    }

    async fn wait_reached(&self) {
        self.reached.notified().await;
    }

    fn release(&self) {
        self.released
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.release.notify_waiters();
    }
}

#[cfg(any(test, feature = "http-test-support"))]
pub struct ParentDeletionAdmissionHook {
    before_sql: Option<SyncGate>,
    after_ack: Option<AsyncGate>,
    pub(super) fail_sql_indeterminate: bool,
}

#[cfg(any(test, feature = "http-test-support"))]
impl ParentDeletionAdmissionHook {
    pub fn pause_before_sql_and_after_ack() -> Arc<Self> {
        Arc::new(Self {
            before_sql: Some(SyncGate::default()),
            after_ack: Some(AsyncGate::default()),
            fail_sql_indeterminate: false,
        })
    }

    pub fn fail_indeterminate() -> Arc<Self> {
        Arc::new(Self {
            before_sql: None,
            after_ack: None,
            fail_sql_indeterminate: true,
        })
    }

    pub(super) fn pause_before_sql(&self) {
        if let Some(gate) = &self.before_sql {
            gate.wait_sync();
        }
    }

    pub(super) async fn pause_after_ack(&self) {
        if let Some(gate) = &self.after_ack {
            gate.wait_async().await;
        }
    }

    pub async fn wait_before_sql(&self) {
        if let Some(gate) = &self.before_sql {
            gate.wait_reached().await;
        }
    }

    pub fn release_before_sql(&self) {
        if let Some(gate) = &self.before_sql {
            gate.release();
        }
    }

    pub async fn wait_after_ack(&self) {
        if let Some(gate) = &self.after_ack {
            gate.wait_reached().await;
        }
    }

    pub fn release_after_ack(&self) {
        if let Some(gate) = &self.after_ack {
            gate.release();
        }
    }
}

#[cfg(any(test, feature = "http-test-support"))]
impl Drop for ParentDeletionAdmissionHook {
    fn drop(&mut self) {
        self.release_before_sql();
        self.release_after_ack();
    }
}

#[cfg(any(test, feature = "http-test-support"))]
impl RuntimeHost {
    pub fn install_parent_deletion_admission_hook_for_test(
        &self,
        hook: Arc<ParentDeletionAdmissionHook>,
    ) {
        *self.inner.parent_deletion_admission_hook.lock().unwrap() = Some(hook);
    }
}

impl RuntimeHost {
    /// Signal the deletion coordinator to stop.
    pub async fn shutdown_daemon_deletion_coordinator(&self) {
        self.inner.daemon_deletion_token.cancel();
        let handle = self.inner.daemon_deletion_handle.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Read-only preflight for explicit safe cleanup from the `DeleteAgent` tool
    /// (#5526). Validates caller liveness, incarnation, and `AgentCreation`
    /// capability before inspecting the target, and never writes, fences, or
    /// wakes the target runtime.
    pub(crate) async fn preflight_agent_cleanup_for_agent(
        &self,
        caller: &RuntimeHandle,
        agent_id: &str,
        expected_incarnation: u64,
    ) -> Result<AgentCleanupPreflight> {
        let caller_agent_id = caller.agent_state().await?.id;
        let caller_incarnation = caller.instance_incarnation();
        self.runtime_db().with_read(|connection| {
            let tx = connection.unchecked_transaction()?;
            crate::runtime_db::safe_cleanup::validate_agent_cleanup_caller_tx(
                &tx,
                &caller_agent_id,
                caller_incarnation,
            )
        })?;
        self.validate_agent_id(agent_id)?;
        self.preflight_safe_cleanup_target(agent_id, expected_incarnation, Some(&caller_agent_id))
            .await
    }

    /// Read-only preflight for explicit safe cleanup from the control plane
    /// (CLI/HTTP) (#5526). Shares the exact runtime target judgment with
    /// `DeleteAgent(dry_run=true)` and never writes, fences, or wakes.
    pub async fn preflight_control_plane_agent_cleanup(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
    ) -> std::result::Result<AgentCleanupPreflight, PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        self.preflight_safe_cleanup_target(agent_id, expected_incarnation, None)
            .await
            .map_err(PublicAgentError::Runtime)
    }

    async fn preflight_safe_cleanup_target(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
        caller_self_agent_id: Option<&str>,
    ) -> Result<AgentCleanupPreflight> {
        let default_agent_id = self.config().default_agent_id.clone();
        let evaluation = self.runtime_db().with_read(|connection| {
            let tx = connection.unchecked_transaction()?;
            crate::runtime_db::safe_cleanup::evaluate_safe_cleanup_tx(
                &tx,
                agent_id,
                expected_incarnation,
                Some(&default_agent_id),
                caller_self_agent_id,
            )
        })?;
        match evaluation {
            crate::runtime_db::safe_cleanup::SafeCleanupEvaluation::ExistingJob(job) => {
                let resources = self
                    .runtime_db()
                    .deletion_resource_counts(&job.deletion_id)?;
                let mut preflight =
                    crate::runtime_db::safe_cleanup::SafeCleanupEvaluation::ExistingJob(job)
                        .into_preflight(agent_id, expected_incarnation);
                preflight.resources = resources;
                Ok(preflight)
            }
            crate::runtime_db::safe_cleanup::SafeCleanupEvaluation::Eligible => {
                if let Some(runtime) = self.try_get_loaded_runtime(agent_id).await {
                    if let Some(blocker) = runtime.peek_idle_cleanup_blocker().await {
                        return Ok(AgentCleanupPreflight {
                            agent_id: agent_id.to_owned(),
                            expected_incarnation,
                            verdict: AgentCleanupPreflightVerdict::Blocked,
                            safe_to_submit: false,
                            reason_code: "agent_cleanup_blocked".into(),
                            message: format!("agent_cleanup_blocked: {blocker}"),
                            unmet_conditions: vec![blocker.to_owned()],
                            missing_evidence: Vec::new(),
                            blocker: Some(blocker.to_owned()),
                            recovery_hint: Some(
                                "wait for live execution or runtime exit to settle, then re-run preflight before requesting safe cleanup"
                                    .into(),
                            ),
                            existing_job: None,
                            resources: None,
                        });
                    }
                }
                let policy = crate::deletion::AgentDeletionPolicy::PreserveProtectedResources;
                if let Err(error) = crate::deletion::ensure_agent_home_deletion_safe(
                    &self.agent_data_dir(agent_id),
                    &self.config().data_dir.join("agents"),
                    policy,
                ) {
                    let (blocker, hint) = if error.is::<crate::deletion::UnregisteredHomeArtifact>()
                    {
                        (
                            "unregistered_home_artifact",
                            "preserve or move protected user deliverables before retrying safe cleanup; do not delete user files blindly",
                        )
                    } else {
                        (
                            "unsafe_agent_home",
                            "inspect the agent home path for symlinks, unexpected file types, or filesystem errors before retrying safe cleanup",
                        )
                    };
                    return Ok(AgentCleanupPreflight {
                        agent_id: agent_id.to_owned(),
                        expected_incarnation,
                        verdict: AgentCleanupPreflightVerdict::Blocked,
                        safe_to_submit: false,
                        reason_code: "agent_cleanup_blocked".into(),
                        message: format!("agent_cleanup_blocked: {error:#}"),
                        unmet_conditions: vec![blocker.to_owned()],
                        missing_evidence: Vec::new(),
                        blocker: Some(blocker.to_owned()),
                        recovery_hint: Some(hint.into()),
                        existing_job: None,
                        resources: None,
                    });
                }
                Ok(
                    crate::runtime_db::safe_cleanup::SafeCleanupEvaluation::Eligible
                        .into_preflight(agent_id, expected_incarnation),
                )
            }
            other => Ok(other.into_preflight(agent_id, expected_incarnation)),
        }
    }

    /// Explicit safe cleanup via `DeleteAgent` (#5526): decoupled from
    /// supervision, enforces caller `AgentCreation` capability before target
    /// inspection, and never cancels accepted work.
    pub(crate) async fn begin_parent_agent_deletion(
        &self,
        caller: &RuntimeHandle,
        agent_id: &str,
        expected_incarnation: u64,
    ) -> Result<AgentDeletionJob> {
        let host = self.clone();
        let caller = caller.clone();
        let agent_id = agent_id.to_string();
        self.run_owned_external_mutation(async move {
            host.begin_parent_agent_deletion_owned(&caller, &agent_id, expected_incarnation)
                .await
        })
        .await
    }

    async fn begin_parent_agent_deletion_owned(
        &self,
        caller: &RuntimeHandle,
        agent_id: &str,
        expected_incarnation: u64,
    ) -> Result<AgentDeletionJob> {
        let parent_agent_id = caller.agent_state().await?.id;
        let caller_incarnation = caller.instance_incarnation();
        // Validate caller capability BEFORE checking target existence or
        // target-specific restrictions so unauthorized callers learn nothing
        // about any target (#5526).
        self.runtime_db().with_read(|connection| {
            let tx = connection.unchecked_transaction()?;
            crate::runtime_db::safe_cleanup::validate_agent_cleanup_caller_tx(
                &tx,
                &parent_agent_id,
                caller_incarnation,
            )
        })?;
        self.validate_agent_id(agent_id)?;
        if parent_agent_id == agent_id || agent_id == self.config().default_agent_id {
            return Err(
                crate::runtime_db::safe_cleanup::target_forbidden_admission_error(
                    expected_incarnation,
                ),
            );
        }
        self.active_agent_identity(&parent_agent_id)
            .map_err(anyhow::Error::new)?;
        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let _bootstrap_guard = bootstrap_lock.lock().await;
        let mut reservations = self
            .reserve_mutation_scopes(&[
                (parent_agent_id.clone(), caller_incarnation),
                (agent_id.to_string(), expected_incarnation),
            ])
            .await?;
        self.runtime_db().transaction(|tx| {
            crate::runtime_db::repositories::validate_parent_cleanup_tx(
                tx,
                agent_id,
                &parent_agent_id,
                expected_incarnation,
                caller_incarnation,
            )
        })?;
        let identity_active = self
            .runtime_db()
            .agent_identities()
            .latest(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .is_some_and(|identity| identity.status == AgentRegistryStatus::Active);
        let policy = crate::deletion::AgentDeletionPolicy::PreserveProtectedResources;
        if identity_active {
            crate::deletion::ensure_agent_home_deletion_safe(
                &self.agent_data_dir(agent_id),
                &self.config().data_dir.join("agents"),
                policy,
            )?;
        }
        let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;
        #[cfg(any(test, feature = "http-test-support"))]
        let admission_hook = self
            .inner
            .parent_deletion_admission_hook
            .lock()
            .unwrap()
            .take();
        // Parent participates only for serialization and in-transaction
        // validation; `begin_parent_cleanup` mutates only the target child.
        // Keep the parent reservation held across admission and reconciliation,
        // and pass only the child into the metadata identity-change ACK group.
        let child_index = reservations
            .iter()
            .position(|reservation| {
                reservation.agent_id() == agent_id
                    && reservation.identity_incarnation() == expected_incarnation
            })
            .context("parent cleanup target write reservation missing")?;
        let mut facts =
            self.external_identity_facts(&reservations[child_index..child_index + 1])?;
        let admit = || {
            if identity_active {
                crate::deletion::ensure_agent_home_deletion_safe(
                    &self.agent_data_dir(agent_id),
                    &self.config().data_dir.join("agents"),
                    policy,
                )?;
            }
            self.acknowledge_external_metadata(
                &mut reservations[child_index..child_index + 1],
                ids::audit_event_id(),
                || {
                    #[cfg(any(test, feature = "http-test-support"))]
                    if let Some(hook) = admission_hook.as_ref() {
                        hook.pause_before_sql();
                        if hook.fail_sql_indeterminate {
                            return Err(holon_storage::persistence::mark_persistence_failure(
                                anyhow!("fixture lost parent cleanup SQL acknowledgment"),
                                crate::runtime_db::PersistenceCertainty::Indeterminate,
                                crate::runtime_db::persistence::PersistenceFailurePhase::Commit,
                                None,
                            ));
                        }
                    }
                    let admitted = self.runtime_db().agent_deletions().begin_parent_cleanup(
                        agent_id,
                        &parent_agent_id,
                        expected_incarnation,
                        caller.instance_incarnation(),
                    )?;
                    facts[0].identity = Some(Arc::new(admitted.0.clone()));
                    Ok((admitted, facts))
                },
            )
        };
        let loaded = if identity_active {
            self.try_get_loaded_runtime(agent_id).await
        } else {
            None
        };
        let admitted = if let Some(runtime) = loaded {
            runtime.admit_idle_cleanup_reserved(admit).await?
        } else {
            admit()?
        };
        drop(_home_guard);
        #[cfg(any(test, feature = "http-test-support"))]
        if let Some(hook) = admission_hook.as_ref() {
            hook.pause_after_ack().await;
        }
        self.reconcile_external_mutations(&mut reservations[child_index..child_index + 1])
            .await?;
        drop(reservations);
        self.notify_deletion_coordinator();
        Ok(admitted.1)
    }

    /// Control-plane safe subagent cleanup admission (#4770 rule 1): the same
    /// admission blockers, target and incarnation checks, persistent job, and
    /// idempotency as the `DeleteAgent` tool entry, with authorization from the
    /// existing control-plane authentication instead of a runtime-bound
    /// caller. The declared caller context is advisory only: a mismatch with
    /// the target's current supervision is reported as a warning and never
    /// changes the authorization outcome.
    pub async fn begin_control_plane_agent_cleanup(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
        requested_by: &str,
        declared_caller_agent_id: Option<&str>,
    ) -> std::result::Result<
        (AgentIdentityRecord, AgentDeletionJob, bool, Option<String>),
        PublicAgentError,
    > {
        let host = self.clone();
        let agent_id = agent_id.to_string();
        let requested_by = requested_by.to_string();
        let declared_caller = declared_caller_agent_id.map(str::to_string);
        self.run_owned_external_mutation(async move {
            Ok(host
                .begin_control_plane_agent_cleanup_owned(
                    &agent_id,
                    expected_incarnation,
                    &requested_by,
                    declared_caller.as_deref(),
                )
                .await)
        })
        .await
        .map_err(PublicAgentError::Runtime)?
    }

    async fn begin_control_plane_agent_cleanup_owned(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
        requested_by: &str,
        declared_caller_agent_id: Option<&str>,
    ) -> std::result::Result<
        (AgentIdentityRecord, AgentDeletionJob, bool, Option<String>),
        PublicAgentError,
    > {
        let forbidden = |reason: String| PublicAgentError::DeleteForbidden {
            agent_id: agent_id.to_string(),
            reason,
        };
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        if agent_id == self.config().default_agent_id {
            return Err(forbidden(
                "the configured default agent cannot be deleted".into(),
            ));
        }
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .ok_or_else(|| PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            })?;
        // Advisory caller-context check (#4770 rule 1): declarations never
        // authorize or reject, so the warning is computed before admission.
        let supervision_warning = declared_caller_agent_id
            .map(|declared| self.control_plane_caller_supervision_warning(agent_id, declared))
            .transpose()
            .map_err(PublicAgentError::Runtime)?
            .flatten();
        let _ = identity;
        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let _bootstrap_guard = bootstrap_lock.lock().await;
        let mut reservations = self
            .reserve_mutation_scopes(&[(agent_id.to_string(), expected_incarnation)])
            .await
            .map_err(PublicAgentError::Runtime)?;
        self.runtime_db()
            .transaction(|tx| {
                crate::runtime_db::repositories::validate_control_plane_cleanup_tx(
                    tx,
                    agent_id,
                    expected_incarnation,
                )
            })
            .map_err(|error| forbidden(format!("{error:#}")))?;
        let identity_active = self
            .runtime_db()
            .agent_identities()
            .latest(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .is_some_and(|identity| identity.status == AgentRegistryStatus::Active);
        let policy = crate::deletion::AgentDeletionPolicy::PreserveProtectedResources;
        if identity_active {
            crate::deletion::ensure_agent_home_deletion_safe(
                &self.agent_data_dir(agent_id),
                &self.config().data_dir.join("agents"),
                policy,
            )
            .map_err(|error| forbidden(format!("{error:#}")))?;
        }
        let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;
        let mut facts = self
            .external_identity_facts(&reservations)
            .map_err(PublicAgentError::Runtime)?;
        let admit = || {
            if identity_active {
                crate::deletion::ensure_agent_home_deletion_safe(
                    &self.agent_data_dir(agent_id),
                    &self.config().data_dir.join("agents"),
                    policy,
                )?;
            }
            self.acknowledge_external_metadata(&mut reservations, ids::audit_event_id(), || {
                let admitted = self
                    .runtime_db()
                    .agent_deletions()
                    .begin_control_plane_cleanup(agent_id, expected_incarnation, requested_by)?;
                for fact in &mut facts {
                    if fact
                        .identity
                        .as_ref()
                        .is_some_and(|identity| identity.agent_id == agent_id)
                    {
                        fact.identity = Some(Arc::new(admitted.0.clone()));
                    }
                }
                Ok((admitted, facts))
            })
        };
        let loaded = if identity_active {
            self.try_get_loaded_runtime(agent_id).await
        } else {
            None
        };
        let map_admit_error = |error: anyhow::Error| {
            let is_admission_rejection = error.downcast_ref::<crate::tool::ToolError>().is_some()
                || error
                    .chain()
                    .any(|cause| cause.is::<crate::tool::ToolError>())
                || error.is::<crate::deletion::UnregisteredHomeArtifact>()
                || format!("{error:#}").contains("agent_cleanup_");
            if is_admission_rejection {
                forbidden(format!("{error:#}"))
            } else {
                PublicAgentError::Runtime(error)
            }
        };
        let admitted = if let Some(runtime) = loaded {
            runtime
                .admit_idle_cleanup_reserved(admit)
                .await
                .map_err(map_admit_error)?
        } else {
            admit().map_err(map_admit_error)?
        };
        drop(_home_guard);
        self.reconcile_external_mutations(&mut reservations)
            .await
            .map_err(PublicAgentError::Runtime)?;
        drop(reservations);
        self.notify_deletion_coordinator();
        let (identity, job, created) = admitted;
        Ok((identity, job, created, supervision_warning))
    }

    /// Read-only supervision check for a declared control-plane caller
    /// (#4770 rule 1). Returns a visible warning when the declared source
    /// cannot be the target's current supervisor; it never changes the
    /// authorization outcome.
    fn control_plane_caller_supervision_warning(
        &self,
        agent_id: &str,
        declared_caller_agent_id: &str,
    ) -> Result<Option<String>> {
        let supervisor: Option<(String, String)> = self.runtime_db().with_read(|connection| {
            use rusqlite::OptionalExtension;
            Ok(connection
                .query_row(
                    "SELECT supervisor_agent_id, state FROM agent_supervisions
                         WHERE child_agent_id = ?1 AND state != 'closed'
                         ORDER BY updated_at DESC LIMIT 1",
                    [agent_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?)
        })?;
        let mismatch = match &supervisor {
            None => true,
            Some((supervisor_agent_id, _)) => supervisor_agent_id != declared_caller_agent_id,
        };
        if !mismatch {
            return Ok(None);
        }
        let target = match &supervisor {
            Some((supervisor_agent_id, state)) => {
                format!("current supervisor is {supervisor_agent_id} ({state})")
            }
            None => "no active supervision is registered".to_string(),
        };
        Ok(Some(format!(
            "declared caller agent {declared_caller_agent_id} does not match the target: {target}; target agent is {agent_id}"
        )))
    }

    /// Whether this identity is reachable from the operator delete surface.
    ///
    /// Covered iff the agent is supervision-attached or a non-ephemeral
    /// independent agent (excluding internal ephemeral independent runtimes).
    /// Uses canonical `LifecycleAttachment` and `Durability`, never
    /// `AgentVisibility` (#5183).
    pub(crate) fn has_operator_delete_surface(
        &self,
        identity: &AgentIdentityRecord,
    ) -> Result<bool> {
        let (attachment, durability) = self
            .runtime_db()
            .agent_canonical_relations()
            .latest_attachment_and_durability(&identity.agent_id)?;
        let attachment = attachment.unwrap_or_else(|| match identity.ownership() {
            AgentOwnership::SelfOwned => crate::types::AgentLifecycleAttachment::Independent,
            AgentOwnership::ParentSupervised => {
                crate::types::AgentLifecycleAttachment::SupervisionAttached
            }
        });
        if attachment == crate::types::AgentLifecycleAttachment::SupervisionAttached {
            return Ok(true);
        }
        let durability = durability.unwrap_or_else(|| match identity.durability {
            Some(AgentDurability::Ephemeral) => AgentCanonicalDurability::Ephemeral,
            Some(AgentDurability::Persistent) | None => AgentCanonicalDurability::Persistent,
        });
        Ok(durability != AgentCanonicalDurability::Ephemeral)
    }

    pub async fn begin_public_agent_deletion(
        &self,
        agent_id: &str,
        cascade_supervised_children: bool,
        requested_by: &str,
    ) -> std::result::Result<(AgentIdentityRecord, AgentDeletionJob, bool), PublicAgentError> {
        self.begin_public_agent_deletion_with_archive(
            agent_id,
            cascade_supervised_children,
            requested_by,
            false,
        )
        .await
    }

    pub async fn begin_public_agent_deletion_with_archive(
        &self,
        agent_id: &str,
        cascade_supervised_children: bool,
        requested_by: &str,
        archive: bool,
    ) -> std::result::Result<(AgentIdentityRecord, AgentDeletionJob, bool), PublicAgentError> {
        let host = self.clone();
        let agent_id = agent_id.to_string();
        let requested_by = requested_by.to_string();
        self.run_owned_external_mutation(async move {
            Ok(host
                .begin_public_agent_deletion_owned(
                    &agent_id,
                    cascade_supervised_children,
                    &requested_by,
                    archive,
                )
                .await)
        })
        .await
        .map_err(PublicAgentError::Runtime)?
    }

    async fn begin_public_agent_deletion_owned(
        &self,
        agent_id: &str,
        cascade_supervised_children: bool,
        requested_by: &str,
        archive: bool,
    ) -> std::result::Result<(AgentIdentityRecord, AgentDeletionJob, bool), PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let _bootstrap_guard = bootstrap_lock.lock().await;
        let mut reservations = self
            .reserve_agent_mutations(&[agent_id.to_string()])
            .await
            .map_err(PublicAgentError::Runtime)?;
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .ok_or_else(|| PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            })?;
        if agent_id == self.config().default_agent_id {
            return Err(PublicAgentError::DeleteForbidden {
                agent_id: agent_id.to_string(),
                reason: "the configured default agent cannot be deleted".into(),
            });
        }
        if !self
            .has_operator_delete_surface(&identity)
            .map_err(PublicAgentError::Runtime)?
        {
            return Err(PublicAgentError::DeleteForbidden {
                agent_id: agent_id.to_string(),
                reason: "only persistent independent agents and supervision-attached child agents have an operator delete surface".into(),
            });
        }
        let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;
        let archive_root = self.config().data_dir.join("archives");
        let mut facts = self
            .external_identity_facts(&reservations)
            .map_err(PublicAgentError::Runtime)?;
        let mut acknowledged = None;
        let committed = self
            .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
                let admitted = self.runtime_db().agent_deletions().begin_with_archive(
                    agent_id,
                    identity.revision,
                    requested_by,
                    cascade_supervised_children,
                    archive.then_some(archive_root.as_path()),
                )?;
                for fact in &mut facts {
                    fact.identity = Some(Arc::new(admitted.0.clone()));
                }
                acknowledged = Some(admitted.clone());
                Ok((admitted, facts))
            })
            .await;
        let (updated_identity, job, created) = match committed {
            Ok(admitted) => admitted,
            Err(error) => {
                let Some(admitted) = acknowledged else {
                    return Err(PublicAgentError::Runtime(error));
                };
                self.reconcile_external_mutations(&mut reservations)
                    .await
                    .map_err(PublicAgentError::Runtime)?;
                admitted
            }
        };
        drop(_home_guard);
        drop(reservations);
        if crate::deletion::AgentDeletionPolicy::from(job.mode)
            == crate::deletion::AgentDeletionPolicy::DeleteAgentData
        {
            self.drain_retired_runtime(agent_id, identity.incarnation)
                .await
                .map_err(PublicAgentError::Runtime)?;
        }
        // Coalesce new work into the single daemon deletion coordinator.
        if created {
            self.notify_deletion_coordinator();
        }
        Ok((updated_identity, job, created))
    }

    pub fn public_agent_deletion_status(
        &self,
        agent_id: &str,
    ) -> std::result::Result<(AgentIdentityRecord, Option<AgentDeletionJob>), PublicAgentError>
    {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .ok_or_else(|| PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            })?;
        if !self
            .has_operator_delete_surface(&identity)
            .map_err(PublicAgentError::Runtime)?
        {
            return Err(PublicAgentError::Private {
                agent_id: agent_id.to_string(),
            });
        }
        let mut job = self
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        if let Some(job) = job.as_mut() {
            crate::runtime_db::agent_deletion_cleanup::conflict_resolution::enrich_deletion_job_diagnostics(
                self.runtime_db(),
                job,
            );
        }
        Ok((identity, job))
    }

    /// Operator-scoped deletion status read.
    ///
    /// Unlike [`Self::public_agent_deletion_status`], this does not require
    /// the identity to have an operator *delete* surface. It exists so a stuck
    /// job stays readable after the agent stopped being a supervised child,
    /// which is exactly when the abandon entry point must remain reachable.
    pub fn operator_agent_deletion_status(
        &self,
        agent_id: &str,
    ) -> std::result::Result<(AgentIdentityRecord, Option<AgentDeletionJob>), PublicAgentError>
    {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .ok_or_else(|| PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            })?;
        let mut job = self
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        if let Some(job) = job.as_mut() {
            crate::runtime_db::agent_deletion_cleanup::conflict_resolution::enrich_deletion_job_diagnostics(
                self.runtime_db(),
                job,
            );
        }
        Ok((identity, job))
    }

    /// List deletion jobs parked in `needs_attention` for operator triage
    /// (#4711). Read-only; resolution stays on the explicit per-job path.
    pub fn operator_agent_deletions_needing_attention(
        &self,
    ) -> std::result::Result<Vec<AgentDeletionJob>, PublicAgentError> {
        let mut jobs = self
            .runtime_db()
            .agent_deletions()
            .needs_attention_jobs()
            .map_err(PublicAgentError::Runtime)?;
        crate::runtime_db::agent_deletion_cleanup::conflict_resolution::enrich_deletion_jobs_diagnostics(
            self.runtime_db(),
            &mut jobs,
        );
        Ok(jobs)
    }

    /// Agents currently quarantined in this boot's in-memory generation
    /// (#4711). This is a live per-boot count, distinct from the persisted
    /// quarantine-boot report and from the DB-persisted quarantined
    /// generations surfaced by runtime db protection.
    pub async fn quarantined_agent_count(&self) -> usize {
        self.inner.runtimes.read().await.quarantines.count()
    }

    /// Live quarantined agents in this boot's in-memory generation, from
    /// one snapshot read: sorted by agent_id, bounded like the persisted
    /// quarantine report, with the omitted remainder reported alongside so
    /// `quarantined_agent_count == quarantined_agents.len()` stays
    /// explainable (#4711, #4976). Never an admission input.
    pub async fn quarantined_agent_activity(
        &self,
    ) -> (
        Vec<holon_client::wire::RuntimeActivityQuarantinedAgent>,
        usize,
    ) {
        self.inner
            .runtimes
            .read()
            .await
            .quarantines
            .activity_wire_snapshot()
    }

    // Draining entries also block a decision, even if they no longer accept host access.
    pub(crate) async fn deletion_runtime_absent(&self, agent_id: &str) -> bool {
        !self
            .inner
            .runtimes
            .read()
            .await
            .has_live_or_constructing(agent_id)
    }

    pub(crate) fn deletion_runtime_absent_try(&self, agent_id: &str) -> bool {
        self.inner
            .runtimes
            .try_read()
            .map(|registry| !registry.has_live_or_constructing(agent_id))
            .unwrap_or(false)
    }

    /// Read-only inspection for historical deletion limbo. It never mutates
    /// identity, deletion, audit, queue, task, or workspace state.
    pub async fn inspect_deletion_repair(
        &self,
        agent_id: &str,
    ) -> std::result::Result<crate::types::AgentDeletionRepairResponse, PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let runtime_present = !self.deletion_runtime_absent(agent_id).await;
        let live_executions = self.live_execution_observations();
        let result = self
            .runtime_db()
            .agent_deletions()
            .inspect_deletion_repair_with_live_executions(
                agent_id,
                runtime_present,
                &live_executions,
            );
        match result {
            Ok(Some(response)) => Ok(response),
            Ok(None) => Err(PublicAgentError::DeletionRepairBlocked {
                agent_id: agent_id.to_owned(),
                blockers: vec!["not_in_historical_limbo".into()],
                reason: "agent is not in historical deletion limbo or a stopped repairable deletion state".into(),
            }),
            Err(error) => Err(self.map_deletion_repair_error(agent_id, error)),
        }
    }

    /// Explicit repair/reconcile. Dry-run (the default) has no state side
    /// effect; apply requires the full evidence snapshot plus the dry-run
    /// confirmation token and fails closed on any
    /// mismatch, active runtime, unsettled Workspace handoff, or residue.
    pub async fn apply_deletion_repair(
        &self,
        agent_id: &str,
        operator: &str,
        request: &crate::types::AgentDeletionRepairRequest,
    ) -> std::result::Result<crate::types::AgentDeletionRepairResponse, PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let _bootstrap_guard = bootstrap_lock.lock().await;
        let mut reservations = self
            .reserve_agent_mutations(&[agent_id.to_string()])
            .await
            .map_err(PublicAgentError::Runtime)?;
        let runtime_present = !self.deletion_runtime_absent(agent_id).await;
        let live_executions = self.live_execution_observations();
        if !request.apply {
            return self
                .runtime_db()
                .agent_deletions()
                .apply_deletion_repair_with_live_executions(
                    agent_id,
                    operator,
                    runtime_present,
                    &live_executions,
                    request,
                )
                .map_err(|error| self.map_deletion_repair_error(agent_id, error));
        }
        let mut facts = self
            .external_identity_facts(&reservations)
            .map_err(PublicAgentError::Runtime)?;
        let mut acknowledged = None;
        let committed = self
            .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
                let response = self
                    .runtime_db()
                    .agent_deletions()
                    .apply_deletion_repair_with_live_executions(
                        agent_id,
                        operator,
                        runtime_present,
                        &live_executions,
                        request,
                    )
                    .map_err(|error| {
                        if crate::runtime_db::agent_deletion_repair::deletion_repair_error(&error)
                            .is_some()
                        {
                            holon_storage::persistence::mark_persistence_failure(
                                error,
                                crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted,
                                crate::runtime_db::persistence::PersistenceFailurePhase::Callback,
                                None,
                            )
                        } else {
                            error
                        }
                    })?;
                if response.applied && !response.idempotent {
                    if let Some(updated_identity) =
                        self.runtime_db().agent_identities().latest(agent_id)?
                    {
                        for fact in &mut facts {
                            fact.identity = Some(Arc::new(updated_identity.clone()));
                        }
                    }
                }
                acknowledged = Some(response.clone());
                Ok((response, facts))
            })
            .await;
        let response = match committed {
            Ok(response) => response,
            Err(error) => {
                let Some(response) = acknowledged else {
                    return Err(self.map_deletion_repair_error(agent_id, error));
                };
                self.reconcile_external_mutations(&mut reservations)
                    .await
                    .map_err(PublicAgentError::Runtime)?;
                response
            }
        };
        if response.applied && !response.idempotent {
            self.notify_deletion_coordinator();
        }
        Ok(response)
    }

    fn map_deletion_repair_error(&self, agent_id: &str, error: anyhow::Error) -> PublicAgentError {
        if let Some(kind) = crate::runtime_db::agent_deletion_repair::deletion_repair_error(&error)
        {
            return match kind {
                crate::runtime_db::agent_deletion_repair::DeletionRepairError::NotFound {
                    ..
                } => PublicAgentError::NotFound {
                    agent_id: agent_id.to_owned(),
                },
                crate::runtime_db::agent_deletion_repair::DeletionRepairError::Stale {
                    reason,
                    ..
                } => PublicAgentError::StaleRepairEvidence {
                    agent_id: agent_id.to_owned(),
                    reason: reason.clone(),
                },
                crate::runtime_db::agent_deletion_repair::DeletionRepairError::Blocked {
                    blockers,
                    reason,
                    ..
                } => PublicAgentError::DeletionRepairBlocked {
                    agent_id: agent_id.to_owned(),
                    blockers: blockers.clone(),
                    reason: reason.clone(),
                },
            };
        }
        PublicAgentError::Runtime(error)
    }

    /// Read-only preflight for explicit handoff policy migration
    /// (`policy_version 1 -> 2`) on a paused pre-handoff Workspace deletion
    /// job (#5602). Zero writes, wakes, or runtime loads.
    pub async fn preflight_deletion_policy_migration(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
        deletion_id: &str,
        target_policy_version: Option<u32>,
    ) -> std::result::Result<holon_domain::DeletionPolicyMigrationPreflight, PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .ok_or_else(|| PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            })?;
        let runtime_absent = self.deletion_runtime_absent(agent_id).await;
        let host = self.clone();
        let deletion_id = deletion_id.to_owned();
        let target_version = target_policy_version.unwrap_or(
            crate::runtime_db::agent_deletion_cleanup::handoff::CURRENT_DELETION_HANDOFF_POLICY_VERSION,
        );
        tokio::task::spawn_blocking(move || {
            host.preflight_migrate_handoff_policy_sync(
                &identity,
                expected_incarnation,
                &deletion_id,
                target_version,
                runtime_absent,
            )
        })
        .await
        .map_err(|error| PublicAgentError::Runtime(error.into()))?
        .map_err(|error| PublicAgentError::DeleteForbidden {
            agent_id: agent_id.to_string(),
            reason: format!("{error:#}"),
        })
    }

    /// Operator-scoped explicit resolution for a stopped deletion job.
    ///
    /// Only a `NeedsAttention` job is resolvable. Abandoning returns the
    /// identity to `Active`, moves the job to `Abandoned`, and reports the
    /// cleanup scope that remains. Agents have no self-service path here.
    pub async fn resolve_agent_deletion(
        &self,
        agent_id: &str,
        resolution: AgentDeletionResolution,
        requested_by: &str,
    ) -> std::result::Result<
        (
            AgentIdentityRecord,
            AgentDeletionJob,
            AgentDeletionAbandonCleanup,
        ),
        PublicAgentError,
    > {
        let host = self.clone();
        let agent_id = agent_id.to_string();
        let requested_by = requested_by.to_string();
        self.run_owned_external_mutation(async move {
            Ok(host
                .resolve_agent_deletion_owned(&agent_id, resolution, &requested_by)
                .await)
        })
        .await
        .map_err(PublicAgentError::Runtime)?
    }

    async fn resolve_agent_deletion_owned(
        &self,
        agent_id: &str,
        resolution: AgentDeletionResolution,
        requested_by: &str,
    ) -> std::result::Result<
        (
            AgentIdentityRecord,
            AgentDeletionJob,
            AgentDeletionAbandonCleanup,
        ),
        PublicAgentError,
    > {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let _bootstrap_guard = bootstrap_lock.lock().await;
        let mut reservations = self
            .reserve_agent_mutations(&[agent_id.to_string()])
            .await
            .map_err(PublicAgentError::Runtime)?;
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .ok_or_else(|| PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            })?;
        if !matches!(resolution, AgentDeletionResolution::Abandon) {
            let host = self.clone();
            let operator = requested_by.to_owned();
            let agent = agent_id.to_owned();
            if matches!(
                resolution,
                AgentDeletionResolution::ResumeWorkspace { .. }
                    | AgentDeletionResolution::RetainConflictingRoot { .. }
                    | AgentDeletionResolution::ReverifyWorkspace { .. }
                    | AgentDeletionResolution::MigrateHandoffPolicy { .. }
            ) && !self.deletion_runtime_absent(agent_id).await
            {
                return Err(PublicAgentError::DeleteForbidden {
                    agent_id: agent,
                    reason: "workspace_resolution: runtime not stopped; inspect agent activity"
                        .into(),
                });
            }
            let result = tokio::task::spawn_blocking(move || {
                let result = match resolution {
                    AgentDeletionResolution::QuarantineWorktree { execution_root_id } => {
                        host.resolve_deletion_worktree(&identity, &execution_root_id, &operator)
                    }
                    AgentDeletionResolution::ResumeWorkspace {
                        incarnation,
                        deletion_id,
                        execution_root_id,
                    } => host
                        .resume_workspace(
                            &identity,
                            incarnation,
                            &deletion_id,
                            &execution_root_id,
                            &operator,
                        )
                        .map_err(|error| {
                            let detail =
                                crate::types::deletion_failure::deletion_failure_message(&error);
                            anyhow::anyhow!(
                                "workspace_resume: {detail}; inspect deletion status, registered roots, \
                                 occupancies and `git worktree list --porcelain` read-only"
                            )
                        }),
                    AgentDeletionResolution::RetainConflictingRoot {
                        incarnation,
                        deletion_id,
                        execution_root_id,
                    } => host.retain_conflicting_root(
                        &identity,
                        incarnation,
                        &deletion_id,
                        &execution_root_id,
                        &operator,
                    ),
                    AgentDeletionResolution::ReverifyWorkspace {
                        incarnation,
                        deletion_id,
                    } => host.reverify_workspace(&identity, incarnation, &deletion_id, &operator),
                    AgentDeletionResolution::RetryArchive {
                        incarnation,
                        deletion_id,
                    } => host.retry_deletion_archive(&identity, incarnation, &deletion_id, &operator),
                    AgentDeletionResolution::RetryQuarantined {
                        incarnation,
                        deletion_id,
                    } => host.retry_quarantined(&identity, incarnation, &deletion_id, &operator),
                    AgentDeletionResolution::MigrateHandoffPolicy {
                        incarnation,
                        deletion_id,
                        expected_from_policy_version,
                        target_policy_version,
                        reason,
                        confirmation_token,
                    } => host.migrate_handoff_policy(
                        &identity,
                        incarnation,
                        &deletion_id,
                        expected_from_policy_version,
                        target_policy_version,
                        &reason,
                        &confirmation_token,
                        &operator,
                    ),
                    AgentDeletionResolution::Abandon => unreachable!(),
                };
                result.map(|(job, cleanup)| (identity, job, cleanup))
            })
            .await
            .map_err(|error| PublicAgentError::Runtime(error.into()))?
            .map_err(|error| PublicAgentError::DeleteForbidden {
                agent_id: agent,
                reason: crate::types::deletion_failure::deletion_failure_message(&error),
            })?;
            if result.1.status == AgentDeletionStatus::Pending {
                self.notify_deletion_coordinator();
            }
            return Ok(result);
        }
        if identity.status != AgentRegistryStatus::Deleting {
            return Err(PublicAgentError::DeleteForbidden {
                agent_id: agent_id.to_string(),
                reason: format!(
                    "agent is {:?}, not deleting; only a stopped deletion can be resolved",
                    identity.status
                ),
            });
        }
        let mut facts = self
            .external_identity_facts(&reservations)
            .map_err(PublicAgentError::Runtime)?;
        let mut acknowledged = None;
        let committed = self
            .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
                let abandoned = self
                    .runtime_db()
                    .agent_deletions()
                    .abandon(agent_id, requested_by)?;
                for fact in &mut facts {
                    fact.identity = Some(Arc::new(abandoned.0.clone()));
                }
                acknowledged = Some(abandoned.clone());
                Ok((abandoned, facts))
            })
            .await;
        match committed {
            Ok(abandoned) => Ok(abandoned),
            Err(error) => {
                let Some(abandoned) = acknowledged else {
                    if let Some(conflict) =
                        crate::runtime_db::repositories::agent_deletion_abandon_conflict(&error)
                    {
                        return Err(match conflict {
                            crate::runtime_db::repositories::AgentDeletionAbandonConflict::IdentityNotFound {
                                agent_id,
                            } => PublicAgentError::NotFound {
                                agent_id: agent_id.clone(),
                            },
                            crate::runtime_db::repositories::AgentDeletionAbandonConflict::IrreversibleCleanupStarted {
                                agent_id,
                                deletion_id,
                                phase,
                            } => PublicAgentError::IrreversibleCleanupStarted {
                                agent_id: agent_id.clone(),
                                deletion_id: deletion_id.clone(),
                                phase: *phase,
                            },
                            conflict => PublicAgentError::DeleteForbidden {
                                agent_id: agent_id.to_string(),
                                reason: conflict.to_string(),
                            },
                        });
                    }
                    return Err(PublicAgentError::Runtime(error));
                };
                self.reconcile_external_mutations(&mut reservations)
                    .await
                    .map_err(PublicAgentError::Runtime)?;
                Ok(abandoned)
            }
        }
    }
}
