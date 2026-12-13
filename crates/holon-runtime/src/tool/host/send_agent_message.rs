use super::success_from_value;
use crate::host_registry::validate_agent_id_format;
use crate::runtime::RuntimeHandle;
use crate::runtime_error::describe_runtime_error;
use crate::tool::error::ToolError;
use crate::tool::helpers::invalid_tool_input;
use crate::tool::helpers::parse_tool_args;
use crate::tool::helpers::validate_non_empty;
use crate::tool::spec::ToolExecutionContext;
use crate::types::AgentMessageSendRequest;
use crate::types::AuthorityClass;
use crate::types::MessageBody;
use crate::types::Priority;
use anyhow::Result;
use serde_json::Value;

pub(crate) use holon_tools::builtins::send_agent_message::*;

/// Separator joining the assistant round id and the tool call id inside the
/// delivery idempotency key. It never appears in runtime transcript ids or
/// provider-synthesized tool-use ids, so the composed key stays unambiguous.
const IDEMPOTENCY_KEY_ROUND_SEPARATOR: &str = "#";

/// Compose the agent message delivery idempotency key for a tool call.
///
/// The runtime owns delivery idempotency, and provider transports can
/// synthesize tool-use ids that repeat across rounds (Gemini shapes
/// `{tool}__holon_gemini_call_{index}`). Keying on the assistant round that
/// issued the call keeps same-round crash-recovery replays idempotent while
/// cross-round sends with an identical tool call id admit as independent
/// deliveries. Without an assistant round the legacy bare tool call id key is
/// preserved (known cross-round collision boundary).
fn delivery_idempotency_key(context: &ToolExecutionContext, tool_call_id: &str) -> String {
    match context.assistant_round_id.as_deref() {
        Some(assistant_round_id) => {
            format!("{assistant_round_id}{IDEMPOTENCY_KEY_ROUND_SEPARATOR}{tool_call_id}")
        }
        None => tool_call_id.to_string(),
    }
}

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    authority_class: &AuthorityClass,
    tool_call_id: &str,
    input: &Value,
    context: &ToolExecutionContext,
) -> Result<crate::tool::ToolResult> {
    let args: SendAgentMessageArgs = parse_tool_args(NAME, input)?;
    let agent_id = validate_non_empty(args.agent_id, NAME, "agent_id")?;
    if let Err(error) = validate_agent_id_format(&agent_id) {
        return Err(invalid_tool_input(
            NAME,
            format!("SendAgentMessage requires a valid `agent_id`: {error}"),
            serde_json::json!({
                "field": "agent_id",
                "validation_error": error.to_string(),
            }),
            "provide a valid existing agent id",
        ));
    }
    let message = validate_non_empty(args.message, NAME, "message")?;
    let reply_context_id = args
        .reply_context_id
        .map(|id| validate_non_empty(id, NAME, "reply_context_id"))
        .transpose()?;
    let receipt = runtime
        .agent_messaging_service()
        .send(
            AgentMessageSendRequest {
                target_agent_id: agent_id,
                content: MessageBody::Text { text: message },
                client_idempotency_key: delivery_idempotency_key(context, tool_call_id),
                correlation_id: None,
                causation_id: None,
                requested_priority: Some(Priority::Normal),
                forward: args.forward,
                reply_context_id,
            },
            authority_class.clone(),
        )
        .await
        .map_err(map_send_error)?;
    let mut value = serde_json::to_value(&receipt)?;
    value["summary_text"] = Value::String(format!(
        "accepted message delivery {} for agent {}",
        receipt.delivery_id, receipt.target_agent_id
    ));
    Ok(success_from_value(NAME, value))
}

fn map_send_error(error: anyhow::Error) -> anyhow::Error {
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

    fn context_with_round(assistant_round_id: Option<&str>) -> ToolExecutionContext {
        ToolExecutionContext {
            assistant_round_id: assistant_round_id.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn delivery_idempotency_key_scopes_to_the_assistant_round() {
        // Gemini shape: the first tool call of every round synthesizes the
        // same id, so only the round component separates the keys.
        let context = context_with_round(Some("tr_round_one"));
        assert_eq!(
            delivery_idempotency_key(&context, "SendAgentMessage__holon_gemini_call_0"),
            "tr_round_one#SendAgentMessage__holon_gemini_call_0"
        );
    }

    #[test]
    fn delivery_idempotency_key_changes_across_rounds_for_the_same_tool_call_id() {
        let round_one = context_with_round(Some("tr_round_one"));
        let round_two = context_with_round(Some("tr_round_two"));
        let key_one = delivery_idempotency_key(&round_one, "SendAgentMessage__holon_gemini_call_0");
        let key_two = delivery_idempotency_key(&round_two, "SendAgentMessage__holon_gemini_call_0");
        assert_ne!(key_one, key_two);
    }

    #[test]
    fn delivery_idempotency_key_falls_back_to_the_bare_tool_call_id() {
        let context = context_with_round(None);
        assert_eq!(
            delivery_idempotency_key(&context, "toolu_bare-legacy"),
            "toolu_bare-legacy"
        );
    }
}
