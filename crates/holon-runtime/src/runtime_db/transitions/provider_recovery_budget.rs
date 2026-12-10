use super::*;

/// The indexed, append-only charges survive restarts and message pruning.
/// Only invoked for a newly applied source settlement, in the same write
/// transaction as successor admission. A rollback does not spend a slot.
pub(super) fn charge_provider_recovery_successor_tx(
    tx: &Transaction<'_>,
    recovery: &MessageEnvelope,
    turn: &TurnRecord,
    source_message_id: &str,
) -> Result<Option<AuditEvent>> {
    const LIMIT: u32 = 8;
    let root = crate::runtime::provider_recovery::successor_budget_root(recovery)?;
    let baseline: Option<u32> = tx
        .query_row(
            "SELECT legacy_used FROM provider_recovery_budget_baselines
             WHERE agent_id = ?1 AND root_message_id = ?2",
            params![recovery.agent_id, root],
            |row| row.get(0),
        )
        .optional()?;
    let baseline = match baseline {
        Some(used) => used,
        None => {
            let (used, stop_reason) = legacy_provider_recovery_baseline_tx(
                tx,
                &recovery.agent_id,
                &root,
                source_message_id,
            )?;
            tx.execute(
                "INSERT INTO provider_recovery_budget_baselines (
                    agent_id, root_message_id, legacy_used, stop_reason
                 ) VALUES (?1, ?2, ?3, ?4)",
                params![recovery.agent_id, root, used, stop_reason],
            )?;
            used
        }
    };
    let charged: u32 = tx.query_row(
        "SELECT COUNT(*) FROM provider_recovery_successors
         WHERE agent_id = ?1 AND root_message_id = ?2",
        params![recovery.agent_id, root],
        |row| row.get(0),
    )?;
    let used = baseline + charged;
    if used >= LIMIT {
        return Ok(Some(AuditEvent::legacy(
            "provider_recovery_budget_exhausted",
            serde_json::json!({
                "agent_id": recovery.agent_id,
                "root_message_id": root,
                "source_turn_id": turn.turn_id,
                "used": used,
                "limit": LIMIT,
            }),
        )));
    }
    tx.execute(
        "INSERT INTO provider_recovery_successors (
             agent_id, root_message_id, source_turn_id, successor_message_id
         ) VALUES (?1, ?2, ?3, ?4)",
        params![recovery.agent_id, root, turn.turn_id, recovery.id],
    )?;
    Ok(None)
}

/// Follow indexed predecessors reachable from the settlement input, not a
/// scan of older messages. Persist only a proven lower bound; a gap does not
/// authorize adopting history or treating a storage error as missing proof.
pub(super) fn legacy_provider_recovery_baseline_tx(
    tx: &Transaction<'_>,
    agent: &str,
    root: &str,
    source: &str,
) -> Result<(u32, Option<&'static str>)> {
    use crate::runtime::provider_recovery::{continuity_sources, explicit_successor_budget_root};
    const MAX_HOPS: u32 = 64;
    const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
    let mut remaining_bytes = MAX_PAYLOAD_BYTES;
    let mut visited = BTreeSet::new();
    let mut cursor = source.to_owned();
    for used in 0..MAX_HOPS {
        if cursor == root {
            return Ok((used, None));
        }
        visited.insert(cursor.clone());
        let payload = tx
            .query_row(
                "SELECT CASE WHEN length(CAST(payload_json AS BLOB)) <= ?3 THEN payload_json END
                 FROM messages WHERE agent_id = ?1 AND evidence_id = ?2",
                params![agent, cursor, remaining_bytes],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?;
        let payload = match payload {
            Some(Some(payload)) => payload,
            Some(None) => return Ok((used, Some("payload_bytes"))),
            None => return Ok((used, Some("missing_message"))),
        };
        remaining_bytes -= payload.len();
        let Ok(message) = serde_json::from_str::<MessageEnvelope>(&payload) else {
            return Ok((used, Some("invalid_message")));
        };
        if message.agent_id != agent || message.id != cursor {
            return Ok((used, Some("message_identity")));
        }
        if !matches!(explicit_successor_budget_root(&message), Ok(Some(id)) if id == root) {
            return Ok((used, Some("missing_or_different_explicit_root")));
        }
        let Ok(Some((turn, predecessor, terminal))) = continuity_sources(&message) else {
            return Ok((used, Some("unproven_continuity")));
        };
        if visited.contains(&predecessor) {
            return Ok((used, Some("cycle")));
        }
        let terminal = serde_json::to_value(terminal)?;
        let terminal = terminal
            .as_str()
            .context("expected textual Turn terminal kind")?;
        let proved = tx.query_row(
            "SELECT EXISTS (
               SELECT 1 FROM conversation_input_assignments a
               JOIN turn_records t ON t.turn_id = a.turn_id AND t.agent_id = a.agent_id
               JOIN messages m ON m.evidence_id = a.message_id AND m.agent_id = a.agent_id
               WHERE a.message_id = ?1 AND a.agent_id = ?2
                 AND a.turn_id = ?3 AND t.terminal_kind = ?4
                 AND t.trigger_message_id = a.message_id
             )",
            params![predecessor, agent, turn, terminal],
            |row| row.get::<_, bool>(0),
        )?;
        if !proved {
            return Ok((used, Some("unproven_source_assignment_or_terminal")));
        }
        cursor = predecessor;
    }
    Ok((MAX_HOPS, (cursor != root).then_some("depth_limit")))
}
