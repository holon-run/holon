use crate::driver::{BudgetConsumption, PermissionPolicy, SideEffectClass, TurnBudget};
use crate::protocol::ScriptRequest;
use serde_json::json;

#[test]
fn shared_turn_budget_tracks_mixed_think_and_tool_requests_without_reset() {
    let budget = TurnBudget {
        max_total_calls: 3,
        max_think_calls: Some(2),
        max_tool_calls: Some(2),
        max_cost_units: Some(5),
        think_cost_units: 2,
        tool_cost_units: 1,
    };
    let mut used = BudgetConsumption::default();

    let think_req = ScriptRequest::Think {
        input: json!({ "q": 1 }),
    };
    let tool_req = ScriptRequest::Tool {
        name: "ListItems".to_string(),
        args: json!({}),
    };

    assert!(budget.try_consume(&mut used, &think_req).is_ok());
    assert_eq!(used.total_calls, 1);
    assert_eq!(used.cost_units, 2);

    assert!(budget.try_consume(&mut used, &tool_req).is_ok());
    assert_eq!(used.total_calls, 2);
    assert_eq!(used.cost_units, 3);

    // Second think brings cost to 5 (allowed) and total_calls to 3
    assert!(budget.try_consume(&mut used, &think_req).is_ok());
    assert_eq!(used.total_calls, 3);
    assert_eq!(used.cost_units, 5);

    // 4th request exceeds max_total_calls and leaves consumption unchanged
    assert!(budget.try_consume(&mut used, &tool_req).is_err());
    assert_eq!(used.total_calls, 3);
    assert_eq!(used.cost_units, 5);
}

#[test]
fn permission_policy_enforces_live_tool_and_think_grants_and_mutating_tags() {
    let mut policy = PermissionPolicy::allow_all_tools(["ReadDoc"]).with_mutating_tool("SendMsg");

    let read_req = ScriptRequest::Tool {
        name: "ReadDoc".to_string(),
        args: json!({}),
    };
    let write_req = ScriptRequest::Tool {
        name: "SendMsg".to_string(),
        args: json!({}),
    };
    let think_req = ScriptRequest::Think { input: json!("hi") };

    assert_eq!(policy.side_effect_of(&read_req), SideEffectClass::ReadOnly);
    assert_eq!(policy.side_effect_of(&write_req), SideEffectClass::Mutating);
    assert!(policy.authorize(&read_req).is_ok());
    assert!(policy.authorize(&write_req).is_ok());
    assert!(policy.authorize(&think_req).is_ok());

    // Revoke SendMsg and think
    policy.allowed_tools.remove("SendMsg");
    policy.allow_think = false;
    assert!(policy.authorize(&write_req).is_err());
    assert!(policy.authorize(&think_req).is_err());
    assert!(policy.authorize(&read_req).is_ok());
}
