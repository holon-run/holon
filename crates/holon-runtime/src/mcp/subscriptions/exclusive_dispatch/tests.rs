use super::*;
use std::path::PathBuf;

#[test]
fn route_predicate_matches_all_shared_contract_vectors() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/exclusive-event-sources/routing-and-auth.json");
    let raw = std::fs::read_to_string(&path).expect("read routing-and-auth.json");
    let doc: Value = serde_json::from_str(&raw).expect("parse routing-and-auth.json");

    let cases = doc["matchingCases"].as_array().expect("matchingCases");
    assert!(!cases.is_empty());

    for case in cases {
        let case_id = case["id"].as_str().unwrap();
        let subs = case["subscriptions"].as_array().unwrap();
        let events = case["events"].as_array().unwrap();
        for event in events {
            let source_event_id = event["sourceEventId"].as_str().unwrap();
            let eligible: Vec<String> =
                serde_json::from_value(event["eligibleDescriptors"].clone()).unwrap();
            let routing_keys: BTreeMap<String, Vec<String>> =
                serde_json::from_value(event["routingKeys"].clone()).unwrap();
            let expected: Vec<String> =
                serde_json::from_value(event["expectedMatchedBindings"].clone()).unwrap();
            let group_key = event
                .get("inboxHints")
                .and_then(|h| h.get("groupKey"))
                .and_then(Value::as_str);

            let mut matched = Vec::new();
            for sub in subs {
                let binding_id = sub["bindingId"].as_str().unwrap();
                let status = sub["status"].as_str().unwrap();
                let agent_alive = sub["agentAlive"].as_bool().unwrap();
                let gen = sub["bindingGeneration"].as_u64().unwrap();
                let snap_gen = sub
                    .get("snapshotBindingGeneration")
                    .and_then(Value::as_u64)
                    .unwrap_or(gen);
                if status != "active" || !agent_alive || gen != snap_gen {
                    continue;
                }
                let event_name = sub["eventName"].as_str().unwrap();
                let has_grant = if let Some(grant) = sub.get("grant") {
                    let enabled = grant["installationEnabled"].as_bool().unwrap_or(false);
                    let conn_ok = grant["connectorId"].as_str() == sub["connectorId"].as_str();
                    let ev_ok = grant["allowedEvents"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(event_name)));
                    let mode_ok = grant["allowedDeliveryModes"].as_array().is_some_and(|a| {
                        a.iter().any(|v| v.as_str() == sub["deliveryMode"].as_str())
                    });
                    enabled && conn_ok && ev_ok && mode_ok
                } else {
                    sub["hasGrant"].as_bool().unwrap_or(false)
                };
                if !has_grant {
                    continue;
                }
                if !eligible.iter().any(|d| d == event_name) {
                    continue;
                }
                let route: RoutePredicate =
                    serde_json::from_value(sub["route"].clone()).expect("valid predicate");
                if !eval_route_predicate(&route, &routing_keys) {
                    continue;
                }
                if let Some(raw_filters) = sub.get("filters") {
                    let filters = BindingFilters::from_config(&json!({ "filters": raw_filters }))
                        .expect("valid filters");
                    let provenance = json!({"authority_class": "integration_signal"});
                    let incoming = IncomingEvent {
                        external_event_id: Some(source_event_id),
                        business_keys: Default::default(),
                        source: "mcp:test",
                        event_name,
                        subject: None,
                        group_key,
                        wake_class: WakeClass::Windowed,
                        summary: "test",
                        provenance: &provenance,
                        occurred_at: Utc::now(),
                        payload: None,
                    };
                    if !filters.receives(incoming) {
                        continue;
                    }
                }
                matched.push(binding_id.to_owned());
            }
            assert_eq!(
                matched, expected,
                "mismatch for case={case_id}, event={source_event_id}"
            );
        }
    }
}
