use super::*;
use crate::{
    config::StateMemoryLimits,
    runtime::input_evidence_budget::{
        InputEvidenceBudgetLedger, InputMemoryCategory, OwnedBytesEstimate,
    },
    runtime_db::{
        evidence::{append_message_tx, committed_message_tx, upsert_message_tx},
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
    },
    types::{AuthorityClass, MessageBody, MessageEnvelope, MessageKind, Priority},
};

// Reuse the original Task qualification fixture; source rows are written by
// actual append+D3 ACK, not invented index entries or body-read permission.
use crate::runtime_db::task_snapshot::tests::{at, fresh, request, scope, task};

fn task_locator(tx: &Transaction<'_>) -> Result<TaskFactLocator> {
    let task = task("output-task", crate::types::TaskStatus::Running);
    let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
    let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
    repositories::upsert_task_tx(tx, &task)?;
    let ack = register_task_writes_tx(
        tx,
        &proof,
        &keys,
        &crate::types::AgentState::new(&scope().agent_id),
        &request(),
    )?;
    Ok(ack
        .delta
        .records
        .iter()
        .find(|r| r.locator.key.family == TaskFamily::Task)
        .context("Task ACK missing")?
        .locator
        .clone())
}
fn message_envelope(
    id: &str,
    kind: MessageKind,
    origin: MessageOrigin,
    task_id: Option<&str>,
) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        &scope().agent_id,
        kind,
        origin,
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text { text: id.into() },
    );
    message.id = id.into();
    message.created_at = at();
    message.metadata = task_id.map(|id| serde_json::json!({"task_id":id}));
    message
}

fn message(
    tx: &Transaction<'_>,
    id: &str,
    kind: MessageKind,
    origin: MessageOrigin,
    task_id: Option<&str>,
    seq: Option<u64>,
) -> Result<()> {
    let mut message = message_envelope(id, kind, origin, task_id);
    let message = if let Some(seq) = seq {
        // The legacy tie fixture publishes valid canonical rows without sequences.
        message.message_seq = (seq > 0).then_some(seq);
        upsert_message_tx(tx, &message)?;
        committed_message_tx(tx, &scope().agent_id, id)?
    } else {
        append_message_tx(tx, &message)?.0
    };
    register_committed_input_evidence_tx(
        tx,
        &scope(),
        &[CanonicalInputEvidence::Message(message)],
    )?;
    Ok(())
}
fn observe(tx: &Transaction<'_>, task: &TaskFactLocator) -> Result<TaskOutputCoverage> {
    observe_output_heads_tx(tx, &scope(), &[task], |_, _| Ok(()))
}

fn prune_message(tx: &Transaction<'_>, id: &str) -> Result<()> {
    crate::runtime_db::input_evidence_snapshot::prune_input_evidence_for_test_tx(
        tx,
        &scope(),
        &[InputEvidenceKey::new(InputEvidenceFamily::Message, id)],
    )?;
    Ok(())
}

#[test]
fn physically_pruned_output_head_keeps_its_order_and_task_without_shadow_tables() -> Result<()> {
    for (association, expected, availability) in [
        ("output-task", "m2", TaskOutputSourceAvailability::Pruned),
        ("other-task", "m1", TaskOutputSourceAvailability::Present),
    ] {
        let (_dir, db) = fresh()?;
        let task = db.transaction(|tx| {
            tx.execute_batch(
                "DROP TABLE task_message_order_headers;
                 DROP TABLE task_message_sources;
                 DROP TABLE task_output_fixed_input_prunes;",
            )?;
            let task = task_locator(tx)?;
            for (id, task_id, seq) in [("m1", "output-task", 1), ("m2", association, 2)] {
                message(
                    tx,
                    id,
                    MessageKind::TaskStatus,
                    MessageOrigin::Task {
                        task_id: task_id.into(),
                    },
                    Some(task_id),
                    Some(seq),
                )?;
            }
            prune_message(tx, "m2")?;
            Ok(task)
        })?;
        db.transaction(|tx| {
            let physical: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE evidence_id='m2')",
                [],
                |row| row.get(0),
            )?;
            assert!(!physical);
            let coverage = observe(tx, &task)?;
            let head = coverage.heads[&task.key.id].source.as_ref().unwrap();
            assert_eq!(head.message.key.id, expected);
            assert_eq!(head.availability, availability);
            if availability == TaskOutputSourceAvailability::Pruned {
                assert!(matches!(
                    coverage.head(&task).unwrap_err().downcast_ref(),
                    Some(TaskReadError::UnavailableOutputSource(
                        TaskOutputSourceAvailability::Pruned
                    ))
                ));
                assert_eq!(head.message.content_digest, "0".repeat(64));
                assert_eq!(head.message_status, TaskStatus::Running);
            } else {
                assert_eq!(coverage.head(&task)?.unwrap().message.key.id, expected);
            }
            let window = coverage.window.unwrap();
            assert_eq!(window.message_ids, ["m2", "m1"]);
            assert!(window.is_exhaustive);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn fixed_output_prune_is_scoped_and_any_owned_version_supersedes_it() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| {
        tx.execute_batch(
            "DROP TABLE task_message_order_headers;
             DROP TABLE task_message_sources;
             DROP TABLE task_output_fixed_input_prunes;",
        )?;
        let task = task_locator(tx)?;
        let task_id = "output-task";
        message(
            tx,
            "fixed-negative",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task_id.into(),
            },
            Some(task_id),
            Some(1),
        )?;
        assert_eq!(
            tx.execute(
                "INSERT INTO task_output_message_prune_tombstones
                (agent_id,identity_incarnation,record_id,prune_revision,
                 message_id,message_seq,created_at,task_id,is_result,message_status)
             SELECT agent_id,identity_incarnation,evidence_id,1,
                    message_id,message_seq,created_at,?1,1,'completed'
             FROM messages WHERE evidence_id='fixed-negative' AND input_evidence_revision=1",
                [task_id],
            )?,
            1
        );
        let availability = || -> Result<_> {
            let coverage = observe(tx, &task)?;
            match coverage.head(&task) {
                Ok(Some(head)) => Ok(head.availability),
                Err(error) => match error.downcast_ref::<TaskReadError>() {
                    Some(TaskReadError::UnavailableOutputSource(availability)) => Ok(*availability),
                    _ => Err(error),
                },
                Ok(None) => anyhow::bail!("expected an available or pruned head"),
            }
        };
        assert_eq!(availability()?, TaskOutputSourceAvailability::Present);
        tx.execute(
            "UPDATE messages SET identity_incarnation=2,input_evidence_revision=input_evidence_revision+1
             WHERE evidence_id='fixed-negative'",
            [],
        )?;
        assert_eq!(availability()?, TaskOutputSourceAvailability::Pruned);
        tx.execute(
            "UPDATE messages SET identity_incarnation=1 WHERE evidence_id='fixed-negative'",
            [],
        )?;
        assert_eq!(availability()?, TaskOutputSourceAvailability::Present);
        tx.execute(
            "INSERT INTO input_evidence_prune_tombstones
                (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES(?1,2,'message','fixed-negative',1)",
            [&scope().agent_id],
        )?;
        assert_eq!(availability()?, TaskOutputSourceAvailability::Present);
        tx.execute(
            "INSERT INTO input_evidence_prune_tombstones
                (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES(?1,1,'message','fixed-negative',1)",
            [&scope().agent_id],
        )?;
        assert_eq!(availability()?, TaskOutputSourceAvailability::Pruned);
        tx.execute(
            "UPDATE messages SET input_evidence_revision=1 WHERE evidence_id='fixed-negative'",
            [],
        )?;
        assert_eq!(availability()?, TaskOutputSourceAvailability::Pruned);
        tx.execute(
            "DELETE FROM input_evidence_prune_tombstones
             WHERE agent_id=?1 AND identity_incarnation=1 AND family='message'
               AND record_id='fixed-negative'",
            [&scope().agent_id],
        )?;
        assert_eq!(
            tx.execute("DELETE FROM messages WHERE evidence_id='fixed-negative'", [])?,
            1
        );
        assert_eq!(availability()?, TaskOutputSourceAvailability::Pruned);
        Ok(())
    })
}

#[test]
fn pruned_known_task_source_without_order_fails_closed() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        message(
            tx,
            "older",
            MessageKind::TaskStatus,
            MessageOrigin::Task {
                task_id: "output-task".into(),
            },
            Some("output-task"),
            Some(1),
        )?;
        tx.execute(
            "INSERT INTO task_output_message_prune_tombstones
                (agent_id,identity_incarnation,record_id,prune_revision,task_id,is_result,message_status)
             VALUES(?1,?2,'unknown-order',1,'output-task',1,'completed')",
            params![scope().agent_id, scope().identity_incarnation],
        )?;
        let error = observe(tx, &task).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::OutputSourcesIncomplete)
        ));
        Ok(())
    })
}

#[test]
fn output_queries_owned_messages_without_task_shadow_rows() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        let origin = MessageOrigin::Task {
            task_id: "output-task".into(),
        };
        message(
            tx,
            "owned-source",
            MessageKind::TaskStatus,
            origin.clone(),
            Some("output-task"),
            Some(1),
        )?;
        message(
            tx,
            "old-scope-source",
            MessageKind::TaskResult,
            origin,
            Some("output-task"),
            Some(2),
        )?;
        tx.execute(
            "UPDATE messages SET identity_incarnation=2 WHERE evidence_id='old-scope-source'",
            [],
        )?;
        let observed = observe(tx, &task)?;
        assert_eq!(
            observed
                .head(&task)?
                .context("owned Message head")?
                .message
                .key
                .id,
            "owned-source"
        );
        assert_eq!(
            observed.window.context("owned Message window")?.message_ids,
            ["owned-source"]
        );
        Ok(())
    })
}

#[test]
fn output_source_recent_and_historical_ties_keep_distinct_original_id_order() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        for id in ["a-result", "z-result"] {
            message(
                tx,
                id,
                MessageKind::TaskResult,
                MessageOrigin::Task {
                    task_id: "different-origin-id".into(),
                },
                Some("output-task"),
                Some(0),
            )?;
        }
        assert_eq!(
            observe(tx, &task)?.head(&task)?.unwrap().message.key.id,
            "a-result"
        );
        for index in 0..200 {
            message(
                tx,
                &format!("window-{index}"),
                MessageKind::SystemTick,
                MessageOrigin::System {
                    subsystem: "test".into(),
                },
                None,
                None,
            )?;
        }
        let selected = observe(tx, &task)?;
        assert_eq!(selected.head(&task)?.unwrap().message.key.id, "z-result");
        Ok(())
    })
}

#[test]
fn output_window_orders_201_canonical_message_acks_and_ignores_unpublished_tail() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        let empty = observe(tx, &task)?.window.unwrap();
        assert!(empty.message_ids.is_empty() && empty.is_exhaustive);
        let task_origin = || MessageOrigin::Task {
            task_id: "different-origin-id".into(),
        };
        let system_origin = || MessageOrigin::System {
            subsystem: "unrelated".into(),
        };
        message(tx, "old-result", MessageKind::TaskResult, task_origin(), Some("output-task"), None)?;
        message(tx, "recent-other", MessageKind::InternalFollowup, task_origin(), Some("output-task"), None)?;

        let mut published = vec!["old-result".to_owned(), "recent-other".to_owned()];
        for count in 3..=201 {
            // Deliberately reverse lexical ID order and move time backwards:
            // the sequence allocated by append must be the primary sort key.
            let id = format!("unrelated-{:03}", 201 - count);
            let mut unrelated = message_envelope(&id, MessageKind::SystemTick, system_origin(), None);
            unrelated.created_at -= chrono::Duration::seconds(count);
            let (unrelated, inserted) = append_message_tx(tx, &unrelated)?;
            assert!(inserted);
            assert_eq!(unrelated.message_seq, Some(count as u64));
            register_committed_input_evidence_tx(tx, &scope(), &[CanonicalInputEvidence::Message(unrelated)])?;
            published.push(id);
            if count >= 199 {
                let selected = observe(tx, &task)?;
                let head = selected.head(&task)?.unwrap();
                let (expected_id, expected_place) = if count <= 200 {
                    ("old-result", TaskOutputSourcePlace::RecentResult)
                } else {
                    ("recent-other", TaskOutputSourcePlace::RecentOther)
                };
                assert_eq!((head.message.key.id.as_str(), head.place), (expected_id, expected_place));
                let window = selected.window.unwrap();
                assert!(window.message_ids.iter().eq(published.iter().rev().take(200)));
                assert_eq!(window.is_exhaustive, count <= 200);
            }
        }

        let capture = || -> Result<CapturedTasks> {
            super::super::loader::prepare_task_output_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                .require_current()?.resident.capture(&request().capture)
        };
        let before = capture()?;
        let raw = message_envelope("unpublished-tail", MessageKind::TaskResult, task_origin(), Some("output-task"));
        append_message_tx(tx, &raw)?;
        let after = capture()?;
        assert_eq!(after.coverage.output, before.coverage.output);
        assert_eq!(after.output_source("output-task")?.unwrap().message.key.id, "recent-other");
        assert_eq!(after.records.len(), 1, "Output selection does not retain Message bodies in Task capture");
        let (published_count, raw_revision): (u64, Option<u64>) = tx.query_row(
            "SELECT (SELECT count(*) FROM messages WHERE agent_id=?1 AND identity_incarnation=?2 AND input_evidence_revision>0),
                    (SELECT input_evidence_revision FROM messages WHERE evidence_id=?3)",
            params![scope().agent_id, scope().identity_incarnation, raw.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((published_count, raw_revision), (201, None));
        Ok(())
    })?;
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn output_source_explicit_none_requires_complete_scoped_evidence_and_exact_task_version(
) -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        let selected = observe(tx, &task)?;
        assert!(selected.head(&task)?.is_none());
        let mut newer = task.clone();
        newer.revision += 1;
        assert!(selected.head(&newer).is_err());
        tx.execute(
            "INSERT INTO task_output_source_gaps (agent_id,identity_incarnation,family,reason)
             VALUES(?1,?2,'message','sealed_unobserved')",
            params![scope().agent_id, scope().identity_incarnation + 1],
        )?;
        assert!(observe(tx, &task)?.head(&task)?.is_none());
        tx.execute(
            "INSERT INTO task_output_source_gaps (agent_id,identity_incarnation,family,reason)
             VALUES(?1,?2,'message','sealed_unobserved')",
            params![scope().agent_id, scope().identity_incarnation],
        )?;
        assert!(matches!(
            observe(tx, &task)
                .unwrap_err()
                .downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::OutputSourcesIncomplete)
        ));
        Ok(())
    })
}

#[test]
fn output_source_scalar_budget_precedes_corrupt_locator_decode_and_releases_guard() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        message(
            tx,
            "head",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: "output-task".into(),
            },
            Some("output-task"),
            None,
        )?;
        tx.execute(
            "UPDATE messages SET content_hash=?1 WHERE evidence_id='head'",
            ["sha256:".to_owned() + &"!".repeat(65536)],
        )?;
        for limit in [4096, 131_072] {
            let mut guards = Vec::new();
            let error = observe_output_heads_tx(tx, &scope(), &[&task], |bytes, _| {
                ensure!(
                    bytes < limit,
                    TaskSnapshotError::ResourceExhausted("Task output source material")
                );
                guards.push(ledger.register_owned_bytes(
                    &scope(),
                    InputMemoryCategory::Candidate,
                    OwnedBytesEstimate {
                        payload_bytes: 0,
                        metadata_estimate_bytes: u64::try_from(bytes)?,
                    },
                )?);
                Ok(())
            })
            .unwrap_err();
            if limit == 4096 {
                assert!(matches!(
                    error.downcast_ref::<TaskSnapshotError>(),
                    Some(TaskSnapshotError::ResourceExhausted(
                        "Task output source material"
                    ))
                ));
            } else {
                assert!(format!("{error:#}").contains("Message source hash differs"));
            }
            drop(guards);
            assert_eq!(ledger.report()?.observed_bytes, 0);
        }
        Ok(())
    })
}

fn actual_message_delta(
    tx: &Transaction<'_>,
    id: &str,
) -> Result<crate::runtime::resident_input_evidence::CommittedInputEvidenceDelta> {
    let actual = crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope().agent_id)
        .message_by_id(id)?
        .context("actual source Message missing")?;
    register_committed_input_evidence_tx(tx, &scope(), &[CanonicalInputEvidence::Message(actual)])
}

#[test]
fn prepared_output_heads_metadata_only_source_ack_preserves_task_arc_and_exact_capture(
) -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let initial = db
        .transaction(|tx| {
            task_locator(tx)?;
            super::super::loader::prepare_task_output_snapshot_with_budget_tx(
                tx,
                &scope(),
                &request(),
                &ledger,
            )?
            .require_current()
        })?
        .resident;
    let selected = initial.capture(&request().capture)?;
    assert!(selected.output_source("output-task")?.is_none());
    let original = selected
        .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
        .unwrap()
        .clone();
    drop(selected);
    let (delta, guards) = db.transaction(|tx| {
        message(
            tx,
            "actual-result-head",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: "original-origin".into(),
            },
            Some("output-task"),
            None,
        )?;
        let input = actual_message_delta(tx, "actual-result-head")?;
        super::super::register_task_source_metadata_tx(
            tx,
            &scope(),
            &input,
            &request(),
            &ledger,
            None,
        )?
        .context("metadata advance missing")
    })?;
    assert!(delta.records.is_empty() && delta.stop_records.is_empty());
    assert_eq!(delta.revision, delta.base_revision + 1);
    let next = initial.with_committed(&delta)?;
    let capture = next.capture(&request().capture)?;
    assert_eq!(
        capture
            .output_source("output-task")?
            .unwrap()
            .message
            .key
            .id,
        "actual-result-head"
    );
    assert!(Arc::ptr_eq(
        &original,
        capture
            .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
            .unwrap()
    ));
    assert_eq!(
        capture.records.len(),
        1,
        "source Message body is not held by Task capture"
    );
    let empty = next.capture(&TaskCaptureRequest {
        include_active: false,
        include_unsettled: false,
        terminal_limit: 0,
        recovery_source_ids: BTreeSet::new(),
        required_keys: BTreeSet::new(),
    })?;
    assert!(empty.records.is_empty() && empty.coverage.output.heads.is_empty());
    assert!(
        empty.output_source("output-task").is_err(),
        "unselected head cannot claim a body"
    );
    let weak = Arc::downgrade(&original);
    drop((original, initial, next, capture, delta, guards));
    assert!(
        weak.upgrade().is_none(),
        "metadata-only empty capture has no Task/root backref"
    );
    drop(empty);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn task_writer_refreshes_observed_output_head_at_one_revision_without_reloading_message(
) -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        task_locator(tx)?;
        message(
            tx,
            "writer-source",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: "original".into(),
            },
            Some("output-task"),
            None,
        )?;
        let before = super::super::loader::prepare_task_output_snapshot_with_budget_tx(
            tx,
            &scope(),
            &request(),
            &ledger,
        )?
        .require_current()?
        .resident;
        let mut completed = task("output-task", crate::types::TaskStatus::Completed);
        completed.updated_at += chrono::Duration::seconds(1);
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &completed.id)]);
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        repositories::upsert_task_tx(tx, &completed)?;
        let final_state =
            crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope().agent_id)
                .scope_facts()?
                .state
                .unwrap();
        let ack = register_task_writes_with_budget_tx(
            tx,
            &proof,
            &keys,
            &final_state,
            &request(),
            &ledger,
        )?;
        assert_eq!(ack.delta.revision, before.coverage().revision + 1);
        let next = before.with_committed(&ack.delta)?;
        let capture = next.capture(&request().capture)?;
        let record = capture
            .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
            .unwrap();
        assert_eq!(
            capture.coverage.output.heads["output-task"].task,
            record.locator
        );
        assert_eq!(
            capture
                .output_source("output-task")?
                .unwrap()
                .message
                .key
                .id,
            "writer-source"
        );
        Ok(())
    })
}

#[test]
fn ordinary_task_preparation_maintains_output_metadata_without_adopting_raw_tail() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        task_locator(tx)?;
        let raw = MessageEnvelope::new(
            &scope().agent_id,
            MessageKind::SystemTick,
            MessageOrigin::System {
                subsystem: "unreceived".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text { text: "raw".into() },
        );
        append_message_tx(tx, &raw)?;
        let ordinary =
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                .require_current()?;
        let ordinary_capture = ordinary.resident.capture(&request().capture)?;
        assert!(ordinary_capture.output_source("output-task")?.is_none());
        assert!(ordinary_capture
            .coverage
            .output
            .window
            .as_ref()
            .unwrap()
            .message_ids
            .is_empty());
        let output = super::super::loader::prepare_task_output_snapshot_with_budget_tx(
            tx,
            &scope(),
            &request(),
            &ledger,
        )?
        .require_current()?
        .resident;
        let selected = output.capture(&request().capture)?;
        assert!(selected.output_source("output-task")?.is_none());
        assert!(
            selected
                .coverage
                .output
                .window
                .unwrap()
                .message_ids
                .is_empty(),
            "raw unreceived canonical history cannot enter the accepted window"
        );
        let revision: Option<u64> = tx.query_row(
            "SELECT input_evidence_revision FROM messages WHERE evidence_id=?1",
            [&raw.id],
            |row| row.get(0),
        )?;
        assert_eq!(revision, None, "named Output never publishes a raw tail");
        Ok(())
    })
}

#[test]
fn source_metadata_budget_precedes_corrupt_coverage_decode_and_original_transaction_rolls_back(
) -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let (before, baseline) = db.transaction(|tx| {
        task_locator(tx)?;
        let before = super::super::loader::prepare_task_output_snapshot_with_budget_tx(
            tx,
            &scope(),
            &request(),
            &ledger,
        )?
        .require_current()?
        .resident
        .coverage()
        .clone();
        Ok((before, ledger.report()?.observed_bytes))
    })?;
    let error=db.transaction(|tx| {
        message(tx,"rolled-back-source",MessageKind::TaskResult,MessageOrigin::Task{task_id:"original".into()},Some("output-task"),None)?;
        let input=actual_message_delta(tx,"rolled-back-source")?;
        tx.execute("UPDATE task_domain_current SET coverage_json=?1 WHERE agent_id=?2 AND identity_incarnation=?3",params!["x".repeat(16384),scope().agent_id,scope().identity_incarnation])?;
        let mut limited=request();limited.byte_limit=1024;
        super::super::register_task_source_metadata_tx(tx,&scope(),&input,&limited,&ledger,None)?;
        Ok(())
    }).err().context("corrupt oversized metadata accepted")?;
    assert!(!matches!(
        error.downcast_ref::<TaskSnapshotError>(),
        Some(TaskSnapshotError::ResourceExhausted(_))
    ));
    db.transaction(|tx| {
        assert_eq!(
            super::super::loader::current_coverage(tx, &scope())?.unwrap(),
            before
        );
        let body: u64 = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE evidence_id='rolled-back-source'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            body, 0,
            "rollback must remove the canonical Message and its publication"
        );
        Ok(())
    })?;
    assert_eq!(ledger.report()?.observed_bytes, baseline);
    Ok(())
}

fn source_ack_work_request() -> crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
    crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
        capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
        record_limit: request().record_limit,
        byte_limit: request().byte_limit,
    }
}

fn prepared_source(
    id: &str,
    nonce: &str,
) -> Result<crate::runtime_db::prepared_input_evidence::PreparedInputEvidence> {
    prepared_source_for_task(id, nonce, "output-task")
}

fn prepared_source_for_task(
    id: &str,
    nonce: &str,
    task_id: &str,
) -> Result<crate::runtime_db::prepared_input_evidence::PreparedInputEvidence> {
    let mut source = MessageEnvelope::new(
        &scope().agent_id,
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task_id.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original actual source".into(),
        },
    );
    source.id = id.into();
    source.created_at = at();
    source.metadata = Some(serde_json::json!({"task_id":task_id}));
    crate::runtime_db::prepared_input_evidence::PreparedInputEvidence::message(
        scope(),
        nonce.into(),
        at(),
        source,
        Vec::new(),
    )
}

#[test]
fn original_source_ack_invalidates_reader_candidate_even_for_an_unselected_task() -> Result<()> {
    use crate::runtime_db::transitions::InputMutationExecution;

    for selected in [true, false] {
        let (_dir, db) = fresh()?;
        let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        let mut task_request = request();
        task_request.capture.terminal_limit = 0;
        let source_task = if selected {
            "output-task"
        } else {
            "unselected-terminal-task"
        };
        let source_key = TaskKey::new(TaskFamily::Task, source_task);
        let before = db.transaction(|tx| {
            task_locator(tx)?;
            if !selected {
                let keys = BTreeSet::from([source_key.clone()]);
                let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
                repositories::upsert_task_tx(
                    tx,
                    &task(source_task, crate::types::TaskStatus::Completed),
                )?;
                register_task_writes_tx(
                    tx,
                    &proof,
                    &keys,
                    &crate::types::AgentState::new(&scope().agent_id),
                    &task_request,
                )?;
            }
            Ok(
                super::super::loader::prepare_task_output_snapshot_with_budget_tx(
                    tx,
                    &scope(),
                    &task_request,
                    &ledger,
                )?
                .require_current()?
                .resident,
            )
        })?;
        assert_eq!(
            before.coverage().observations.contains_key(&source_key),
            selected
        );
        let candidate = db
            .read_for_preparation(|tx| {
                prepare_task_candidate_tx(
                    tx,
                    &scope(),
                    &crate::types::AgentState::new(&scope().agent_id),
                    &task_request,
                    &ledger,
                )
            })?
            .context("reader candidate missing")?;
        let prepared = prepared_source_for_task(
            "candidate-racing-source",
            "candidate-source-ack",
            source_task,
        )?;
        let InputMutationExecution::Committed { value: ack, .. } = db
            .evidence()
            .commit_prepared_input_evidence_with_task_budget(
                &prepared,
                &source_ack_work_request(),
                &task_request,
                &ledger,
                None,
                None,
            )?
        else {
            panic!("original Source ACK must commit")
        };
        let delta = ack.task_delta.as_ref().context("metadata delta missing")?;
        assert!(delta.records.is_empty() && delta.stop_records.is_empty());
        assert_eq!(delta.base_revision, before.coverage().revision);
        assert_eq!(delta.revision, before.coverage().revision + 1);
        assert_ne!(
            delta.coverage.output.window,
            before.coverage().output.window
        );
        assert_eq!(
            delta.coverage.output.heads.contains_key(source_task),
            selected,
            "an unselected Task changes the scope window without acquiring a head"
        );
        let error = db
            .transaction_once(|tx| commit_task_candidate_tx(tx, &scope(), candidate))
            .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<TaskPreparationCandidateStale>()
                .map(|stale| stale.0),
            Some("base revision"),
            "original Source ACK must invalidate the old reader: {error:#}"
        );
        let candidate = db
            .read_for_preparation(|tx| {
                prepare_task_candidate_tx(
                    tx,
                    &scope(),
                    &crate::types::AgentState::new(&scope().agent_id),
                    &task_request,
                    &ledger,
                )
            })?
            .context("refreshed candidate missing")?;
        let refreshed =
            db.transaction_once(|tx| commit_task_candidate_tx(tx, &scope(), candidate))?;
        assert_eq!(
            refreshed.coverage().output.window,
            delta.coverage.output.window
        );
    }
    Ok(())
}

#[test]
fn standalone_source_ack_carries_one_metadata_task_delta_and_original_receipt_replay() -> Result<()>
{
    use crate::runtime_db::transitions::InputMutationExecution;
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let before = db.transaction(|tx| {
        task_locator(tx)?;
        Ok(
            super::super::loader::prepare_task_output_snapshot_with_budget_tx(
                tx,
                &scope(),
                &request(),
                &ledger,
            )?
            .require_current()?
            .resident,
        )
    })?;
    let original_capture = before.capture(&request().capture)?;
    let original = original_capture
        .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
        .unwrap()
        .clone();
    let prepared = prepared_source("standalone-source", "original-source-command")?;
    let InputMutationExecution::Committed {
        value: ack,
        receipt,
    } = db
        .evidence()
        .commit_prepared_input_evidence_with_task_budget(
            &prepared,
            &source_ack_work_request(),
            &request(),
            &ledger,
            None,
            None,
        )?
    else {
        panic!("first actual Source ACK must commit")
    };
    let delta = ack
        .task_delta
        .as_ref()
        .context("Source ACK omitted observed Task heads")?;
    assert!(delta.records.is_empty() && delta.stop_records.is_empty());
    assert!(!ack.task_material_budget_views.is_empty());
    assert_eq!(delta.revision, before.coverage().revision + 1);
    let after = before.with_committed(delta)?;
    let captured = after.capture(&request().capture)?;
    assert!(Arc::ptr_eq(
        &original,
        captured
            .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
            .unwrap()
    ));
    assert_eq!(
        captured
            .output_source("output-task")?
            .unwrap()
            .message
            .key
            .id,
        "standalone-source"
    );
    let revision = delta.revision;
    let InputMutationExecution::Replayed {
        receipt: replay, ..
    } = db
        .evidence()
        .commit_prepared_input_evidence_with_task_budget(
            &prepared,
            &source_ack_work_request(),
            &request(),
            &ledger,
            None,
            None,
        )?
    else {
        panic!("original whole receipt must replay")
    };
    assert_eq!(receipt, replay);
    assert_eq!(
        db.transaction(
            |tx| Ok(super::super::loader::current_coverage(tx, &scope())?
                .unwrap()
                .revision)
        )?,
        revision
    );
    drop((ack, before, after, captured, original, original_capture));
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn standalone_source_ack_without_current_task_domain_does_not_bootstrap_task_delta() -> Result<()> {
    use crate::runtime_db::transitions::InputMutationExecution;
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        task_locator(tx)?;
        tx.execute(
            "DELETE FROM task_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",
            params![scope().agent_id, scope().identity_incarnation],
        )?;
        Ok(())
    })?;
    let prepared = prepared_source("unobserved-source", "unobserved-source-command")?;
    let InputMutationExecution::Committed { value: ack, .. } = db
        .evidence()
        .commit_prepared_input_evidence_with_task_budget(
            &prepared,
            &source_ack_work_request(),
            &request(),
            &ledger,
            None,
            None,
        )?
    else {
        panic!("actual Source ACK must commit")
    };
    assert!(ack.task_delta.is_none() && ack.task_material_budget_views.is_empty());
    assert!(
        db.transaction(|tx| super::super::loader::current_coverage(tx, &scope()))?
            .is_none(),
        "Source-only ACK cannot establish a missing complete Task domain"
    );
    assert!(
        ledger.report()?.observed_bytes > 0,
        "the original Current ACK still owns material"
    );
    drop(ack);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn standalone_source_ack_receipt_failure_rolls_back_message_and_task_heads() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let before = db.transaction(|tx| {
        task_locator(tx)?;
        super::super::loader::prepare_task_output_snapshot_with_budget_tx(
            tx,
            &scope(),
            &request(),
            &ledger,
        )?
        .require_current()?;
        Ok(super::super::loader::current_coverage(tx, &scope())?.unwrap())
    })?;
    db.connection()?.execute_batch("CREATE TRIGGER original_source_receipt_fault BEFORE INSERT ON input_mutation_receipts BEGIN SELECT RAISE(ABORT,'original source whole receipt failure'); END;")?;
    let prepared = prepared_source("rolled-back-standalone", "rolled-back-standalone-command")?;
    let error = db
        .evidence()
        .commit_prepared_input_evidence_with_task_budget(
            &prepared,
            &source_ack_work_request(),
            &request(),
            &ledger,
            None,
            None,
        )
        .err()
        .context("whole receipt fault did not abort original TX")?;
    assert!(error
        .to_string()
        .contains("original source whole receipt failure"));
    db.transaction(|tx| {
        assert_eq!(
            super::super::loader::current_coverage(tx, &scope())?.unwrap(),
            before
        );
        let counts: (u64, u64) = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM messages WHERE evidence_id='rolled-back-standalone'),
                    (SELECT COUNT(*) FROM input_mutation_receipts)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(counts, (0, 0));
        Ok(())
    })?;
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn physically_pruned_historical_result_survives_repreparation_and_task_write() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let request = request();
    let before = db.transaction(|tx| {
        task_locator(tx)?;
        let origin = MessageOrigin::Task {
            task_id: "output-task".into(),
        };
        message(
            tx,
            "history-result",
            MessageKind::TaskResult,
            origin.clone(),
            Some("output-task"),
            None,
        )?;
        message(
            tx,
            "history-other",
            MessageKind::InternalFollowup,
            origin,
            Some("output-task"),
            None,
        )?;
        for index in 0..200 {
            message(
                tx,
                &format!("later-unrelated-{index}"),
                MessageKind::SystemTick,
                MessageOrigin::System {
                    subsystem: "unrelated".into(),
                },
                None,
                None,
            )?;
        }
        Ok(
            super::super::loader::prepare_task_output_snapshot_with_budget_tx(
                tx,
                &scope(),
                &request,
                &ledger,
            )?
            .require_current()?
            .resident,
        )
    })?;
    let initial = before.capture(&request.capture)?;
    let selected = initial.output_source("output-task")?.unwrap();
    assert_eq!(
        (selected.place, selected.message.key.id.as_str()),
        (TaskOutputSourcePlace::HistoricalResult, "history-result")
    );
    assert_eq!(
        initial
            .coverage
            .output
            .window
            .as_ref()
            .unwrap()
            .message_ids
            .first()
            .map(String::as_str),
        Some("later-unrelated-199")
    );
    let (delta, guards) = db.transaction(|tx| {
        let removals = crate::runtime_db::input_evidence_snapshot::prune_input_evidence_for_test_tx(
            tx, &scope(), &[
                InputEvidenceKey::new(InputEvidenceFamily::Message, "history-result"),
                InputEvidenceKey::new(InputEvidenceFamily::Message, "later-unrelated-199"),
            ],
        )?;
        assert_eq!(removals.removals.len(), 2);
        let physical: u64 = tx.query_row(
            "SELECT count(*) FROM messages WHERE evidence_id IN ('history-result', 'later-unrelated-199')",
            [], |row| row.get(0),
        )?;
        assert_eq!(physical, 0, "both prunes must physically delete canonical rows");
        super::super::register_task_source_metadata_tx(tx, &scope(), &removals, &request, &ledger, None)?
            .context("physical prune must advance Output metadata")
    })?;
    let next = before.with_committed(&delta)?;
    let captured = next.capture(&request.capture)?;
    let assert_pruned = |capture: &CapturedTasks| -> Result<()> {
        assert!(task_record_present(capture, "output-task")?);
        assert_eq!(
            capture.coverage.output.window,
            initial.coverage.output.window
        );
        let head = capture.coverage.output.heads["output-task"]
            .source
            .as_ref()
            .unwrap();
        assert_eq!(
            (head.place, head.message.key.id.as_str(), head.availability),
            (
                TaskOutputSourcePlace::HistoricalResult,
                "history-result",
                TaskOutputSourceAvailability::Pruned,
            )
        );
        let error = capture.output_source("output-task").unwrap_err();
        assert!(matches!(
            error.downcast_ref::<TaskReadError>(),
            Some(TaskReadError::UnavailableOutputSource(
                TaskOutputSourceAvailability::Pruned
            ))
        ));
        Ok(())
    };
    assert_pruned(&captured)?;
    db.transaction(|tx| {
        let prepared = super::super::loader::prepare_task_output_snapshot_with_budget_tx(tx, &scope(), &request, &ledger)?
            .require_current()?.resident.capture(&request.capture)?;
        assert_pruned(&prepared)?;

        let mut completed = task("output-task", TaskStatus::Completed);
        completed.updated_at += chrono::Duration::seconds(1);
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &completed.id)]);
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        repositories::upsert_task_tx(tx, &completed)?;
        let final_state = crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope().agent_id)
            .scope_facts()?.state.unwrap();
        let ack = register_task_writes_with_budget_tx(tx, &proof, &keys, &final_state, &request, &ledger)?;
        let final_capture = next.with_committed(&ack.delta)?.capture(&request.capture)?;
        let record = final_capture.lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?.unwrap();
        assert!(matches!(&record.fact, CanonicalTaskFact::Task(task) if task.status == TaskStatus::Completed));
        assert_pruned(&final_capture)
    })?;
    drop((before, initial, next, captured, delta, guards));
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

fn task_record_present(capture: &CapturedTasks, id: &str) -> Result<bool> {
    Ok(capture
        .lookup(&TaskKey::new(TaskFamily::Task, id))?
        .is_some())
}

#[test]
fn first_non_task_ack_only_uses_the_canonical_readback_before_or_after_output_preparation(
) -> Result<()> {
    for prepare_first in [false, true] {
        let (_dir, db) = fresh()?;
        let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        db.transaction(|tx| {
            task_locator(tx)?;
            let origin = MessageOrigin::Task {
                task_id: "output-task".into(),
            };
            message(
                tx,
                "accepted-other",
                MessageKind::InternalFollowup,
                origin.clone(),
                Some("output-task"),
                None,
            )?;
            let draft = message_envelope(
                "not-yet-published",
                MessageKind::TaskResult,
                origin,
                Some("output-task"),
            );
            let (mut draft, _) = append_message_tx(tx, &draft)?;
            let capture = || -> Result<CapturedTasks> {
                super::super::loader::prepare_task_output_snapshot_with_budget_tx(
                    tx,
                    &scope(),
                    &request(),
                    &ledger,
                )?
                .require_current()?
                .resident
                .capture(&request().capture)
            };
            if prepare_first {
                let before = capture()?;
                assert_eq!(
                    before.output_source("output-task")?.unwrap().message.key.id,
                    "accepted-other"
                );
                assert_eq!(
                    before.coverage.output.window.unwrap().message_ids,
                    ["accepted-other"]
                );
            }
            // The first ACK can only publish the final readback of an unpublished draft.
            draft.kind = MessageKind::SystemTick;
            draft.origin = MessageOrigin::System {
                subsystem: "first publication".into(),
            };
            draft.metadata = None;
            upsert_message_tx(tx, &draft)?;
            let committed = committed_message_tx(tx, &scope().agent_id, &draft.id)?;
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::Message(committed)],
            )?;
            for _ in 0..2 {
                let current = capture()?;
                let head = current.output_source("output-task")?.unwrap();
                assert_eq!(head.message.key.id, "accepted-other");
                assert_eq!(head.availability, TaskOutputSourceAvailability::Present);
                assert_eq!(
                    current.coverage.output.window.unwrap().message_ids,
                    ["not-yet-published", "accepted-other"]
                );
            }
            Ok(())
        })?;
        assert_eq!(ledger.report()?.observed_bytes, 0);
    }
    Ok(())
}

#[test]
fn current_policy_keeps_task_output_heads_through_original_task_and_source_acks_without_body_sql(
) -> Result<()> {
    use crate::runtime_db::transitions::InputMutationExecution;
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let before = db.transaction(|tx| {
        task_locator(tx)?;
        Ok(
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                .require_current()?
                .resident,
        )
    })?;
    assert!(before
        .capture(&request().capture)?
        .output_source("output-task")?
        .is_none());
    let prepared = prepared_source("current-output-source", "current-output-source-ack")?;
    let InputMutationExecution::Committed { value: ack, .. } = db
        .evidence()
        .commit_prepared_input_evidence_with_task_budget(
            &prepared,
            &source_ack_work_request(),
            &request(),
            &ledger,
            None,
            None,
        )?
    else {
        panic!("actual source ACK must commit")
    };
    let after_source = before.with_committed(
        ack.task_delta
            .as_ref()
            .context("current Source ACK omitted Task metadata")?,
    )?;
    assert_eq!(
        after_source
            .capture(&request().capture)?
            .output_source("output-task")?
            .unwrap()
            .message
            .key
            .id,
        "current-output-source"
    );
    let task_ack = db.transaction(|tx| {
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, "output-task")]);
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        let mut changed = repositories::decode_task_payload(&tx.query_row(
            "SELECT payload_json FROM tasks WHERE task_id='output-task'",
            [],
            |row| row.get::<_, String>(0),
        )?)?;
        changed.status = crate::types::TaskStatus::Completed;
        changed.updated_at += chrono::Duration::seconds(1);
        repositories::upsert_task_tx(tx, &changed)?;
        let state =
            crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope().agent_id)
                .scope_facts()?
                .state
                .context("actual final State missing")?;
        register_task_writes_with_budget_tx(tx, &proof, &keys, &state, &request(), &ledger)
    })?;
    let current = after_source.with_committed(&task_ack.delta)?;
    assert_eq!(
        task_ack.delta.revision,
        after_source.coverage().revision + 1
    );
    db.transaction(|tx| {
        tx.execute_batch(
            "DROP TABLE task_result_settlements; DROP TABLE tasks; DROP TABLE messages;",
        )?;
        Ok(())
    })?;
    let selected = current.capture(&request().capture)?;
    assert_eq!(
        selected
            .output_source("output-task")?
            .unwrap()
            .message
            .key
            .id,
        "current-output-source"
    );
    let task = selected
        .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
        .unwrap();
    assert!(
        matches!(&task.fact,CanonicalTaskFact::Task(task) if task.status == crate::types::TaskStatus::Completed)
    );
    assert_eq!(
        selected
            .coverage
            .output
            .window
            .as_ref()
            .unwrap()
            .message_ids,
        vec!["current-output-source"]
    );
    drop((selected, current, task_ack, after_source, ack, before));
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn published_failed_status_rejects_rewrite_and_only_a_new_ack_changes_output() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        task_locator(tx)?;
        let capture = || -> Result<CapturedTasks> {
            super::super::loader::prepare_task_output_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                .require_current()?.resident.capture(&request().capture)
        };
        let append_status = |id, status| -> Result<MessageEnvelope> {
            let mut message = message_envelope(id, MessageKind::TaskStatus,
                MessageOrigin::Task { task_id: "output-task".into() }, Some("output-task"));
            if let Some(status) = status {
                message.metadata.as_mut().unwrap()["task_status"] = serde_json::Value::String(status);
            }
            Ok(append_message_tx(tx, &message)?.0)
        };
        let ack = |message| register_committed_input_evidence_tx(tx, &scope(), &[CanonicalInputEvidence::Message(message)]);
        for (id, metadata, expected) in [
            ("running-source", None, TaskStatus::Running),
            ("cancelling-source", Some("cancelling".to_owned()), TaskStatus::Cancelling),
            ("failed-source", Some("failed".to_owned()), TaskStatus::Failed),
        ] {
            ack(append_status(id, metadata)?)?;
            let current = capture()?;
            let head = current.output_source("output-task")?.unwrap();
            assert_eq!(head.message.key.id, id);
            assert_eq!(head.message_status, expected);
            assert_eq!(current.records.len(), 1, "Output metadata does not retain the Message body in Task capture");
        }
        let failed = capture()?;
        let canonical_row = || -> Result<(String, Option<u64>, String, String, String, String, u64)> {
            Ok(tx.query_row(
                "SELECT message_id, message_seq, created_at, kind, payload_json, content_hash, input_evidence_revision
                 FROM messages WHERE agent_id=?1 AND identity_incarnation=?2 AND evidence_id='failed-source'",
                params![scope().agent_id, scope().identity_incarnation],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
            )?)
        };
        let row_before = canonical_row()?;
        assert!(row_before.6 > 0);
        let mut changed = committed_message_tx(tx, &scope().agent_id, "failed-source")?;
        changed.metadata.as_mut().unwrap()["task_status"] = serde_json::json!("completed");
        let error = upsert_message_tx(tx, &changed).unwrap_err();
        assert!(error.to_string().contains("published message is immutable"), "unexpected error: {error:#}");
        assert_eq!(canonical_row()?, row_before, "rejected writer must leave the canonical row byte-for-byte unchanged");
        let committed = committed_message_tx(tx, &scope().agent_id, "failed-source")?;
        assert_eq!(committed.metadata.unwrap()["task_status"], serde_json::json!("failed"));
        let observed = capture()?;
        assert_eq!(observed.coverage.output, failed.coverage.output);
        assert_eq!(observed.output_source("output-task")?.unwrap().message_status, TaskStatus::Failed);

        let completed = append_status("completed-source", Some("completed".to_owned()))?;
        assert_eq!(capture()?.coverage.output, failed.coverage.output, "new ID is not a new Output until ACK");
        ack(completed)?;
        let observed = capture()?;
        let head = observed.output_source("output-task")?.unwrap();
        assert_eq!(head.message.key.id, "completed-source");
        assert_eq!(head.message_status, TaskStatus::Completed);
        assert_eq!(canonical_row()?, row_before);
        Ok(())
    })?;
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn output_status_scalar_budget_precedes_damaged_enum_decode() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        message(
            tx,
            "status-budget-source",
            MessageKind::TaskStatus,
            MessageOrigin::Task {
                task_id: "output-task".into(),
            },
            Some("output-task"),
            None,
        )?;
        let changed = tx.execute(
            "UPDATE messages SET payload_json=json_set(payload_json,'$.metadata.task_status',?1)
             WHERE agent_id=?2 AND identity_incarnation=?3 AND evidence_id='status-budget-source'",
            params![
                "invalid".repeat(100_000),
                scope().agent_id,
                scope().identity_incarnation
            ],
        )?;
        assert_eq!(changed, 1);
        let mut guards = Vec::new();
        let error = observe_output_heads_tx(tx, &scope(), &[&task], |bytes, _| {
            anyhow::ensure!(
                bytes <= 64 * 1024,
                TaskSnapshotError::ResourceExhausted("Source status material")
            );
            guards.push(ledger.register_owned_bytes(
                &scope(),
                InputMemoryCategory::Candidate,
                OwnedBytesEstimate {
                    payload_bytes: 0,
                    metadata_estimate_bytes: u64::try_from(bytes)?,
                },
            )?);
            Ok(())
        })
        .err()
        .context("oversize damaged status accepted")?;
        assert!(
            matches!(
                error.downcast_ref::<TaskSnapshotError>(),
                Some(TaskSnapshotError::ResourceExhausted(_))
            ),
            "{error:#}"
        );
        drop(guards);
        assert_eq!(ledger.report()?.observed_bytes, 0);
        Ok(())
    })
}

#[test]
fn repeated_output_preparation_is_stable_without_retired_tables() -> Result<()> {
    use crate::runtime_db::task_snapshot::retired_tables_test_support::{
        drop_retired_task_tables, ensure_retired_task_tables_absent,
    };
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        drop_retired_task_tables(tx)?;
        task_locator(tx)?;
        message(
            tx,
            "accepted-source",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: "output-task".into(),
            },
            Some("output-task"),
            None,
        )?;
        let capture = || {
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                .require_current()?
                .resident
                .capture(&request().capture)
        };
        let initial = capture()?;
        assert_eq!(
            initial
                .output_source("output-task")?
                .unwrap()
                .message
                .key
                .id,
            "accepted-source"
        );
        let repeated = capture()?;
        assert_eq!(repeated.coverage.output, initial.coverage.output);
        ensure_retired_task_tables_absent(tx)
    })?;
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}
