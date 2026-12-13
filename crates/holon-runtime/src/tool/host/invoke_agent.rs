use super::success_from_value;
use crate::host_registry::validate_agent_id_format;
use crate::runtime::RuntimeHandle;
use crate::runtime_error::describe_runtime_error;
use crate::tool::error::ToolError;
use crate::tool::helpers::invalid_tool_input;
use crate::tool::helpers::normalize_optional_non_empty;
use crate::tool::helpers::parse_tool_args;
use crate::tool::helpers::validate_non_empty;
use crate::types::AuthorityClass;
use crate::types::InvokeAgentRequest;
use crate::types::InvokeAgentTarget;
use anyhow::Result;
use serde_json::Value;

pub(crate) use holon_tools::builtins::invoke_agent::*;

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    _caller_agent_id: &str,
    authority_class: &AuthorityClass,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    reject_legacy_agent_invocation_input(input)?;
    let args: InvokeAgentArgs = parse_tool_args(NAME, input)?;
    let initial_message = validate_non_empty(args.initial_message, NAME, "initial_message")?;
    let (target, execution_driver) = match args.target {
        InvokeAgentToolTarget::ExistingAgent {
            agent_id,
            reply_timeout_ms,
        } => {
            let agent_id = validate_non_empty(agent_id, NAME, "target.agent_id")?;
            if let Err(error) = validate_agent_id_format(&agent_id) {
                return Err(invalid_tool_input(
                    NAME,
                    format!("InvokeAgent requires a valid target `agent_id`: {error}"),
                    serde_json::json!({
                        "field": "target.agent_id",
                        "validation_error": error.to_string(),
                    }),
                    "provide a valid existing agent id",
                ));
            }
            (
                InvokeAgentTarget::ExistingAgent {
                    agent_id,
                    reply_timeout_ms,
                },
                None,
            )
        }
        InvokeAgentToolTarget::NewSubagent {
            template,
            workspace_mode,
            model,
            name,
            execution_driver,
        } => {
            let name = validate_new_subagent_name(name)?;
            (
                InvokeAgentTarget::NewSubagent {
                    template: normalize_optional_non_empty(template),
                    name,
                    workspace_mode,
                    model_resolution: Some(runtime.resolve_agent_model_request(NAME, model).await?),
                },
                execution_driver
                    .map(execution_driver_from_tool)
                    .transpose()?,
            )
        }
    };
    let result = runtime
        .agent_invocation_service()
        .invoke_with_execution_driver(
            InvokeAgentRequest {
                target,
                message: initial_message,
                authority_class: authority_class.clone(),
            },
            execution_driver,
        )
        .await
        .map_err(map_invocation_error)?;
    let mut value = serde_json::to_value(&result)?;
    value["summary_text"] = Value::String(format!(
        "invoked agent {}; task_id={}",
        result.agent_id, result.task_handle.task_id
    ));
    Ok(success_from_value(NAME, value))
}

fn execution_driver_from_tool(
    driver: InvokeAgentExecutionDriver,
) -> Result<crate::types::AgentExecutionDriver> {
    let kind = crate::types::AgentExecutionDriverKind::from_id(&driver.kind).ok_or_else(|| {
        invalid_tool_input(
            NAME,
            format!(
                "InvokeAgent execution driver `{}` is not supported",
                driver.kind
            ),
            serde_json::json!({ "field": "target.execution_driver.kind" }),
            "use kind=native or kind=acp",
        )
    })?;
    Ok(crate::types::AgentExecutionDriver {
        kind,
        harness_profile: normalize_optional_non_empty(driver.harness_profile),
        role: normalize_optional_non_empty(driver.role),
    })
}

/// Normalizes an optional `new_subagent` name: blank input is treated as
/// omitted, any other value must satisfy the agent name rules.
fn validate_new_subagent_name(name: Option<String>) -> Result<Option<String>> {
    let Some(name) = name else {
        return Ok(None);
    };
    let normalized = crate::types::normalize_agent_name(&name).map_err(|error| {
        invalid_tool_input(
            NAME,
            format!("InvokeAgent requires a valid target `name`: {error}"),
            serde_json::json!({
                "field": "target.name",
                "validation_error": error.to_string(),
            }),
            "provide a non-empty name of at most 64 characters without control characters",
        )
    })?;
    Ok(Some(normalized))
}

fn map_invocation_error(error: anyhow::Error) -> anyhow::Error {
    let descriptor = describe_runtime_error(&error);
    if descriptor.code == "agent_target_unavailable" {
        return anyhow::Error::from(
            ToolError::new(
                "not_found",
                "agent target was not found or is not available to this caller",
            )
            .with_domain(crate::runtime_error::RuntimeErrorDomain::NotFound)
            .with_recovery_hint(
                "use an agent id already available through the caller's authorized agent context",
            ),
        );
    }
    error
}

#[cfg(any(holon_lib_test_shard = "c", holon_lib_test_shard = "core-a"))]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_subagent_name_can_be_omitted() {
        assert_eq!(validate_new_subagent_name(None).unwrap(), None);
    }

    #[test]
    fn new_subagent_name_is_trimmed_and_kept() {
        assert_eq!(
            validate_new_subagent_name(Some("  feat/research: helper\\notes  ".into())).unwrap(),
            Some("feat/research: helper\\notes".into())
        );
    }

    #[test]
    fn new_subagent_name_rejects_invalid_values_with_typed_error() {
        for (case, name) in [
            ("empty", String::new()),
            ("whitespace", "   ".to_string()),
            ("control_character", "research\u{1}helper".to_string()),
            ("too_long", "x".repeat(65)),
        ] {
            let error = validate_new_subagent_name(Some(name)).expect_err(case);
            let tool_error = error.downcast_ref::<ToolError>().expect("typed tool error");
            assert_eq!(tool_error.kind, "invalid_tool_input", "case={case}");
            let details = tool_error.details.clone().unwrap_or_default();
            assert_eq!(details["field"], "target.name", "case={case}");
        }
    }
}
