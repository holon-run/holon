use super::*;
use crate::types::{WorkItemDelegationRecord, WorkItemDelegationState};

fn selected(tx: &Transaction<'_>) -> Result<Arc<QualifiedTaskFact>> {
    let scope = super::super::tests::scope();
    let mut task = super::super::tests::task("selected-status", TaskStatus::Cancelled);
    task.kind = TaskKind::WorktreeSubagentTask;
    task.detail = Some(
        serde_json::json!({"child_agent_id":"shared-child","worktree":{"path":"/original","branch":"original"}}),
    );
    let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
    let proof = prepare_task_write_tx(tx, &scope, &keys)?;
    repositories::upsert_task_tx(tx, &task)?;
    let facts = register_task_writes_tx(
        tx,
        &proof,
        &keys,
        &AgentState::new(&scope.agent_id),
        &super::super::tests::request(),
    )?;
    Ok(facts
        .delta
        .records
        .into_iter()
        .find(|r| r.locator.key.id == task.id)
        .unwrap())
}

fn seed_control(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    task: &TaskRecord,
    command: &str,
    fields: Value,
) -> Result<()> {
    let at = repositories::timestamp(task.updated_at);
    let generation = serde_json::json!({"created_at":task.created_at,
            "rejoin":task.rejoin_fence().ok(),"artifact":task.detail.as_ref().unwrap()["worktree"]});
    let evidence = serde_json::json!({
        "detail":{"worktree":fields,"irrelevant":"unused".repeat(4096)},
    });
    tx.execute(
            "INSERT INTO control_command_receipts VALUES(?1,?2,?3,1,'stop','invocation','command',?4,'{}','{}')",
            params![scope.agent_id, scope.identity_incarnation, command, at],
        )?;
    tx.execute(
            "INSERT INTO control_cancellation_obligations VALUES(?1,?2,?3,'worktree','worktree',?4,?5,?6,'completed',?6,'{}',?7)",
            params![scope.agent_id, scope.identity_incarnation, command, task.id, generation.to_string(), at, evidence.to_string()],
        )?;
    Ok(())
}

#[test]
fn selected_status_reads_canonical_cleanup_and_global_delegation_without_shadows() -> Result<()> {
    let (_home, db) = super::super::tests::fresh()?;
    let scope = super::super::tests::scope();
    let task = db.transaction(selected)?;
    let CanonicalTaskFact::Task(body) = &task.fact else {
        unreachable!()
    };
    db.transaction(|tx| {
        tx.execute_batch(
            "DROP TABLE IF EXISTS task_status_control_sources;
                 DROP TABLE IF EXISTS task_status_delegation_sources;
                 DROP TABLE IF EXISTS task_status_source_inventory;",
        )?;
        seed_control(
            tx,
            &scope,
            body,
            "first",
            serde_json::json!({
                "cleanup_status":"retained","changed_files":["original.rs"],"auto_cleaned_up":false
            }),
        )?;
        seed_control(
            tx,
            &scope,
            body,
            "later",
            serde_json::json!({
                "cleanup_reason":"original reason","unrelated_large_field":"unused".repeat(4096)
            }),
        )?;
        Ok(())
    })?;
    for id in ["z-latest", "a-latest"] {
        let record = WorkItemDelegationRecord {
            delegation_id: id.into(),
            parent_agent_id: "another-parent".into(),
            parent_work_item_id: id.into(),
            child_agent_id: "shared-child".into(),
            child_work_item_id: "child-work".into(),
            state: WorkItemDelegationState::Open,
            result_summary: Some("not a status header".repeat(4096)),
            created_at: body.created_at,
            updated_at: body.updated_at,
        };
        db.work_item_delegations().upsert(&record)?;
    }
    let coverage = db.transaction(|tx| {
        let coverage = observe_tx(tx, &scope, std::slice::from_ref(&task))?;
        assert!(delegation_heads_match_tx(
            tx,
            std::slice::from_ref(&task),
            &coverage
        )?);
        sync_child_observers_tx(tx, &scope, std::slice::from_ref(&task))?;
        Ok(coverage)
    })?;
    let head = &coverage.heads[&body.id];
    let observed = head.overlay(&task)?;
    assert_eq!(
        observed.detail.as_ref().unwrap()["worktree"],
        serde_json::json!({"path":"/original","branch":"original","cleanup_status":"retained","changed_files":["original.rs"],"cleanup_reason":"original reason","auto_cleaned_up":false})
    );
    assert_eq!(
        head.child_supervision(&task)?
            .unwrap()
            .parent_work_item_id
            .as_deref(),
        Some("a-latest")
    );
    Ok(())
}

#[test]
fn borrowed_rejoin_comparison_preserves_null_exact_fields_and_long_parent_contract() {
    let mut task = super::super::tests::task("borrowed-fence", TaskStatus::Cancelled);
    assert!(rejoin_matches(&serde_json::json!({"rejoin":null}), &task));
    assert!(!rejoin_matches(&serde_json::json!({}), &task));
    task.detail = Some(
        serde_json::json!({"rejoin_obligation_id":task.id,"rejoin_generation":7,"parent_turn_id":"parent".repeat(16_384)}),
    );
    let mut generation = serde_json::json!({"rejoin":task.rejoin_fence().ok()});
    assert!(rejoin_matches(&generation, &task));
    generation["rejoin"]["unrelated"] = serde_json::json!(true);
    assert!(!rejoin_matches(&generation, &task));
    generation["rejoin"]
        .as_object_mut()
        .unwrap()
        .remove("unrelated");
    generation["rejoin"]["generation"] = serde_json::json!(8);
    assert!(!rejoin_matches(&generation, &task));
    task.detail.as_mut().unwrap()["rejoin_generation"] = serde_json::json!(0);
    assert!(
        !rejoin_matches(&serde_json::json!({"rejoin":null}), &task),
        "an invalid marker is not a legacy unbound metadata authority"
    );
}
#[test]
fn inert_status_head_moves_its_owned_strings_but_dynamic_heads_are_reobserved() -> Result<()> {
    let (_home, db) = super::super::tests::fresh()?;
    let scope = super::super::tests::scope();
    db.transaction(|tx| {
        let task = super::super::tests::task("inert-status", TaskStatus::Completed);
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
        let proof = prepare_task_write_tx(tx, &scope, &keys)?;
        repositories::upsert_task_tx(tx, &task)?;
        let facts = register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &AgentState::new(&scope.agent_id),
            &super::super::tests::request(),
        )?;
        let records = facts.delta.records;
        let mut old = observe_tx(tx, &scope, &records)?;
        let expected = old.clone();
        let pointer = old.heads[&task.id].task.key.id.as_ptr();
        let next = observe_with_reused_heads_tx(tx, &scope, &records, Some(&mut old))?;
        assert!(old.heads.is_empty());
        assert_eq!(next, expected);
        assert_eq!(next.heads[&task.id].task.key.id.as_ptr(), pointer);
        let dynamic = selected(tx)?;
        let mut old = observe_tx(tx, &scope, std::slice::from_ref(&dynamic))?;
        let expected = old.clone();
        let next = observe_with_reused_heads_tx(
            tx,
            &scope,
            std::slice::from_ref(&dynamic),
            Some(&mut old),
        )?;
        assert_eq!(next, expected);
        assert_eq!(old, expected);
        Ok(())
    })
}
