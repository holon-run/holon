use super::tests::*;
use super::*;
use crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger;
use crate::types::TaskStatus;

fn query(after: Option<u64>, replies: &[&str]) -> TaskDomainLoadRequest {
    let mut request = request();
    request.record_limit = MAX_RECORDS;
    request.byte_limit = 8 * 1024 * 1024;
    request.query.birth_after = after;
    request
        .query
        .reply_message_ids
        .extend(replies.iter().map(|id| id.to_string()));
    request
}
fn actual_tasks(
    tx: &Transaction<'_>,
    values: &[crate::types::TaskRecord],
    load: &TaskDomainLoadRequest,
) -> Result<CommittedTaskFacts> {
    let keys = values
        .iter()
        .map(|task| TaskKey::new(TaskFamily::Task, &task.id))
        .collect();
    let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
    for task in values {
        repositories::upsert_task_tx(tx, task)?;
    }
    let state = ContextDurableRead::new(tx, &scope().agent_id)
        .scope_facts()?
        .state
        .context("actual State missing")?;
    register_task_writes_tx(tx, &proof, &keys, &state, load)
}

#[test]
fn native_task_births_are_complete_beyond_terminal_window_and_updates_keep_the_cursor() -> Result<()>
{
    let (_home, db) = fresh()?;
    let values = (0..130)
        .map(|i| task(&format!("born-{i:03}"), TaskStatus::Completed))
        .collect::<Vec<_>>();
    let load = query(Some(0), &[]);
    db.transaction(|tx| {
        tx.execute_batch(
            "DROP TABLE IF EXISTS task_query_task_births; DROP TABLE IF EXISTS task_query_birth_cursors;",
        )?;
        let facts = actual_tasks(tx, &values, &load)?;
        assert_eq!(facts.delta.revision, facts.delta.base_revision + 1);
        assert_eq!(facts.delta.coverage.query.birth_cursor, Some(130));
        assert_eq!(facts.delta.coverage.query.born_task_seqs.len(), 130);
        let scope = scope();
        let sequences = tx
            .prepare(
                "SELECT task_birth_seq FROM tasks
                 WHERE owner_agent_id=?1 AND identity_incarnation=?2
                 ORDER BY task_birth_seq",
            )?
            .query_map(params![scope.agent_id, scope.identity_incarnation], |row| {
                row.get::<_, u64>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(sequences, (1..=130).collect::<Vec<_>>());
        Ok(())
    })?;
    let captured = db.transaction(|tx| {
        let domain = prepare_task_domain_snapshot_tx(tx, &scope(), &load)?
            .require_current()?
            .resident;
        assert_eq!(
            domain
                .capture(&TaskCaptureRequest::current())?
                .records
                .len(),
            128
        );
        domain.capture_query(&load.query)
    })?;
    db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE tasks RENAME TO tasks_birth_capture_forbidden")?;
        Ok(())
    })?;
    assert_eq!(captured.task_birth_cursor()?, 130);
    assert_eq!(captured.born_task_ids_after(0)?.count(), 130);
    assert_eq!(
        captured.born_task_ids_after(129)?.collect::<Vec<_>>(),
        vec!["born-129"]
    );
    Ok(())
}

#[test]
fn existing_task_update_and_failed_original_tx_do_not_allocate_another_birth() -> Result<()> {
    let (_home, db) = fresh()?;
    let original = task("one-native-id", TaskStatus::Queued);
    db.transaction(|tx| {
        actual_tasks(tx, std::slice::from_ref(&original), &query(Some(0), &[]))?;
        Ok(())
    })?;
    let mut updated = original.clone();
    updated.status = TaskStatus::Running;
    updated.updated_at += chrono::Duration::seconds(1);
    db.transaction(|tx| {
        let facts = actual_tasks(tx, std::slice::from_ref(&updated), &query(Some(0), &[]))?;
        assert_eq!(facts.delta.coverage.query.birth_cursor, Some(1));
        Ok(())
    })?;
    let error = db
        .transaction::<()>(|tx| {
            actual_tasks(
                tx,
                &[task("rolled-back-native-id", TaskStatus::Queued)],
                &query(Some(0), &[]),
            )?;
            anyhow::bail!("original receipt fault")
        })
        .unwrap_err();
    assert!(error.to_string().contains("receipt fault"));
    db.transaction(|tx| {
        let domain = prepare_task_domain_snapshot_tx(tx, &scope(), &query(Some(0), &[]))?
            .require_current()?
            .resident;
        let capture = domain.capture_query(&query(Some(0), &[]).query)?;
        assert_eq!(capture.task_birth_cursor()?, 1);
        assert_eq!(
            capture.born_task_ids_after(0)?.collect::<Vec<_>>(),
            vec!["one-native-id"]
        );
        Ok(())
    })
}

#[test]
fn sqlite_upgrade_task_ids_have_birth_zero_without_late_adoption() -> Result<()> {
    let (_home, db) = legacy(true, |tx| {
        repositories::upsert_task_tx(tx, &task("original-fixed", TaskStatus::Completed))?;
        repositories::upsert_task_tx(tx, &task("second-fixed", TaskStatus::Completed))?;
        Ok(())
    })?;
    db.transaction(|tx| {
        repositories::upsert_task_tx(tx, &task("raw-late-id", TaskStatus::Completed))?;
        let domain = prepare_task_domain_snapshot_tx(tx, &scope(), &query(Some(0), &[]))?
            .require_current()?
            .resident;
        let capture = domain.capture_query(&query(Some(0), &[]).query)?;
        assert_eq!(capture.task_birth_cursor()?, 0);
        assert_eq!(capture.born_task_ids_after(0)?.count(), 0);
        for id in ["original-fixed", "second-fixed"] {
            let key = TaskKey::new(TaskFamily::Task, id);
            assert_eq!(
                publication(tx, &scope(), &key)?.map(|record| record.availability),
                Some(TaskAvailability::Present)
            );
            let birth: Option<u64> = tx.query_row(
                "SELECT task_birth_seq FROM tasks WHERE task_id=?1",
                [id],
                |row| row.get(0),
            )?;
            assert_eq!(birth, None);
        }
        assert!(
            publication(tx, &scope(), &TaskKey::new(TaskFamily::Task, "raw-late-id"))?.is_none()
        );
        Ok(())
    })
}

#[test]
fn completed_reply_relation_is_complete_beyond_128_and_observes_empty_and_pruned() -> Result<()> {
    let (_home, db) = fresh()?;
    let values = (0..130)
        .map(|i| {
            let mut task = task(&format!("reply-task-{i:03}"), TaskStatus::Completed);
            task.kind = crate::types::TaskKind::AgentMessageWait;
            task.detail = Some(serde_json::json!({"message_id":"original-reply"}));
            task
        })
        .collect::<Vec<_>>();
    let load = query(None, &["original-reply", "observed-empty-reply"]);
    db.transaction(|tx| {
        actual_tasks(tx, &values, &load)?;
        Ok(())
    })?;
    let original = db.transaction(|tx| {
        let domain = prepare_task_domain_snapshot_tx(tx, &scope(), &load)?
            .require_current()?
            .resident;
        let capture = domain.capture_query(&load.query)?;
        assert_eq!(capture.reply_task_ids("original-reply")?.len(), 130);
        assert!(capture.reply_task_ids("observed-empty-reply")?.is_empty());
        assert!(capture.reply_task_ids("unobserved-reply").is_err());
        Ok(capture)
    })?;
    db.transaction(|tx| {
        let keys=BTreeSet::from([TaskKey::new(TaskFamily::Task,"reply-task-000")]);
        let proof=prepare_task_write_tx(tx,&scope(),&keys)?;
        tx.execute("DELETE FROM tasks WHERE task_id='reply-task-000'",[])?;
        let state=ContextDurableRead::new(tx,&scope().agent_id).scope_facts()?.state.unwrap();
        register_task_writes_tx(tx,&proof,&keys,&state,&load)?;
        let current=prepare_task_domain_snapshot_tx(tx,&scope(),&load)?.require_current()?.resident.capture_query(&load.query)?;
        assert!(matches!(current.reply_task_ids("original-reply").unwrap_err().downcast_ref::<TaskReadError>(),Some(TaskReadError::UnavailableQuery(key)) if key.id=="reply-task-000"));
        assert_eq!(original.reply_task_ids("original-reply")?.len(),130);
        Ok(())
    })
}

#[test]
fn reply_prune_ids_are_charged_as_task_metadata() -> Result<()> {
    let (_home, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let big = "x".repeat(64 * 1024);
    db.transaction(|tx| {
        let scope = scope();
        tx.execute(
            "INSERT INTO task_prune_tombstones
                (agent_id,identity_incarnation,family,record_id,prune_revision,reply_message_id)
             VALUES(?1,1,'task',?2,1,'budget-reply')",
            params![scope.agent_id, big],
        )?;
        let load = query(None, &["budget-reply"]);
        let mut material = read_preparation::TaskReadMaterial::new(&scope, &load, Some(&ledger));
        let observed = query_relations::observe_tx(tx, &scope, &load.query, &mut material)?;
        assert!(observed.reply_task_ids["budget-reply"].contains(&big));
        assert!(material.material_estimate().bytes >= big.len());
        Ok(())
    })?;
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn query_capture_holds_only_selected_arcs_and_releases_weak_budget_at_last_drop() -> Result<()> {
    let (_home, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let load = query(Some(0), &[]);
    db.transaction(|tx| {
        actual_tasks(tx, &[task("weak-born", TaskStatus::Queued)], &load)?;
        Ok(())
    })?;
    let domain = db.transaction(|tx| {
        Ok(
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &load, &ledger)?
                .require_current()?
                .resident,
        )
    })?;
    let weak = Arc::downgrade(&domain.capture_query(&load.query)?.records[0]);
    let capture = domain.capture_query(&load.query)?;
    drop(domain);
    assert!(weak.upgrade().is_some());
    assert_eq!(
        capture.born_task_ids_after(0)?.collect::<Vec<_>>(),
        vec!["weak-born"]
    );
    assert!(ledger.report()?.observed_bytes > 0);
    drop(capture);
    assert!(weak.upgrade().is_none());
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn terminal_live_birth_and_reply_relations_are_current_under_real_tiny_history_ledger() -> Result<()>
{
    use crate::runtime::input_evidence_budget::InputMemoryCategory;
    for reply in [false, true] {
        let (_home, db) = fresh()?;
        let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits {
            history_per_agent_bytes: 1024,
            history_host_bytes: 1024,
            ..Default::default()
        })?;
        let values = (0..130)
            .map(|i| {
                let mut record = task(&format!("current-terminal-{i:03}"), TaskStatus::Completed);
                if reply {
                    record.kind = crate::types::TaskKind::AgentMessageWait;
                    record.detail = Some(serde_json::json!({"message_id":"live-reply"}));
                }
                record
            })
            .collect::<Vec<_>>();
        let load = if reply {
            query(None, &["live-reply"])
        } else {
            query(Some(0), &[])
        };
        db.transaction(|tx| {
            actual_tasks(tx, &values, &load)?;
            Ok(())
        })?;
        let domain = db.transaction(|tx| {
            Ok(
                prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &load, &ledger)?
                    .require_current()?
                    .resident,
            )
        })?;
        let report = ledger.report()?;
        assert_eq!(
            report
                .categories
                .get(&InputMemoryCategory::History)
                .map_or(0, |usage| usage.bytes),
            0
        );
        assert!(
            report
                .categories
                .get(&InputMemoryCategory::Current)
                .unwrap()
                .bytes
                > 1024
        );
        let capture = domain.capture_query(&load.query)?;
        assert_eq!(capture.records.len(), 130);
        drop(domain);
        if reply {
            assert_eq!(capture.reply_task_ids("live-reply")?.len(), 130);
        } else {
            assert_eq!(capture.born_task_ids_after(0)?.count(), 130);
        }
        drop(capture);
        assert_eq!(ledger.report()?.observed_bytes, 0);
    }
    Ok(())
}

#[test]
fn next_actual_ack_without_query_role_demotes_terminal_bodies_to_history_and_backpressures(
) -> Result<()> {
    use crate::runtime::input_evidence_budget::InputMemoryCategory;
    let (_home, db) = fresh()?;
    let tiny = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits {
        history_per_agent_bytes: 1024,
        history_host_bytes: 1024,
        ..Default::default()
    })?;
    let live = query(Some(0), &[]);
    let values = (0..130)
        .map(|i| task(&format!("released-terminal-{i:03}"), TaskStatus::Completed))
        .collect::<Vec<_>>();
    db.transaction(|tx| {
        actual_tasks(tx, &values, &live)?;
        Ok(())
    })?;
    let original = db.transaction(|tx| {
        Ok(
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &live, &tiny)?
                .require_current()?
                .resident,
        )
    })?;
    let next = task("next-after-role-release", TaskStatus::Queued);
    let ordinary = query(None, &[]);
    let committed = db.transaction(|tx| {
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &next.id)]);
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        repositories::upsert_task_tx(tx, &next)?;
        let state = ContextDurableRead::new(tx, &scope().agent_id)
            .scope_facts()?
            .state
            .unwrap();
        register_task_writes_with_budget_tx(tx, &proof, &keys, &state, &ordinary, &tiny)
    })?;
    drop(committed);
    assert_eq!(original.coverage().query.birth_cursor, Some(130));
    db.transaction(|tx| {
        assert!(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1)",
            [&next.id],
            |row| row.get::<_, bool>(0)
        )?);
        assert_eq!(
            loader::current_coverage(tx, &scope())?
                .unwrap()
                .query
                .birth_cursor,
            Some(131)
        );
        Ok(())
    })?;
    drop(original);
    assert_eq!(tiny.report()?.observed_bytes, 0);
    let roomy = InputEvidenceBudgetLedger::new(Default::default())?;
    let final_domain = db.transaction(|tx| {
        actual_tasks(tx, std::slice::from_ref(&next), &ordinary)?;
        Ok(
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &ordinary, &roomy)?
                .require_current()?
                .resident,
        )
    })?;
    assert!(final_domain.coverage().query.born_task_seqs.is_empty());
    let report = roomy.report()?;
    assert!(
        report
            .categories
            .get(&InputMemoryCategory::History)
            .unwrap()
            .bytes
            > 1024
    );
    assert_eq!(
        final_domain
            .capture(&TaskCaptureRequest::current())?
            .records
            .len(),
        129
    );
    drop(final_domain);
    assert_eq!(roomy.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn canonical_reply_query_does_not_rescan_fixed_members_or_lose_pruned_replies() -> Result<()> {
    let mut original = task("fixed-query-once", TaskStatus::Running);
    original.kind = crate::types::TaskKind::AgentMessageWait;
    let (_home, db) = legacy(true, |tx| {
        repositories::upsert_task_tx(tx, &original)?;
        Ok(())
    })?;
    let mut current = original.clone();
    current.status = TaskStatus::Completed;
    current.updated_at += chrono::Duration::seconds(1);
    let parent = "task-original-parent";
    current.detail = Some(serde_json::json!({
        "message_id":"actual-new-reply",
        "parent_turn_id":parent
    }));
    let mut load = query(None, &["actual-new-reply", "original-observed-empty"]);
    load.query.parent_turn_ids.insert(parent.into());
    db.transaction(|tx| {
        // A real ACK supersedes the older fixed observation.
        actual_tasks(tx,std::slice::from_ref(&current),&load)?;
        let row:(String,Option<u64>)=tx.query_row("SELECT json_extract(payload_json,'$.detail.message_id'),task_birth_seq FROM tasks WHERE owner_agent_id=?1 AND identity_incarnation=?2 AND task_id=?3",params![scope().agent_id,scope().identity_incarnation,current.id],|row|Ok((row.get(0)?,row.get(1)?)))?;
        assert_eq!(row,("actual-new-reply".into(),None));
        let legacy_tables = tx
            .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name GLOB 'task_query_*'
                      ORDER BY name='task_query_fixed_manifests', name")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(legacy_tables.iter().any(|name| name == "task_query_task_members"));
        tx.execute_batch("DROP TABLE IF EXISTS task_output_fixed_input_prunes")?;
        for table in legacy_tables {
            tx.execute_batch(&format!("DROP TABLE \"{}\"", table.replace('"', "\"\"")))?;
        }
        for _ in 0..2 {
            let capture=prepare_task_domain_snapshot_tx(tx,&scope(),&load)?.require_current()?.resident.capture_query(&load.query)?;
            assert_eq!(capture.reply_task_ids("actual-new-reply")?.len(),1);
            assert!(capture.reply_task_ids("original-observed-empty")?.is_empty());
            assert!(capture.parent_turn_task_headers(parent)?.contains_key(&current.id));
        }
        let keys=BTreeSet::from([TaskKey::new(TaskFamily::Task,&current.id)]);
        let proof=prepare_task_write_tx(tx,&scope(),&keys)?;
        tx.execute("DELETE FROM tasks WHERE task_id=?1",[&current.id])?;
        let state=ContextDurableRead::new(tx,&scope().agent_id).scope_facts()?.state.unwrap();
        register_task_writes_tx(tx,&proof,&keys,&state,&load)?;
        let retained: (Option<String>, Option<String>) = tx.query_row(
            "SELECT reply_message_id,parent_turn_id FROM task_prune_tombstones
             WHERE agent_id=?1 AND identity_incarnation=?2 AND family='task' AND record_id=?3",
            params![scope().agent_id,scope().identity_incarnation,current.id],
            |row| Ok((row.get(0)?,row.get(1)?)),
        )?;
        assert_eq!(retained.0.as_deref(),Some("actual-new-reply"));
        assert_eq!(retained.1.as_deref(),Some(parent));
        Ok(())
    })?;
    db.transaction(|tx| {
        let scope = scope();
        let domain = prepare_task_domain_snapshot_tx(tx, &scope, &load)?
            .require_current()?
            .resident;
        let key = TaskKey::new(TaskFamily::Task, &current.id);
        assert_eq!(
            domain.coverage().observations.get(&key),
            Some(&TaskAvailability::Pruned)
        );
        assert!(domain.coverage().query.parent_turn_tasks[parent].is_empty());
        assert!(domain.coverage().query.pruned_parent_turn_tasks[parent].contains(&current.id));
        let capture = domain.capture_query(&load.query)?;
        for error in [
            capture.reply_task_ids("actual-new-reply").unwrap_err(),
            capture.parent_turn_task_headers(parent).unwrap_err(),
        ] {
            assert!(matches!(
                error.downcast_ref::<TaskReadError>(),
                Some(TaskReadError::UnavailableQuery(actual)) if *actual == key
            ));
        }
        assert!(capture
            .reply_task_ids("original-observed-empty")?
            .is_empty());

        let mut successor = identity();
        successor.incarnation = 2;
        crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &successor)?;
        let next = InputEvidenceScope {
            identity_incarnation: 2,
            ..scope
        };
        let domain = prepare_task_domain_snapshot_tx(tx, &next, &load)?
            .require_current()?
            .resident;
        let capture = domain.capture_query(&load.query)?;
        assert!(capture.reply_task_ids("actual-new-reply")?.is_empty());
        assert!(capture.parent_turn_task_headers(parent)?.is_empty());
        Ok(())
    })
}

#[test]
fn readonly_task_load_does_not_need_or_recreate_retired_source_inventory() -> Result<()> {
    let (_home, db) = fresh()?;
    db.transaction(|tx| {
        prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        tx.execute_batch("DROP TABLE IF EXISTS task_message_source_inventory")?;
        Ok(())
    })?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    db.with_read(|connection| {
        let tx = connection.transaction()?;
        load_task_domain_snapshot_with_budget_tx(&tx, &scope(), &request(), &ledger)?
            .require_current()?;
        assert!(!tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='task_message_source_inventory')",
            [],
            |row| row.get::<_, bool>(0),
        )?);
        tx.commit()?;
        Ok(())
    })?;
    Ok(())
}
