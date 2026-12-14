//! HTTP state DTOs and conversion from the runtime observation.

pub use holon_client::http_dto::*;

impl From<&crate::runtime::LightweightAgentStateProjection> for SlimAgentDto {
    fn from(projection: &crate::runtime::LightweightAgentStateProjection) -> Self {
        let model: SlimAgentModelDto = (&projection.model).into();
        let runtime_model = Some(holon_domain::RuntimeModelView::for_driver(
            &projection.agent.execution_driver,
            &model,
            projection.agent.acp_model.as_deref(),
        ));
        Self {
            identity: projection.identity.clone(),
            agent: (&projection.agent).into(),
            scheduling_posture: projection.scheduling_posture.clone(),
            active_task_count: projection.active_task_count,
            lifecycle: projection.lifecycle.clone(),
            model,
            closure: (&projection.closure).into(),
            execution_driver: Some(projection.agent.execution_driver.clone()),
            runtime_model,
            active_children: Vec::new(),
        }
    }
}
