use crate::driver::{
    BudgetConsumption, BudgetLimitKind, PermissionPolicy, PermissionTarget, SideEffectClass,
    TurnBudget,
};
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

    assert_eq!(budget.try_consume(&mut used, &think_req), Ok(()));
    assert_eq!(used.total_calls, 1);
    assert_eq!(used.cost_units, 2);

    assert_eq!(budget.try_consume(&mut used, &tool_req), Ok(()));
    assert_eq!(used.total_calls, 2);
    assert_eq!(used.cost_units, 3);

    assert_eq!(budget.try_consume(&mut used, &think_req), Ok(()));
    assert_eq!(used.total_calls, 3);
    assert_eq!(used.cost_units, 5);

    assert_eq!(
        budget.try_consume(&mut used, &tool_req),
        Err(BudgetLimitKind::TotalCalls)
    );
    assert_eq!(used.total_calls, 3);
    assert_eq!(used.cost_units, 5);
}

#[test]
fn permission_policy_enforces_atomic_authorize_and_classify_without_echoing_tool_names() {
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

    assert_eq!(
        policy.authorize_and_classify(&read_req),
        Ok(SideEffectClass::ReadOnly)
    );
    assert_eq!(
        policy.authorize_and_classify(&write_req),
        Ok(SideEffectClass::Mutating)
    );
    assert_eq!(
        policy.authorize_and_classify(&think_req),
        Ok(SideEffectClass::ReadOnly)
    );

    policy.allowed_tools.remove("SendMsg");
    policy.allow_think = false;
    assert_eq!(
        policy.authorize_and_classify(&write_req),
        Err(PermissionTarget::Tool)
    );
    assert_eq!(
        policy.authorize_and_classify(&think_req),
        Err(PermissionTarget::Think)
    );
    assert_eq!(
        policy.authorize_and_classify(&read_req),
        Ok(SideEffectClass::ReadOnly)
    );
}
