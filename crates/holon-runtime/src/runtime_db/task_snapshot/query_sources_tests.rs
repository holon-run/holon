use super::*;
use crate::{
    config::StateMemoryLimits,
    runtime::input_evidence_budget::InputEvidenceBudgetLedger,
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
    observe_output_heads_tx(tx, &scope(), &[task])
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

        let observe_authorized = || -> Result<(CapturedTasks, TaskOutputCoverage)> {
            let current = super::super::loader::prepare_task_output_snapshot_with_budget_tx(
                tx,
                &scope(),
                &request(),
                &ledger,
            )?
            .require_current()?;
            let captured = current.resident.capture(&request().capture)?;
            let heads = super::super::observe_authorized_task_output_heads_tx(
                tx,
                current.facts.state.as_ref().unwrap(),
                &captured,
                &["output-task"],
                &request(),
                &ledger,
            )?;
            Ok((captured, heads))
        };
        let (_, before_heads) = observe_authorized()?;
        let raw = message_envelope("unpublished-tail", MessageKind::TaskResult, task_origin(), Some("output-task"));
        append_message_tx(tx, &raw)?;
        let (after, after_heads) = observe_authorized()?;
        assert_eq!(after_heads, before_heads);
        let fact = after
            .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
            .unwrap();
        assert_eq!(
            after_heads.head(&fact.locator)?.unwrap().message.key.id,
            "recent-other"
        );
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
    Ok(())
}

#[test]
fn output_source_explicit_none_requires_exact_task_version() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        let selected = observe(tx, &task)?;
        assert!(selected.head(&task)?.is_none());
        let mut newer = task.clone();
        newer.revision += 1;
        assert!(selected.head(&newer).is_err());
        Ok(())
    })
}

#[test]
fn output_source_scalar_budget_precedes_corrupt_locator_decode_and_releases_guard() -> Result<()> {
    let (_dir, db) = fresh()?;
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
        let error = observe_output_heads_tx(tx, &scope(), &[&task]).unwrap_err();
        assert!(format!("{error:#}").contains("Message source hash differs"));
        Ok(())
    })
}

#[test]
fn historical_output_source_explain_uses_v131_partial_expression_index() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| {
        let mut stmt = tx.prepare(&format!(
            "EXPLAIN QUERY PLAN
             SELECT m.evidence_id FROM messages m
             WHERE {OWNED_MESSAGE} AND ({TASK_SOURCE_ID}) IS NOT NULL
               AND ({TASK_SOURCE_ID})=?3 AND (m.kind='task_result')=?4
             ORDER BY m.message_seq DESC,m.created_at DESC,m.message_id DESC,m.evidence_id ASC
             LIMIT 1"
        ))?;
        let details = stmt
            .query_map(
                params![
                    scope().agent_id,
                    scope().identity_incarnation,
                    "output-task",
                    true
                ],
                |row| row.get::<_, String>(3),
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .join(" | ");
        assert!(
            details.contains("idx_messages_task_output_source"),
            "expected v131 partial expression index in EXPLAIN QUERY PLAN, got: {details}"
        );
        Ok(())
    })
}

#[test]
fn task_coverage_wire_format_is_forward_and_rollback_compatible_without_output_field() -> Result<()>
{
    #[derive(serde::Deserialize)]
    struct LegacyRollbackTaskCoverage {
        revision: u64,
        #[serde(default)]
        output: TaskOutputCoverage,
    }

    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        task_locator(tx)?;
        let current =
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                .require_current()?;
        let new_json: String = tx.query_row(
            "SELECT coverage_json FROM task_domain_current WHERE agent_id=?1",
            [scope().agent_id],
            |row| row.get(0),
        )?;
        assert!(
            !serde_json::from_str::<serde_json::Value>(&new_json)?
                .as_object()
                .unwrap()
                .contains_key("output"),
            "new TaskCoverage stops persisting eager output heads"
        );
        // Rollback check: pre-#5837 binary had `#[serde(default)] pub output: TaskOutputCoverage`.
        let rolled_back: LegacyRollbackTaskCoverage = serde_json::from_str(&new_json)?;
        assert_eq!(rolled_back.revision, current.resident.coverage().revision);
        assert!(rolled_back.output.window.is_none() && rolled_back.output.heads.is_empty());
        let records_map = current
            .resident
            .selected_install_records()
            .into_iter()
            .map(|r| (r.locator.key.clone(), r))
            .collect();
        rolled_back.output.validate(&scope(), &records_map)?;

        // Forward upgrade check: old `coverage_json` with `"output": {...}` decodes cleanly.
        let mut with_legacy_output: serde_json::Value = serde_json::from_str(&new_json)?;
        with_legacy_output["output"] = serde_json::json!({
            "window": {"message_ids": ["legacy-msg"], "is_exhaustive": true},
            "heads": {}
        });
        tx.execute(
            "UPDATE task_domain_current SET coverage_json=?1 WHERE agent_id=?2",
            params![with_legacy_output.to_string(), scope().agent_id],
        )?;
        let reloaded = super::super::loader::current_coverage(tx, &scope())?.unwrap();
        assert_eq!(&reloaded, current.resident.coverage());
        Ok(())
    })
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
fn standalone_source_ack_does_not_advance_task_revision_or_invalidate_task_reader_candidate(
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
    let candidate = db
        .read_for_preparation(|tx| {
            prepare_task_candidate_tx(
                tx,
                &scope(),
                &crate::types::AgentState::new(&scope().agent_id),
                &request(),
                &ledger,
            )
        })?
        .context("reader candidate missing")?;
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
    assert!(
        ack.task_delta.is_none(),
        "Message-only ACK no longer rewrites TaskCoverage inside the writer lock"
    );
    assert_eq!(
        db.transaction(
            |tx| Ok(super::super::loader::current_coverage(tx, &scope())?
                .unwrap()
                .revision)
        )?,
        before.coverage().revision
    );
    // Candidate prepared before Message-only ACK commits without wasted retry.
    let committed_candidate =
        db.transaction_once(|tx| commit_task_candidate_tx(tx, &scope(), candidate))?;
    assert_eq!(
        committed_candidate.coverage().revision,
        before.coverage().revision
    );
    // Read-time output observation sees the newly ACKed source immediately in one snapshot.
    let captured = committed_candidate.capture(&request().capture)?;
    let fact = captured
        .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
        .unwrap();
    let observed = db.read_for_preparation(|tx| {
        super::super::observe_authorized_task_output_heads_tx(
            tx,
            &crate::types::AgentState::new(&scope().agent_id),
            &captured,
            &["output-task"],
            &request(),
            &ledger,
        )
    })?;
    assert_eq!(
        observed.head(&fact.locator)?.unwrap().message.key.id,
        "standalone-source"
    );

    // Idempotent replay also leaves TaskCoverage untouched.
    let InputMutationExecution::Committed {
        value: replay,
        receipt: replay_receipt,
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
        panic!("receiptless Source ACK re-commit must succeed as an idempotent no-op")
    };
    assert!(!replay_receipt.outcome.applied);
    assert_eq!(replay_receipt.outcome.result, receipt.outcome.result);
    assert!(replay.task_delta.is_none());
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
            "DELETE FROM task_domain_current WHERE agent_id=?1",
            params![scope().agent_id],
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
    assert!(ack.task_delta.is_none());
    assert!(
        db.transaction(|tx| super::super::loader::current_coverage(tx, &scope()))?
            .is_none(),
        "Source-only ACK cannot establish a missing complete Task domain"
    );
    drop(ack);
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
    let prepared = prepared_source("rolled-back-standalone", "rolled-back-standalone-command")?
        .with_fault_for_test(crate::runtime_db::transitions::TransitionFaultPoint::BeforeCommit);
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
    assert!(
        format!("{error:#}").contains("injected runtime transition fault at BeforeCommit"),
        "{error:#}"
    );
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
    Ok(())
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
            let observe_current = || -> Result<(CapturedTasks, TaskOutputCoverage)> {
                let current = super::super::loader::prepare_task_output_snapshot_with_budget_tx(
                    tx,
                    &scope(),
                    &request(),
                    &ledger,
                )?
                .require_current()?;
                let captured = current.resident.capture(&request().capture)?;
                let heads = super::super::observe_authorized_task_output_heads_tx(
                    tx,
                    current.facts.state.as_ref().unwrap(),
                    &captured,
                    &["output-task"],
                    &request(),
                    &ledger,
                )?;
                Ok((captured, heads))
            };
            if prepare_first {
                let (before, before_heads) = observe_current()?;
                let fact = before
                    .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
                    .unwrap();
                assert_eq!(
                    before_heads.head(&fact.locator)?.unwrap().message.key.id,
                    "accepted-other"
                );
                assert_eq!(before_heads.window.unwrap().message_ids, ["accepted-other"]);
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
                let (current, current_heads) = observe_current()?;
                let fact = current
                    .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
                    .unwrap();
                let head = current_heads.head(&fact.locator)?.unwrap();
                assert_eq!(head.message.key.id, "accepted-other");
                assert_eq!(head.availability, TaskOutputSourceAvailability::Present);
                assert_eq!(
                    current_heads.window.unwrap().message_ids,
                    ["not-yet-published", "accepted-other"]
                );
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn published_failed_status_rejects_rewrite_and_only_a_new_ack_changes_output() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        task_locator(tx)?;
        let observe_current = || -> Result<(CapturedTasks, TaskOutputCoverage)> {
            let current = super::super::loader::prepare_task_output_snapshot_with_budget_tx(
                tx,
                &scope(),
                &request(),
                &ledger,
            )?
            .require_current()?;
            let captured = current.resident.capture(&request().capture)?;
            let heads = super::super::observe_authorized_task_output_heads_tx(
                tx,
                current.facts.state.as_ref().unwrap(),
                &captured,
                &["output-task"],
                &request(),
                &ledger,
            )?;
            Ok((captured, heads))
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
            let (current, current_heads) = observe_current()?;
            let fact = current
                .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
                .unwrap();
            let head = current_heads.head(&fact.locator)?.unwrap();
            assert_eq!(head.message.key.id, id);
            assert_eq!(head.message_status, expected);
            assert_eq!(current.records.len(), 1, "Output metadata does not retain the Message body in Task capture");
        }
        let (_, failed_heads) = observe_current()?;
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
        let (observed, observed_heads) = observe_current()?;
        let fact = observed
            .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
            .unwrap();
        assert_eq!(observed_heads, failed_heads);
        assert_eq!(observed_heads.head(&fact.locator)?.unwrap().message_status, TaskStatus::Failed);

        let completed = append_status("completed-source", Some("completed".to_owned()))?;
        assert_eq!(observe_current()?.1, failed_heads, "new ID is not a new Output until ACK");
        ack(completed)?;
        let (observed, observed_heads) = observe_current()?;
        let fact = observed
            .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
            .unwrap();
        let head = observed_heads.head(&fact.locator)?.unwrap();
        assert_eq!(head.message.key.id, "completed-source");
        assert_eq!(head.message_status, TaskStatus::Completed);
        assert_eq!(canonical_row()?, row_before);
        Ok(())
    })?;
    Ok(())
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
        let observe_current = || -> Result<(CapturedTasks, TaskOutputCoverage)> {
            let current =
                prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                    .require_current()?;
            let captured = current.resident.capture(&request().capture)?;
            let heads = super::super::observe_authorized_task_output_heads_tx(
                tx,
                current.facts.state.as_ref().unwrap(),
                &captured,
                &["output-task"],
                &request(),
                &ledger,
            )?;
            Ok((captured, heads))
        };
        let (initial, initial_heads) = observe_current()?;
        let fact = initial
            .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
            .unwrap();
        assert_eq!(
            initial_heads.head(&fact.locator)?.unwrap().message.key.id,
            "accepted-source"
        );
        let (_, repeated_heads) = observe_current()?;
        assert_eq!(repeated_heads, initial_heads);
        ensure_retired_task_tables_absent(tx)
    })?;
    Ok(())
}

#[test]
fn output_priority_covers_all_four_places_newer_status_vs_older_result_prune_and_reincarnation(
) -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        let task = task_locator(tx)?;
        let origin = || MessageOrigin::Task {
            task_id: "output-task".into(),
        };
        let noise_origin = || MessageOrigin::System {
            subsystem: "window-shift".into(),
        };

        // 1. Older TaskResult + newer TaskStatus inside the 200-message window -> RecentResult wins.
        message(
            tx,
            "older-result",
            MessageKind::TaskResult,
            origin(),
            Some("output-task"),
            None,
        )?;
        message(
            tx,
            "newer-status",
            MessageKind::TaskStatus,
            origin(),
            Some("output-task"),
            None,
        )?;
        let observed = observe(tx, &task)?;
        let head = observed.head(&task)?.unwrap();
        assert_eq!(
            (head.message.key.id.as_str(), head.place),
            ("older-result", TaskOutputSourcePlace::RecentResult)
        );

        // 2. Push `older-result` across the 200-message boundary while `newer-status`
        //    is still the 200th ACKed message -> RecentOther (`newer-status`) wins over HistoricalResult.
        for idx in 0..199 {
            message(
                tx,
                &format!("shift-a-{idx:03}"),
                MessageKind::SystemTick,
                noise_origin(),
                None,
                None,
            )?;
        }
        let observed = observe(tx, &task)?;
        let head = observed.head(&task)?.unwrap();
        assert_eq!(
            (head.message.key.id.as_str(), head.place),
            ("newer-status", TaskOutputSourcePlace::RecentOther)
        );

        // 3. Push `newer-status` across the 200-message boundary too (both historical)
        //    -> HistoricalResult (`older-result`) wins over HistoricalOther (`newer-status`).
        message(
            tx,
            "shift-b-000",
            MessageKind::SystemTick,
            noise_origin(),
            None,
            None,
        )?;
        let observed = observe(tx, &task)?;
        let head = observed.head(&task)?.unwrap();
        assert_eq!(
            (head.message.key.id.as_str(), head.place),
            ("older-result", TaskOutputSourcePlace::HistoricalResult)
        );

        // 4. Prune `older-result` -> tombstone excludes it and HistoricalOther (`newer-status`) wins;
        //    single-task recall with the stale `older-result` head fails tombstone recheck.
        let current =
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                .require_current()?;
        let captured = current.resident.capture(&request().capture)?;
        let fact = captured
            .lookup(&TaskKey::new(TaskFamily::Task, "output-task"))?
            .unwrap();
        let stale_head = head.clone();
        crate::runtime_db::input_evidence_snapshot::prune_input_evidence_for_test_tx(
            tx,
            &scope(),
            &[crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                "older-result",
            )],
        )?;
        assert!(super::super::prepare_task_output_input_recall_tx(
            tx,
            current.facts.state.as_ref().unwrap(),
            current.resident.coverage().revision,
            fact,
            Some(Some(&stale_head)),
            &request(),
            &ledger,
        )
        .is_err());
        let observed = observe(tx, &task)?;
        let head = observed.head(&task)?.unwrap();
        assert_eq!(
            (head.message.key.id.as_str(), head.place),
            ("newer-status", TaskOutputSourcePlace::HistoricalOther)
        );

        // 5. Same-name reincarnation (`incarnation = 2`): old incarnation-1 and unversioned
        //    messages are invisible to incarnation 2, and incarnation-1 CapturedTasks fails RetiredScope.
        let mut inc2_identity = super::super::tests::identity();
        inc2_identity.incarnation = 2;
        inc2_identity.revision += 1;
        tx.execute(
            "UPDATE agent_identities SET payload_json=?1 WHERE agent_id=?2",
            params![serde_json::to_string(&inc2_identity)?, scope().agent_id],
        )?;
        let stale_err = super::super::observe_authorized_task_output_heads_tx(
            tx,
            current.facts.state.as_ref().unwrap(),
            &captured,
            &["output-task"],
            &request(),
            &ledger,
        )
        .unwrap_err();
        assert!(
            matches!(
                stale_err.downcast_ref::<TaskSnapshotError>(),
                Some(TaskSnapshotError::RetiredScope)
            ),
            "expected RetiredScope for incarnation-1 CapturedTasks after reincarnation, got: {stale_err:#}"
        );
        let inc2_scope = InputEvidenceScope {
            agent_id: scope().agent_id,
            identity_incarnation: 2,
        };
        let mut inc2_locator = task.clone();
        inc2_locator.scope = inc2_scope.clone();
        let inc2_observed = observe_output_heads_tx(tx, &inc2_scope, &[&inc2_locator])?;
        assert!(
            inc2_observed.head(&inc2_locator)?.is_none(),
            "incarnation 2 must never observe incarnation 1 task messages"
        );
        Ok(())
    })
}
