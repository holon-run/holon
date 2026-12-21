use super::*;
use crate::runtime::tests::support::{context_config, tempdir, StubProvider};

async fn fixture() -> Result<(tempfile::TempDir, RuntimeHandle)> {
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )?;
    Ok((home, runtime))
}
fn recovery(owner: &str, subsystem: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: subsystem.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "actual active Queue source".into(),
        },
    );
    message
        .source_refs
        .insert("task_result_owner_key".into(), owner.into());
    message
}

#[tokio::test]
async fn outstanding_recovery_uses_only_captured_active_sources_after_tables_removed() -> Result<()>
{
    let (_home, runtime) = fixture().await?;
    let first = recovery("owner-a", "task_result_recovery");
    let first_id = first.id.clone();
    runtime.enqueue(first).await?;
    runtime
        .enqueue(recovery("owner-a", "other_subsystem"))
        .await?;
    let second = recovery("owner-b", "task_result_recovery");
    let second_id = second.id.clone();
    runtime.enqueue(second).await?;
    let (first, second) = {
        let mut mutation = runtime.begin_mutation().await?;
        (
            prepare_outstanding_recovery_message_id(&runtime, &mut mutation, None, "owner-a")
                .await?
                .context("actual first source")?,
            prepare_outstanding_recovery_message_id(&runtime, &mut mutation, None, "owner-b")
                .await?
                .context("actual second source")?,
        )
    };
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("DROP TABLE queue_entries;DROP TABLE messages")?;
        Ok(())
    })?;
    assert_eq!(first.id(), first_id);
    assert_eq!(second.id(), second_id);
    assert_eq!(
        outstanding(&first._inputs, &first._queue, None, "owner-a")?,
        Some(first_id.as_str())
    );
    assert_eq!(
        outstanding(&second._inputs, &second._queue, None, "owner-b")?,
        Some(second_id.as_str())
    );
    let mut first = first;
    first
        ._inputs
        .records
        .retain(|r| r.locator.key != Key::new(Family::Message, &first_id));
    assert!(
        outstanding(&first._inputs, &first._queue, None, "owner-a").is_err(),
        "missing selected body is not an empty active queue"
    );
    Ok(())
}

#[tokio::test]
async fn recovery_queue_rejects_malformed_source_without_size_quota() -> Result<()> {
    let (_home, runtime) = fixture().await?;
    let source = recovery("owner", "task_result_recovery");
    let id = source.id.clone();
    runtime.enqueue(source).await?;
    let mutation = runtime.begin_mutation().await?;
    let scope = mutation.input_evidence_scope();
    runtime.inner.runtime_db.transaction(|tx| {
        let normal = queue_observation_tx(tx, &scope, &mutation.state, None, None)?;
        assert_eq!(normal.ids, vec![id.clone()]);
        Ok(())
    })?;
    runtime.inner.runtime_db.transaction(|tx| {
        let huge = "q".repeat(512 * 1024);
        // Inject corruption below the JSON expression index, not through it.
        tx.execute_batch("DROP INDEX idx_messages_agent_trusted_operator;")?;
        tx.execute(
            "UPDATE messages SET message_id=?1,payload_json='{' WHERE message_id=?2",
            params![huge, id],
        )?;
        tx.execute(
            "UPDATE queue_entries SET message_id=?1 WHERE message_id=?2",
            params![huge, id],
        )?;
        let error = queue_observation_tx(tx, &scope, &mutation.state, None, None)
            .err()
            .context("oversize rejected")?;
        assert!(
            !(matches!(
                error.downcast_ref::<crate::runtime_db::task_snapshot::TaskSnapshotError>(),
                Some(
                    crate::runtime_db::task_snapshot::TaskSnapshotError::ResourceExhausted(
                        "recovery Queue adapter"
                    )
                )
            ))
        );
        Ok(())
    })?;
    Ok(())
}
