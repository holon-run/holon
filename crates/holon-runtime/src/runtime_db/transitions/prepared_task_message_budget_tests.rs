//! Message proof material belongs to the original Task transaction budget.
use super::*;

#[test]
fn task_message_existing_body_is_reserved_before_duplicate_validation() -> Result<()> {
    let f = initialized_task_fixture()?;
    let ledger = ledger()?;
    let mut queue = f.queue()?;
    queue.command.message_evidence[0].body = MessageBody::Text {
        text: "旧正文".repeat(64 * 1024),
    };
    let source = queue.command.message_evidence[0].clone();
    let admitted =
        PreparedInputTransition::queue(f.scope.clone(), "large-old-source".into(), f.at, queue)?;
    drop(
        f.db.transitions_in_scope(&f.scope)
            .commit_prepared_transition(&admitted)?,
    );
    let old_payload: String = f.db.connection()?.query_row(
        "SELECT payload_json FROM messages WHERE message_id=?1",
        [&source.id],
        |r| r.get(0),
    )?;
    let mut next = command(&f, "task:duplicate-source", TaskStatus::Running);
    let mut small = source;
    small.body = MessageBody::Text {
        text: "small conflicting duplicate".into(),
    };
    next.message_evidence.push(small);
    let original = freeze(&f, "task:duplicate-source", next)?;
    let mut request = load_request();
    request.byte_limit = 1024 * 1024;
    drop(execute(&f, &original, &request, &ledger)?);
    assert!(f.db.tasks().latest("task:duplicate-source")?.is_some());
    assert_eq!(
        f.db.connection()?.query_row(
            "SELECT payload_json FROM messages WHERE message_id=?1",
            [&original_message_id()],
            |r| r.get::<_, String>(0),
        )?,
        old_payload
    );
    assert_eq!(f.receipt_count()?, 2);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}
fn original_message_id() -> String {
    "message:prepared-input".into()
}

#[test]
fn task_new_message_frozen_body_is_reserved_before_any_original_insert() -> Result<()> {
    let f = initialized_task_fixture()?;
    let ledger = ledger()?;
    let mut queue = f.queue()?;
    let mut source = queue.command.message_evidence.remove(0);
    source.body = MessageBody::Text {
        text: "x".repeat(256 * 1024),
    };
    let mut next = command(&f, "task:new-large-source", TaskStatus::Running);
    next.message_evidence.push(source);
    let original = freeze(&f, "task:new-large-source", next)?;
    let mut request = load_request();
    request.byte_limit = 1024 * 1024;
    drop(execute(&f, &original, &request, &ledger)?);
    assert!(f.db.tasks().latest("task:new-large-source")?.is_some());
    assert_eq!(
        f.db.connection()?
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r
                .get::<_, usize>(0))?,
        1
    );
    assert_eq!(f.receipt_count()?, 1);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn task_message_actual_assignment_length_is_reserved_before_projection_read() -> Result<()> {
    let f = initialized_task_fixture()?;
    let ledger = ledger()?;
    let queue = f.queue()?;
    let source = queue.command.message_evidence[0].clone();
    let admitted = PreparedInputTransition::queue(
        f.scope.clone(),
        "small-assigned-source".into(),
        f.at,
        queue,
    )?;
    drop(
        f.db.transitions_in_scope(&f.scope)
            .commit_prepared_transition(&admitted)?,
    );
    // The assignment is separate from the canonical Message author's envelope.
    assert!(source.turn_id.is_none());
    let large_turn = "界".repeat(96 * 1024);
    assert_eq!(
        f.db.connection()?.execute(
            "INSERT INTO conversation_input_assignments(message_id,agent_id,turn_id,revision,assigned_at)
             SELECT evidence_id,agent_id,?4,1,?5 FROM messages
             WHERE agent_id=?1 AND identity_incarnation=?2 AND evidence_id=?3",
            params![
                f.scope.agent_id,
                f.scope.identity_incarnation,
                source.id,
                large_turn,
                crate::runtime_db::repositories::timestamp(f.at),
            ],
        )?,
        1
    );
    let mut next = command(&f, "task:assignment-material", TaskStatus::Running);
    next.message_evidence.push(source);
    let original = freeze(&f, "task:assignment-material", next)?;
    let mut request = load_request();
    request.byte_limit = 1024 * 1024;
    let InputMutationExecution::Committed { value, .. } =
        execute(&f, &original, &request, &ledger)?
    else {
        panic!("initial Task must commit");
    };
    // The Task lookup cap is not a writer cap. Its original Message preflight
    // must retain a guard for all eight copies of the actual assignment bytes.
    let assignment_bytes = u64::try_from(large_turn.len())?;
    assert!(
        value
            .effects
            .task_material_budget_views
            .iter()
            .any(|guard| guard
                .validate_owned_material_binding(&f.scope, &ledger, 8 * assignment_bytes)
                .is_ok()),
        "original Task did not reserve the canonical assignment's byte length"
    );
    assert!(value.effects.task_delta.is_some());
    assert!(f.db.tasks().latest("task:assignment-material")?.is_some());
    assert_eq!(f.receipt_count()?, 2);
    drop(value);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    assert_eq!(
        f.db.connection()?.query_row(
            "SELECT length(CAST(turn_id AS BLOB)) FROM conversation_input_assignments
             WHERE agent_id=?1 AND message_id=?2",
            params![f.scope.agent_id, original_message_id()],
            |r| r.get::<_, u64>(0),
        )?,
        assignment_bytes
    );
    Ok(())
}

#[test]
fn task_message_canonical_id_length_survives_normalized_message_id_drift() -> Result<()> {
    let f = initialized_task_fixture()?;
    let ledger = ledger()?;
    let mut queue = f.queue()?;
    queue.command.message_evidence[0].body = MessageBody::Text {
        text: "x".repeat(256 * 1024),
    };
    let mut source = queue.command.message_evidence[0].clone();
    let admitted = PreparedInputTransition::queue(
        f.scope.clone(),
        "canonical-old-source".into(),
        f.at,
        queue,
    )?;
    drop(
        f.db.transitions_in_scope(&f.scope)
            .commit_prepared_transition(&admitted)?,
    );
    f.db.connection()?.execute(
        "UPDATE messages SET message_id=NULL WHERE evidence_id=?1",
        [&source.id],
    )?;
    source.body = MessageBody::Text {
        text: "small".into(),
    };
    let mut next = command(&f, "task:canonical-id-material", TaskStatus::Running);
    next.message_evidence.push(source);
    let original = freeze(&f, "task:canonical-id-material", next)?;
    let mut request = load_request();
    request.byte_limit = 1024 * 1024;
    drop(execute(&f, &original, &request, &ledger)?);
    assert!(f.db.tasks().latest("task:canonical-id-material")?.is_some());
    assert_eq!(f.receipt_count()?, 2);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    assert_eq!(
        f.db.connection()?.query_row(
            "SELECT message_id FROM messages WHERE evidence_id='message:prepared-input'",
            [],
            |r| r.get::<_, Option<String>>(0)
        )?,
        None
    );
    Ok(())
}
