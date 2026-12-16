use super::*;

#[test]
fn change_id_collection_ignores_values_beyond_the_depth_budget() {
    let mut nested = serde_json::json!({
        "turn_id": "turn-too-deep",
        "message_id": "message-too-deep",
    });
    for _ in 0..=MAX_CHANGE_ID_JSON_DEPTH {
        nested = serde_json::json!({ "nested": nested });
    }
    let payload = serde_json::json!({
        "turn_id": "turn-visible",
        "message_id": "message-visible",
        "nested": nested,
    });
    let mut turn_ids = std::collections::BTreeSet::new();
    let mut message_ids = std::collections::BTreeSet::new();

    collect_change_ids(&payload, &mut turn_ids, &mut message_ids, 0);

    assert_eq!(turn_ids.into_iter().collect::<Vec<_>>(), ["turn-visible"]);
    assert_eq!(
        message_ids.into_iter().collect::<Vec<_>>(),
        ["message-visible"]
    );
}

#[test]
fn transcript_activity_source_classifies_every_entry_kind_explicitly() {
    // Parameterized on purpose: a new `TranscriptEntryKind` variant has to state
    // whether it backs an activity source instead of being silently ignored, and
    // the four known detail kinds must not be reported as unknown by coverage.
    let cases = [
        (TranscriptEntryKind::IncomingMessage, None),
        (TranscriptEntryKind::AssistantRound, Some(SOURCE_ASSISTANT)),
        (TranscriptEntryKind::ToolResults, None),
        (TranscriptEntryKind::RuntimeFailure, Some(SOURCE_ERROR)),
        (TranscriptEntryKind::ContinuationPrompt, None),
        (TranscriptEntryKind::SubagentPrompt, None),
        (
            TranscriptEntryKind::SubagentAssistantRound,
            Some(SOURCE_ASSISTANT),
        ),
    ];
    for (kind, expected) in cases {
        assert_eq!(transcript_activity_source(&kind), expected, "kind {kind:?}");
        // Coverage decodes stored kinds through this same contract, so every
        // known kind must round-trip instead of looking like an unknown value.
        let stored = serde_json::to_value(&kind).expect("kind serializes");
        let decoded: TranscriptEntryKind = serde_json::from_value(stored).expect("kind decodes");
        assert_eq!(decoded, kind);
    }
    assert!(
        serde_json::from_value::<TranscriptEntryKind>(serde_json::json!("future_kind")).is_err(),
        "unregistered kinds must stay outside the closed vocabulary"
    );
}

#[test]
fn bump_source_revision_uses_partial_activity_seq_index_and_assigns_monotonic_seq() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    crate::migrations::migrate(&mut connection, |_, _| Ok(()))?;

    let plan_details = |sql: &str| -> Result<Vec<String>> {
        let mut stmt = connection.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(3))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    };

    for sql in [
        "INSERT INTO conversation_source_revisions (
           source_kind, source_id, agent_id, turn_id, activity_seq, revision, updated_at
         ) VALUES (
           'tool', 'exec-1', 'agent-a', 'turn-1',
           (SELECT COALESCE(MAX(activity_seq), 0) + 1
            FROM conversation_source_revisions
            WHERE activity_seq IS NOT NULL),
           1, '2026-12-16T00:00:00.000Z'
         )",
        "UPDATE conversation_source_revisions
         SET turn_id = COALESCE(turn_id, 'turn-1'),
             activity_seq = COALESCE(
               activity_seq,
               (SELECT COALESCE(MAX(activity_seq), 0) + 1
                FROM conversation_source_revisions
                WHERE activity_seq IS NOT NULL)
             ),
             revision = 2,
             updated_at = '2026-12-16T00:00:01.000Z'
         WHERE source_kind = 'tool' AND source_id = 'exec-1'",
    ] {
        let details = plan_details(sql)?;
        assert!(
            details
                .iter()
                .any(|detail| detail.contains("idx_conversation_sources_activity_seq")),
            "expected partial index idx_conversation_sources_activity_seq in plan: {details:?}"
        );
        assert!(
            !details
                .iter()
                .any(|detail| detail.contains("idx_conversation_sources_agent_turn_activity")),
            "must not full-scan idx_conversation_sources_agent_turn_activity: {details:?}"
        );
    }

    let writes = RevisionWrites::new(|_| Ok(()));
    let now = Utc::now();
    let tx = connection.transaction()?;
    tx.execute(
        "INSERT INTO conversation_source_revisions (
           source_kind, source_id, agent_id, turn_id, activity_seq, revision, updated_at
         ) VALUES ('transcript', 'null-seq', 'agent-a', NULL, NULL, 1, '2026-12-16T00:00:00.000Z')",
        [],
    )?;
    assert_eq!(
        writes.bump_source_revision_tx(&tx, "tool", "t-1", "agent-a", Some("turn-1"), now)?,
        1
    );
    assert_eq!(
        writes.bump_source_revision_tx(
            &tx,
            "transcript",
            "null-seq",
            "agent-a",
            Some("turn-1"),
            now,
        )?,
        2
    );
    assert_eq!(
        writes.bump_source_revision_tx(&tx, "tool", "t-2", "agent-a", Some("turn-1"), now)?,
        1
    );
    let seqs: Vec<(String, Option<i64>)> = {
        let mut stmt = tx.prepare(
            "SELECT source_id, activity_seq
             FROM conversation_source_revisions
             ORDER BY activity_seq ASC",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    tx.commit()?;
    assert_eq!(
        seqs,
        vec![
            ("t-1".to_string(), Some(1)),
            ("null-seq".to_string(), Some(2)),
            ("t-2".to_string(), Some(3)),
        ]
    );
    Ok(())
}
