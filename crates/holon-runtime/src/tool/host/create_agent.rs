use super::serialize_success;
use crate::host_registry::validate_agent_id_format;
use crate::runtime::RuntimeHandle;
use crate::tool::helpers::invalid_tool_input;
use crate::tool::helpers::normalize_optional_non_empty;
use crate::tool::helpers::parse_tool_args;
use crate::tool::helpers::validate_non_empty;
use crate::types::AuthorityClass;
use crate::types::CreateAgentRequest;
use crate::types::{AgentExecutionDriver, AgentExecutionDriverKind};
use anyhow::Result;
use serde_json::json;
use serde_json::Value;

pub(crate) use holon_tools::builtins::create_agent::*;

pub(super) async fn creation_driver(
    runtime: &RuntimeHandle,
    tool: &str,
    template: Option<&str>,
    input: Option<AgentExecutionDriverInput>,
    native_model: bool,
) -> Result<(Option<AgentExecutionDriver>, Option<String>)> {
    let prefix = if tool == NAME { "" } else { "target." };
    let (driver, model) = if let Some(input) = input {
        let kind = AgentExecutionDriverKind::from_id(&input.kind).ok_or_else(|| {
            invalid_tool_input(
                tool,
                "unsupported execution driver",
                json!({"field": format!("{prefix}execution_driver.kind")}),
                "use kind=native or kind=acp",
            )
        })?;
        if kind == AgentExecutionDriverKind::Native
            && (input.model.is_some() || input.harness_profile.is_some() || input.role.is_some())
        {
            return Err(invalid_tool_input(
                tool,
                "execution_driver.model, harness_profile and role require ACP",
                json!({"field": format!("{prefix}execution_driver")}),
                "use kind=acp or remove the ACP-only fields",
            ));
        }
        (
            Some(AgentExecutionDriver {
                kind,
                harness_profile: normalize_optional_non_empty(input.harness_profile),
                role: normalize_optional_non_empty(input.role),
            }),
            normalize_optional_non_empty(input.model),
        )
    } else if let Some(template) = template.filter(|_| native_model) {
        // Check before resolving a native provider or admitting work, then pin
        // that choice so a changed catalog cannot invalidate the check.
        (
            Some(
                runtime
                    .template_execution_driver(template)
                    .await?
                    .unwrap_or_default(),
            ),
            None,
        )
    } else {
        (None, None)
    };
    if native_model && driver.as_ref().is_some_and(|d| !d.is_native()) {
        return Err(invalid_tool_input(
            tool,
            "ACP agents do not accept a native provider model",
            json!({"field": format!("{prefix}model")}),
            "omit model and use execution_driver.model or /acp-model",
        ));
    }
    Ok((driver, model))
}

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    _caller_agent_id: &str,
    authority_class: &AuthorityClass,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    reject_legacy_agent_creation_input(input)?;
    let args: CreateAgentArgs = parse_tool_args(NAME, input)?;
    let agent_id = validate_non_empty(args.agent_id, NAME, "agent_id")?;
    if let Err(error) = validate_agent_id_format(&agent_id) {
        return Err(invalid_tool_input(
            NAME,
            format!("CreateAgent requires a valid `agent_id`: {error}"),
            json!({
                "field": "agent_id",
                "validation_error": error.to_string(),
            }),
            "use a single ASCII agent id containing only letters, digits, '.', '-', or '_'",
        ));
    }
    let template = normalize_optional_non_empty(args.template);
    let (execution_driver, acp_model) = creation_driver(
        runtime,
        NAME,
        template.as_deref(),
        args.execution_driver,
        args.model.is_some(),
    )
    .await?;
    let model_resolution = runtime
        .resolve_agent_model_request(NAME, args.model)
        .await?;
    let result = runtime
        .agent_creation_service()
        .create(CreateAgentRequest {
            agent_id,
            name: normalize_optional_non_empty(args.name),
            template,
            execution_driver,
            acp_model,
            initial_message: normalize_optional_non_empty(args.initial_message),
            authority_class: authority_class.clone(),
            model_resolution: Some(model_resolution),
            lineage_parent_agent_id: None,
            inherit_parent_runtime: true,
        })
        .await?;
    serialize_success(NAME, &result)
}
