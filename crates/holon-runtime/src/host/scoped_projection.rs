//! Scoped projection assembly; invoke only from a registered blocking worker.

use super::*;
use tokio::runtime::Handle;

#[derive(Debug, Clone, Copy)]
pub enum StateReadStage {
    ReadScope,
    Lookup,
    Loaded,
    Cold,
}

impl RuntimeHost {
    fn agent_storage_read_only_scoped(&self, agent_id: &str, db: &RuntimeDb) -> Result<AppStorage> {
        AppStorage::open_read_only_for_agent(
            self.agent_data_dir(agent_id),
            agent_id.to_owned(),
            db.clone(),
        )
    }

    pub fn operator_agent_state_projection_scoped(
        &self,
        agent_id: &str,
        task_limit: usize,
        timer_limit: usize,
        db: &RuntimeDb,
        handle: &Handle,
    ) -> std::result::Result<AgentStateReadProjection, PublicAgentError> {
        self.operator_agent_state_projection_with_stage(
            agent_id,
            task_limit,
            timer_limit,
            db,
            handle,
        )
        .map_err(|(_, error)| error)
    }

    pub fn operator_agent_state_projection_with_stage(
        &self,
        agent_id: &str,
        task_limit: usize,
        timer_limit: usize,
        db: &RuntimeDb,
        handle: &Handle,
    ) -> std::result::Result<AgentStateReadProjection, (StateReadStage, PublicAgentError)> {
        for attempt in 0..2 {
            // A cold publication retry can select a different source on the next attempt.
            let mut stage = StateReadStage::ReadScope;
            match self.operator_agent_state_projection_scoped_once(
                agent_id,
                task_limit,
                timer_limit,
                db,
                handle,
                &mut stage,
            ) {
                Ok(projection) => return Ok(projection),
                Err(PublicAgentError::Runtime(error))
                    if attempt == 0
                        && error
                            .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                            .is_some_and(|retry| {
                                retry.operation() == "cold observer publication"
                            }) =>
                {
                    db.check_read_scope()
                        .map_err(|e| (StateReadStage::ReadScope, PublicAgentError::Runtime(e)))?;
                    continue;
                }
                Err(error) => return Err((stage, error)),
            }
        }
        unreachable!("bounded cold-to-loaded state projection retry loop")
    }

    fn operator_agent_state_projection_scoped_once(
        &self,
        agent_id: &str,
        task_limit: usize,
        timer_limit: usize,
        db: &RuntimeDb,
        handle: &Handle,
        stage: &mut StateReadStage,
    ) -> std::result::Result<AgentStateReadProjection, PublicAgentError> {
        db.check_read_scope().map_err(PublicAgentError::Runtime)?;
        *stage = StateReadStage::Lookup;
        let runtime = handle
            .block_on(self.try_get_loaded_runtime_scoped(agent_id, db))
            .map_err(PublicAgentError::Runtime)?;
        if let Some(runtime) = runtime {
            *stage = StateReadStage::Loaded;
            crate::diagnostics::record_projection_state_source_loaded();
            let mut projection = runtime
                .acquire_operator_state_read_projection_scoped(task_limit, timer_limit, db, handle)
                .map_err(PublicAgentError::Runtime)?;
            let agent = &mut projection.agent.agent;
            if !agent.execution_driver.is_native() {
                let cache_key = self.acp_model_cache_key_for_state(agent_id, agent);
                let request = db
                    .acp_model_request_scoped(agent_id, runtime.instance_incarnation())
                    .map_err(PublicAgentError::Runtime)?;
                let cached_choices = cache_key
                    .as_ref()
                    .and_then(|key| self.acp_model_cache().get(key));
                runtime.project_acp_model_with_request(agent, request, cached_choices);
            }
            return Ok(projection);
        }
        *stage = StateReadStage::Cold;
        let identity = self.active_agent_identity(agent_id)?;
        crate::diagnostics::record_projection_state_source_storage();
        crate::diagnostics::record_projection_state_runtime_spawn_avoided();
        tracing::debug!(
            agent_id,
            state_projection_source = AgentStateProjectionSource::Storage.as_str(),
            "building public agent state projection"
        );
        let storage = self
            .agent_storage_read_only_scoped(agent_id, db)
            .map_err(PublicAgentError::Runtime)?;

        let cold_scheduling::HeldColdSchedulingRead {
            identity,
            state,
            timers,
            triggers: external_triggers,
            material: scheduling_material,
            reservations,
            observation,
        } = handle
            .block_on(self.acquire_cold_scheduling_query_in(&identity, timer_limit, db, true))
            .map_err(PublicAgentError::Runtime)?;
        let agent_started = std::time::Instant::now();
        let mut agent_state = state.unwrap_or_else(|| stopped_unloaded_agent(agent_id));
        if !agent_state.execution_driver.is_native() {
            let cache_key = self.acp_model_cache_key_for_state(agent_id, &agent_state);
            let request = db
                .acp_model_request_scoped(agent_id, identity.incarnation)
                .map_err(PublicAgentError::Runtime)?;
            let cached_choices = cache_key
                .as_ref()
                .and_then(|key| self.acp_model_cache().get(key));
            crate::runtime::acp_model::project_model(
                &mut agent_state,
                &self.config().stored_config.runtime.acp,
                request,
                None,
                cached_choices,
            );
        }
        let work_queue = self
            .cold_state_work_queue_with_observed_scheduling(
                &storage,
                &agent_state,
                &external_triggers,
            )
            .map_err(PublicAgentError::Runtime)?;
        let scheduling_posture = storage
            .agent_posture_projection_with_work_queue(&agent_state, &work_queue)
            .map_err(PublicAgentError::Runtime)?;
        let closure_projection = self
            .cold_scheduler_with_shared_scheduling(
                &storage,
                &agent_state,
                &work_queue,
                &scheduling_material,
            )
            .map_err(PublicAgentError::Runtime)?;
        let closure = RuntimeHandle::closure_decision_from_projection(
            &agent_state,
            &closure_projection,
            None,
        )
        .map_err(PublicAgentError::Runtime)?;
        let tasks_started = std::time::Instant::now();
        let (waits, active_task_count, tasks) = (|| -> Result<_> {
            let waits = storage
                .raw_unresolved_wait_conditions_for_agent(agent_id)?
                .into_iter()
                .take(50)
                .collect();
            let mut tasks = storage.latest_active_task_records(usize::MAX)?;
            let active_task_count = tasks.len();
            tasks.truncate(task_limit);
            Ok((waits, active_task_count, tasks))
        })()
        .map_err(PublicAgentError::Runtime)?;
        crate::diagnostics::record_projection_state_tasks(tasks_started.elapsed());
        if let Some(observation) = observation {
            observation.check().map_err(PublicAgentError::Runtime)?;
        }
        drop(reservations);
        let identity_status = identity.status;
        let agent = LightweightAgentStateProjection {
            identity: AgentIdentityView::from_owned_record(
                identity,
                &self.config().default_agent_id,
            ),
            active_task_count,
            lifecycle: AgentLifecycleHint::from_identity_and_status(
                agent_id,
                identity_status,
                agent_state.status.clone(),
            ),
            model: crate::runtime::agent_model_state_for_catalog(
                &RuntimeModelCatalog::from_config(&self.config()),
                &self.runtime_context_config(),
                &agent_state,
            ),
            agent: agent_state,
            scheduling_posture,
            closure,
            work_queue,
        };
        let active_work_item_count = agent.work_queue.items.len();
        let active_timer_count = scheduling_material
            .active_timer_count()
            .map_err(PublicAgentError::Runtime)?;
        crate::diagnostics::record_projection_state_agent(agent_started.elapsed());
        let material = crate::runtime::StateProjectionMaterial::default();
        *stage = StateReadStage::ReadScope;
        db.check_read_scope().map_err(PublicAgentError::Runtime)?;
        Ok(AgentStateReadProjection {
            observation: None,
            waits,
            source: AgentStateProjectionSource::Storage,
            agent,
            tasks,
            timers,
            active_work_item_count,
            active_timer_count,
            external_triggers,
            material,
        })
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
