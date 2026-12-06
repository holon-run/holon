use super::{EvidenceWrites, RevisionWrites};
use crate::tests::migrated_connection;
use anyhow::Result;
use holon_domain::{
    AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
};

#[test]
fn published_message_replay_is_exact_and_never_rewrites_the_row() -> Result<()> {
    let mut conn = migrated_connection()?;
    let tx = conn.transaction()?;
    let writer = EvidenceWrites::new(RevisionWrites::new(|_| Ok(())));
    let mut message = MessageEnvelope::new(
        "agent",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "test".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text { text: "new".into() },
    );
    message.message_seq = Some(1);
    writer.upsert_message_tx(&tx, &message)?;
    message.body = MessageBody::Text {
        text: "before first ACK".into(),
    };
    writer.upsert_message_tx(&tx, &message)?;
    assert_eq!(
        super::committed_message_tx(&tx, &message.agent_id, &message.id)?.body,
        message.body
    );
    tx.execute(
        "UPDATE messages SET identity_incarnation=1,input_evidence_revision=1 WHERE evidence_id=?1",
        [&message.id],
    )?;
    let snapshot = || {
        tx.query_row(
            "SELECT json_array(agent_id,message_id,message_seq,created_at,kind,payload_json,content_hash,
                               identity_incarnation,input_evidence_revision)
             FROM messages WHERE evidence_id=?1",
            [&message.id],
            |row| row.get::<_, String>(0),
        )
    };
    let changes = || tx.query_row("SELECT total_changes()", [], |row| row.get::<_, i64>(0));
    let published = snapshot()?;
    let before = changes()?;
    writer.upsert_message_tx(&tx, &message)?;
    assert_eq!(changes()?, before);
    assert_eq!(snapshot()?, published);

    // Independent corrupt fixture heads verify every field in the guard,
    // including equivalent JSON with different bytes. This is not a write path.
    for (column, bad_value) in [
        ("agent_id", "'other-agent'"),
        ("message_id", "'other'"),
        ("message_seq", "NULL"),
        ("created_at", "'2000-01-01T00:00:00Z'"),
        ("kind", "'control'"),
        ("payload_json", "payload_json || ' '"),
        ("content_hash", "NULL"),
    ] {
        tx.execute_batch("SAVEPOINT mismatch")?;
        tx.execute(
            &format!("UPDATE messages SET {column}={bad_value} WHERE evidence_id=?1"),
            [&message.id],
        )?;
        let invalid = snapshot()?;
        assert_ne!(invalid, published, "{column}");
        let before = changes()?;
        let error = writer.upsert_message_tx(&tx, &message).unwrap_err();
        assert!(
            error.to_string().contains("published message is immutable"),
            "{column}: {error:#}"
        );
        assert_eq!(changes()?, before, "{column}");
        assert_eq!(snapshot()?, invalid, "{column}");
        tx.execute_batch("ROLLBACK TO mismatch; RELEASE mismatch")?;
    }
    Ok(())
}
