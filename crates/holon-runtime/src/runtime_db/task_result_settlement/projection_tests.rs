use super::*;
use crate::types::{
    AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageKind,
    MessageOrigin, Priority, TaskKind, TaskStatus,
};

fn runtime_db() -> (tempfile::TempDir, RuntimeDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )
    .unwrap();
    (dir, db)
}

fn pending_result(
    db: &RuntimeDb,
    index: usize,
    reply_id: Option<&str>,
) -> TaskResultSettlementRecord {
    let now = Utc::now();
    let task = TaskRecord {
        id: format!("projection-task-{index}"),
        agent_id: "agent-a".into(),
        kind: if reply_id.is_some() {
            TaskKind::AgentMessageWait
        } else {
            TaskKind::CommandTask
        },
        status: TaskStatus::Completed,
        created_at: now,
        updated_at: now,
        parent_message_id: Some(format!("projection-result-{index}")),
        work_item_id: Some("work-a".into()),
        summary: None,
        detail: Some(serde_json::json!({
            "rejoin_obligation_id": format!("projection-task-{index}"),
            "rejoin_generation": 1,
            "parent_turn_id": "parent-turn",
            "message_id": reply_id,
            "reply_content_source": reply_id.map(|_| "original_message"),
        })),
        recovery: None,
    };
    let mut message = MessageEnvelope::new(
        &task.agent_id,
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "complete original result body".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    message.id = task.parent_message_id.clone().unwrap();
    message.created_at = now;
    message.work_item_id = task.work_item_id.clone();
    message.task_id = Some(task.id.clone());
    message.metadata = Some(serde_json::json!({
        "task_id": task.id,
        "task_kind": task.kind,
        "task_status": task.status,
        "task_detail": task.detail,
    }));
    db.tasks().upsert(&task).unwrap();
    db.messages().upsert(&message).unwrap();
    db.task_result_settlements()
        .ensure_pending(&task, &message, now)
        .unwrap()
        .unwrap()
}

fn projection(db: &RuntimeDb, message_id: &str) -> IdleInputBatchItem {
    let message = db.messages().by_id(None, message_id).unwrap().unwrap();
    crate::runtime::input_consumption::projection::project_item(&message, usize::MAX, usize::MAX)
        .unwrap()
        .unwrap()
}

fn latest(db: &RuntimeDb, message_id: &str) -> TaskResultSettlementRecord {
    db.task_result_settlements()
        .latest_for_message(message_id)
        .unwrap()
        .unwrap()
}

#[test]
fn snapshot_admission_persists_each_selected_projection() {
    let (_dir, db) = runtime_db();
    let first = pending_result(&db, 0, None);
    let second = pending_result(&db, 1, None);
    let projections = BTreeMap::from([
        (first.message_id.clone(), projection(&db, &first.message_id)),
        (
            second.message_id.clone(),
            projection(&db, &second.message_id),
        ),
    ]);
    let admitted = db
        .task_result_settlements()
        .admit_unsettled_snapshot_with_projections(
            "agent-a",
            Some("work-a"),
            "projection-activation",
            None,
            None,
            Some(&projections),
            Utc::now(),
        )
        .unwrap();
    assert_eq!(admitted.len(), 2);
    for record in admitted {
        assert_eq!(
            record.source_projection,
            projections.get(&record.message_id).cloned()
        );
        assert_eq!(latest(&db, &record.message_id), record);
        assert_eq!(record.state, TaskResultSettlementState::CallerAdmitted);
    }
}

#[test]
fn invalid_snapshot_projection_rolls_back_all_admissions() {
    let (_dir, db) = runtime_db();
    let first = pending_result(&db, 0, None);
    let second = pending_result(&db, 1, None);
    let mut invalid = projection(&db, &second.message_id);
    invalid.rendered = invalid
        .rendered
        .replace("complete original result body", "unrelated result body");
    let projections = BTreeMap::from([
        (first.message_id.clone(), projection(&db, &first.message_id)),
        (second.message_id.clone(), invalid),
    ]);
    assert!(db
        .task_result_settlements()
        .admit_unsettled_snapshot_with_projections(
            "agent-a",
            Some("work-a"),
            "projection-activation",
            None,
            None,
            Some(&projections),
            Utc::now(),
        )
        .is_err());
    assert_eq!(latest(&db, &first.message_id), first);
    assert_eq!(latest(&db, &second.message_id), second);
}

#[test]
fn projection_admission_requires_a_matching_durable_original() {
    for invalid_case in [
        "message_id",
        "source_ref",
        "missing",
        "durable_id",
        "agent_id",
        "sql_agent_id",
        "content_version",
        "origin",
        "routing_context",
        "body",
    ] {
        let (_dir, db) = runtime_db();
        let record = pending_result(&db, 0, None);
        let mut item = projection(&db, &record.message_id);
        match invalid_case {
            "message_id" => item.message_id = "unrelated".into(),
            "source_ref" => item.source_ref = "message:unrelated".into(),
            "content_version" => {
                item.rendered = item.rendered.replacen(
                    "\"content_version\":\"sha256:",
                    "\"content_version\":\"sha256:unrelated",
                    1,
                );
            }
            "origin" => {
                item.rendered = item.rendered.replacen(
                    &format!("\"task_id\":\"{}\"", record.task_id),
                    "\"task_id\":\"unrelated\"",
                    1,
                );
            }
            "routing_context" => {
                item.rendered = item.rendered.replacen(
                    "\"routing_context\":null",
                    "\"routing_context\":{\"message_id\":\"unrelated\"}",
                    1,
                );
            }
            "body" => {
                item.rendered = item
                    .rendered
                    .replace("complete original result body", "unrelated result body");
            }
            "missing" => {
                db.transaction(|tx| {
                    tx.execute(
                        "DELETE FROM messages WHERE message_id = ?1",
                        [&record.message_id],
                    )?;
                    Ok(())
                })
                .unwrap();
            }
            "sql_agent_id" => {
                db.transaction(|tx| {
                    tx.execute(
                        "UPDATE messages SET agent_id = 'unrelated' WHERE message_id = ?1",
                        [&record.message_id],
                    )?;
                    Ok(())
                })
                .unwrap();
            }
            field => {
                let field = if field == "durable_id" {
                    "$.id"
                } else {
                    "$.agent_id"
                };
                db.transaction(|tx| {
                    tx.execute(
                        "UPDATE messages SET payload_json = json_set(payload_json, ?2, 'unrelated')
                             WHERE message_id = ?1",
                        params![record.message_id, field],
                    )?;
                    Ok(())
                })
                .unwrap();
            }
        }
        assert!(
            db.task_result_settlements()
                .admit_message_with_projection(
                    "agent-a",
                    &record.message_id,
                    "projection-activation",
                    Some(&item),
                    Utc::now(),
                )
                .is_err(),
            "{invalid_case}"
        );
        assert_eq!(latest(&db, &record.message_id), record, "{invalid_case}");
    }
}

#[test]
fn projection_original_lengths_are_observed_without_decoding_or_size_quota() {
    let (_dir, db) = runtime_db();
    let record = pending_result(&db, 0, None);
    let item = projection(&db, &record.message_id);
    let projections = BTreeMap::from([(record.message_id.clone(), item.clone())]);
    db.transaction(|tx| {
        tx.execute(
            "UPDATE messages SET payload_json = ?2 WHERE message_id = ?1",
            params![record.message_id, "not-json".repeat(32 * 1024)],
        )?;
        let limits = TaskResultWriteLimits {
            record_limit: 64,
            byte_limit: 64 * 1024,
        };
        for supplied in [
            ResultAdmissionProjections::Message {
                message_id: &record.message_id,
                projection: &item,
            },
            ResultAdmissionProjections::Snapshot(&projections),
        ] {
            let selection = select_admit_message_tx(
                tx,
                "agent-a",
                &record.message_id,
                "projection-activation",
                Utc::now(),
                limits,
            )?;
            let selection = selection.with_admission_projections(Some(supplied), limits)?;
            assert!(selection.material_estimate().payload_bytes > limits.byte_limit);
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(latest(&db, &record.message_id), record);
}

#[test]
fn supplied_snapshot_map_cannot_omit_a_new_source() {
    let (_dir, db) = runtime_db();
    let record = pending_result(&db, 0, None);
    assert!(db
        .task_result_settlements()
        .admit_unsettled_snapshot_with_projections(
            "agent-a",
            Some("work-a"),
            "projection-activation",
            None,
            None,
            Some(&BTreeMap::new()),
            Utc::now(),
        )
        .is_err());
    assert_eq!(latest(&db, &record.message_id), record);
}

#[test]
fn stale_content_projection_cannot_admit_a_changed_original() {
    let (_dir, db) = runtime_db();
    let record = pending_result(&db, 0, None);
    let item = projection(&db, &record.message_id);
    let mut message = db
        .messages()
        .by_id(None, &record.message_id)
        .unwrap()
        .unwrap();
    message.body = MessageBody::Text {
        text: "changed durable body".into(),
    };
    db.messages().upsert(&message).unwrap();
    assert!(db
        .task_result_settlements()
        .admit_message_with_projection(
            "agent-a",
            &record.message_id,
            "projection-activation",
            Some(&item),
            Utc::now(),
        )
        .is_err());
    assert_eq!(latest(&db, &record.message_id), record);
}

#[test]
fn preview_admission_requires_an_explicit_original_prefix() {
    let (_dir, db) = runtime_db();
    let record = pending_result(&db, 0, None);
    let mut message = db
        .messages()
        .by_id(None, &record.message_id)
        .unwrap()
        .unwrap();
    let body = "原始结果正文。".repeat(256);
    message.body = MessageBody::Text { text: body.clone() };
    db.messages().upsert(&message).unwrap();
    let full = projection(&db, &record.message_id);
    let preview = crate::runtime::input_consumption::projection::project_item(
        &message,
        usize::MAX,
        full.rendered.len() - body.len() / 2,
    )
    .unwrap()
    .unwrap();
    assert!(preview
        .rendered
        .contains("representation: bounded_preview\n"));
    assert!(preview.rendered.contains("原始"));
    for (from, to) in [
        ("原始", "伪造"),
        ("original not fully read", "original fully read"),
        ("representation: bounded_preview", "representation: full"),
    ] {
        let mut invalid = preview.clone();
        invalid.rendered = invalid.rendered.replacen(from, to, 1);
        assert!(db
            .task_result_settlements()
            .admit_message_with_projection(
                "agent-a",
                &record.message_id,
                "projection-activation",
                Some(&invalid),
                Utc::now(),
            )
            .is_err());
        assert_eq!(latest(&db, &record.message_id), record);
    }
    let admitted = db
        .task_result_settlements()
        .admit_message_with_projection(
            "agent-a",
            &record.message_id,
            "projection-activation",
            Some(&preview),
            Utc::now(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(admitted.source_projection, Some(preview));
    assert_eq!(latest(&db, &record.message_id), admitted);
}

#[test]
fn admitted_and_settled_projections_are_immutable() {
    let (_dir, db) = runtime_db();
    let record = pending_result(&db, 0, None);
    let item = projection(&db, &record.message_id);
    let repository = db.task_result_settlements();
    let admitted = repository
        .admit_message_with_projection(
            "agent-a",
            &record.message_id,
            "projection-activation",
            Some(&item),
            Utc::now(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(admitted.source_projection, Some(item));
    let mut replacement = projection(&db, &record.message_id);
    replacement.source_ref = "message:unrelated".into();
    assert_eq!(
        repository
            .admit_message_with_projection(
                "agent-a",
                &record.message_id,
                "projection-activation",
                Some(&replacement),
                Utc::now(),
            )
            .unwrap(),
        Some(admitted.clone())
    );
    // A historical admission may be selected again, without replacing its projection.
    let rebound = repository
        .admit_unsettled_snapshot_with_projections(
            "agent-a",
            Some("work-a"),
            "rebound-activation",
            None,
            None,
            Some(&BTreeMap::new()),
            Utc::now(),
        )
        .unwrap();
    assert_eq!(rebound.len(), 1);
    assert_eq!(rebound[0].source_projection, admitted.source_projection);
    repository
        .settle_activation(
            "agent-a",
            "rebound-activation",
            TaskResultSettlementDisposition::ModelDelivered,
            Utc::now(),
        )
        .unwrap();
    let settled = latest(&db, &record.message_id);
    assert!(repository
        .admit_message_with_projection(
            "agent-a",
            &record.message_id,
            "later-activation",
            Some(&replacement),
            Utc::now(),
        )
        .unwrap()
        .is_none());
    assert_eq!(latest(&db, &record.message_id), settled);
    assert_eq!(settled.source_projection, admitted.source_projection);
}

#[test]
fn historical_admission_remains_projection_free() {
    let (_dir, db) = runtime_db();
    let record = pending_result(&db, 0, None);
    let repository = db.task_result_settlements();
    let admitted = repository
        .admit_message(
            "agent-a",
            &record.message_id,
            "legacy-activation",
            Utc::now(),
        )
        .unwrap()
        .unwrap();
    assert!(admitted.source_projection.is_none());
    assert!(admitted.reply_projection.is_none());
    let repeated = repository
        .admit_message_with_projection(
            "agent-a",
            &record.message_id,
            "legacy-activation",
            Some(&projection(&db, &record.message_id)),
            Utc::now(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(repeated, admitted);
}

#[test]
fn reply_admission_persists_result_and_original_reply_atomically() {
    let (_dir, db) = runtime_db();
    let record = pending_result(&db, 0, Some("original-reply"));
    let mut reply = MessageEnvelope::new(
        "agent-a",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "sender-task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "complete original reply body".into(),
        },
    );
    reply.id = "original-reply".into();
    db.messages().upsert(&reply).unwrap();
    db.queue_entries()
        .upsert(&crate::types::QueueEntryRecord {
            message_id: reply.id.clone(),
            agent_id: reply.agent_id.clone(),
            priority: reply.priority,
            status: crate::types::QueueEntryStatus::Queued,
            created_at: reply.created_at,
            updated_at: reply.created_at,
        })
        .unwrap();
    let selected = std::collections::BTreeSet::from([record.result_identity.clone()]);
    let mut projections = BTreeMap::from([(
        record.message_id.clone(),
        projection(&db, &record.message_id),
    )]);
    let repository = db.task_result_settlements();
    assert!(repository
        .admit_reply_message_snapshot_with_projections(
            "agent-a",
            Some("work-a"),
            &reply.id,
            "reply-activation",
            &selected,
            Some(&projections),
            Utc::now(),
        )
        .is_err());
    assert_eq!(latest(&db, &record.message_id), record);
    let mut invalid_reply = projection(&db, &reply.id);
    invalid_reply.rendered = invalid_reply
        .rendered
        .replace("complete original reply body", "unrelated reply body");
    projections.insert(reply.id.clone(), invalid_reply);
    assert!(repository
        .admit_reply_message_snapshot_with_projections(
            "agent-a",
            Some("work-a"),
            &reply.id,
            "reply-activation",
            &selected,
            Some(&projections),
            Utc::now(),
        )
        .is_err());
    assert_eq!(latest(&db, &record.message_id), record);
    projections.insert(reply.id.clone(), projection(&db, &reply.id));
    let admitted = repository
        .admit_reply_message_snapshot_with_projections(
            "agent-a",
            Some("work-a"),
            &reply.id,
            "reply-activation",
            &selected,
            Some(&projections),
            Utc::now(),
        )
        .unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(
        admitted[0].source_projection,
        projections.get(&record.message_id).cloned()
    );
    assert_eq!(
        admitted[0].reply_projection,
        projections.get(&reply.id).cloned()
    );
    assert_eq!(latest(&db, &record.message_id), admitted[0]);
}
