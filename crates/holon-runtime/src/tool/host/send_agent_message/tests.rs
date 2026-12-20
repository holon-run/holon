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
