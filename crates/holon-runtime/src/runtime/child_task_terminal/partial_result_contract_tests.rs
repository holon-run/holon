use super::*;
#[test]
fn only_the_exact_original_partial_contract_and_result_turn_are_normalized() -> Result<()> {
    let at = Utc::now();
    let original = TaskRecord {
        id: "original-partial".into(),
        agent_id: "owner".into(),
        kind: crate::types::TaskKind::ActorInvocation,
        status: TaskStatus::Queued,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        recovery: None,
        detail: Some(
            serde_json::json!({"rejoin_obligation_id":"original-partial","rejoin_generation":1}),
        ),
    };
    let message = MessageEnvelope {
        turn_id: Some("result-provenance".into()),
        metadata: Some(serde_json::json!({"task_detail":{}})),
        ..MessageEnvelope::new(
            "owner",
            crate::types::MessageKind::TaskResult,
            crate::types::MessageOrigin::Task {
                task_id: original.id.clone(),
            },
            crate::types::AuthorityClass::RuntimeInstruction,
            crate::types::Priority::Next,
            crate::types::MessageBody::Text {
                text: "actual result".into(),
            },
        )
    };
    let mut terminal = original.clone();
    terminal.status = TaskStatus::Completed;
    terminal.detail.as_mut().unwrap()["parent_turn_id"] = serde_json::json!("result-provenance");
    let mut accepted = terminal.clone();
    let mut wire = message.clone();
    assert!(normalize_original_partial_result_contract(
        &original,
        &mut accepted,
        &mut wire
    )?);
    assert!(same_generation(&original, &accepted));
    assert_eq!(wire.turn_id, message.turn_id);
    let mut changed_partial = original.clone();
    changed_partial.detail.as_mut().unwrap()["rejoin_generation"] = serde_json::json!(2);
    assert!(
        !same_generation(&original, &changed_partial),
        "different valid partial generations are not None==None"
    );
    for (key, value) in [
        ("rejoin_obligation_id", serde_json::Value::Null),
        ("rejoin_generation", serde_json::json!(0)),
        ("parent_turn_id", serde_json::Value::Null),
    ] {
        let mut invalid = original.clone();
        invalid.detail.as_mut().unwrap()[key] = value;
        assert!(
            !same_generation(&invalid, &invalid),
            "invalid raw contract must not fold to None"
        );
    }

    assert!(accepted
        .detail
        .as_ref()
        .unwrap()
        .get("parent_turn_id")
        .is_none());
    for (key, value) in [
        ("rejoin_obligation_id", serde_json::json!("foreign")),
        ("rejoin_generation", serde_json::json!(2)),
        ("rejoin_generation", serde_json::Value::Null),
        ("parent_turn_id", serde_json::json!("foreign-parent")),
        ("parent_turn_id", serde_json::Value::Null),
    ] {
        let mut wrong = terminal.clone();
        wrong.detail.as_mut().unwrap()[key] = value;
        assert!(
            normalize_original_partial_result_contract(&original, &mut wrong, &mut message.clone())
                .is_err(),
            "{key}"
        );
    }
    let mut complete = original.clone();
    complete.detail.as_mut().unwrap()["parent_turn_id"] = serde_json::json!("original-parent");
    let mut wrong = terminal.clone();
    assert!(!normalize_original_partial_result_contract(
        &complete,
        &mut wrong,
        &mut message.clone()
    )?);
    assert!(
        !same_generation(&complete, &wrong),
        "an effective original fence must remain strict"
    );
    for detail in [
        serde_json::json!({"rejoin_obligation_id":"foreign","rejoin_generation":1}),
        serde_json::json!({"rejoin_obligation_id":"original-partial","rejoin_generation":0}),
        serde_json::json!({"rejoin_obligation_id":"original-partial"}),
        serde_json::json!({"rejoin_generation":1}),
        serde_json::json!({"rejoin_obligation_id":"original-partial","rejoin_generation":1,"parent_turn_id":null}),
    ] {
        let mut invalid = original.clone();
        invalid.detail = Some(detail);
        let mut wrong = terminal.clone();
        assert!(!normalize_original_partial_result_contract(
            &invalid,
            &mut wrong,
            &mut message.clone()
        )?);
    }
    Ok(())
}
