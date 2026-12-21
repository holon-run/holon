use super::*;

fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "query-owner".into(),
        identity_incarnation: 1,
    }
}
fn output<'a>(id: &'a [&'a str]) -> TaskQuerySpec<'a> {
    TaskQuerySpec {
        output_task_ids: id,
        ..Default::default()
    }
}

#[test]
fn lease_id_exhaustion_never_wraps_or_leaks_budget() -> Result<()> {
    let registry = TaskQueryRegistry::default();
    registry.0.next.store(u64::MAX - 1, Ordering::Relaxed);
    let last = registry.register(&scope(), 7, output(&["last"]))?;
    assert_eq!(last.0.id, u64::MAX - 1);
    for _ in 0..2 {
        let error = registry
            .register(&scope(), 7, output(&["overflow"]))
            .err()
            .context("exhausted lease ID must be rejected")?;
        assert!(error.to_string().contains("Task query lease ID exhausted"));
        assert_eq!(registry.0.next.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(registry.0.slots.lock().unwrap().len(), 1);
    }
    drop(last);
    assert!(registry.0.slots.lock().unwrap().is_empty());
    Ok(())
}

#[test]
fn snapshot_keeps_only_exact_live_owner_roles_until_original_use_finishes() -> Result<()> {
    let registry = TaskQueryRegistry::default();
    let first = registry.register(&scope(), 7, output(&["first"]))?;
    let old = registry.register(&scope(), 6, output(&["old-epoch"]))?;
    let foreign = InputEvidenceScope {
        identity_incarnation: 2,
        ..scope()
    };
    let successor = registry.register(&foreign, 7, output(&["new-inc"]))?;
    let frozen = registry.snapshot(&scope(), 7)?;
    assert_eq!(frozen.selection, first.selection().clone());
    assert_eq!(
        frozen.selection.required_keys,
        BTreeSet::from([TaskKey::new(TaskFamily::Task, "first")])
    );
    drop(first);
    drop(frozen);
    let next = registry.snapshot(&scope(), 7)?;
    assert_eq!(
        next.selection,
        TaskQuerySelection::default(),
        "durable coverage cannot inherit a dropped query role"
    );
    drop((next, old, successor));
    Ok(())
}

#[test]
fn weak_registry_never_keeps_runtime_or_query_owner_alive() -> Result<()> {
    let registry = TaskQueryRegistry::default();
    let weak = Arc::downgrade(&registry.0);
    let lease = registry.register(&scope(), 1, output(&["held"]))?;
    drop(registry);
    assert!(
        weak.upgrade().is_none(),
        "query must not retain its registry or owner"
    );
    assert_eq!(
        lease.selection().output_task_ids,
        BTreeSet::from(["held".into()])
    );
    drop(lease);
    Ok(())
}

#[test]
fn simultaneous_run_once_sessions_keep_earliest_live_birth_cursor_and_all_roles() -> Result<()> {
    let registry = TaskQueryRegistry::default();
    let required = [TaskKey::new(
        TaskFamily::ResultSettlement,
        "required-result",
    )];
    let first = registry.register(
        &scope(),
        1,
        TaskQuerySpec {
            required_keys: &required,
            output_task_ids: &["output"],
            reply_message_ids: &["reply"],
            parent_turn_ids: &["parent-turn"],
            birth_after: Some(17),
        },
    )?;
    let second = registry.register(
        &scope(),
        1,
        TaskQuerySpec {
            birth_after: Some(31),
            ..Default::default()
        },
    )?;
    let both = registry.snapshot(&scope(), 1)?;
    assert_eq!(both.selection.birth_after, Some(17));
    assert_eq!(
        both.selection.reply_message_ids,
        BTreeSet::from(["reply".into()])
    );
    assert!(both.selection.required_keys.contains(&required[0]));
    assert!(both.selection.parent_turn_ids.contains("parent-turn"));
    drop((both, first));
    let remaining = registry.snapshot(&scope(), 1)?;
    assert_eq!(remaining.selection.birth_after, Some(31));
    assert!(remaining.selection.required_keys.is_empty());
    assert!(remaining.selection.parent_turn_ids.is_empty());
    drop((remaining, second));
    Ok(())
}

#[test]
fn contended_last_drop_reclaims_dead_slots_before_retry() -> Result<()> {
    let registry = TaskQueryRegistry::default();
    let lease = registry.register(&scope(), 1, output(&["released"]))?;
    let slots = registry.0.slots.lock().unwrap();
    drop(lease);
    assert_eq!(slots.len(), 1, "contended last drop leaves a Weak slot");
    drop(slots);
    let empty = registry.snapshot(&scope(), 1)?;
    assert_eq!(empty.selection, TaskQuerySelection::default());
    assert!(registry.0.slots.lock().unwrap().is_empty());
    let retry = registry.register(&scope(), 1, output(&["retry"]))?;
    let read = registry.snapshot(&scope(), 1)?;
    assert_eq!(
        read.selection.output_task_ids,
        BTreeSet::from(["retry".into()])
    );
    drop((read, retry));
    Ok(())
}
