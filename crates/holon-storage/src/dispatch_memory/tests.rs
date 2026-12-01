use holon_domain::input_mutation_receipt::{InputMutationFamily, PreparedInputMutation};

use super::*;
use crate::input_mutation_receipts::insert_receipt_tx;
use crate::schema::{DISPATCH_MEMORY_SCHEMA, INPUT_MUTATION_RECEIPT_SCHEMA};

fn key(incarnation: u64, turn: &str) -> EpisodeMemoryKey {
    EpisodeMemoryKey {
        agent_id: "agent-a".into(),
        identity_incarnation: incarnation,
        actual_dispatch_turn_id: turn.into(),
    }
}

fn scope(incarnation: u64) -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: incarnation,
    }
}

fn invocation(message: &str, index: u64) -> EpisodeMemoryInvocation {
    EpisodeMemoryInvocation {
        message_id: message.into(),
        turn_index: index,
    }
}

#[test]
fn checkpoint_update_preserves_original_address_and_seed_and_can_roll_back() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    connection.execute_batch(DISPATCH_MEMORY_SCHEMA)?;
    let address = key(1, "turn-a");
    let original = invocation("message-a", 1);
    let seed = "a".repeat(64);
    let original_digest = "b".repeat(64);
    let later_digest = "c".repeat(64);
    let started = r#"{ "state": "started" }"#;
    let tx = connection.transaction()?;
    write_checkpoint_tx(
        &tx,
        &address,
        &original,
        "started",
        &seed,
        &original_digest,
        started,
    )?;
    tx.commit()?;

    let tx = connection.transaction()?;
    assert!(has_unfinished_checkpoint_on(&tx, &scope(1))?);
    assert!(!has_dispatch_memory_checkpoint_on(
        &tx,
        &scope(2),
        "turn-a"
    )?);
    assert!(load_checkpoint_on(&tx, &key(2, "turn-a"))?.is_none());
    let done = r#"{ "state": "done" }"#;
    write_checkpoint_tx(
        &tx,
        &address,
        &invocation("foreign-message", 2),
        "done",
        &"d".repeat(64),
        &later_digest,
        done,
    )?;
    let row = load_checkpoint_on(&tx, &address)?.unwrap();
    assert_eq!(row.invocation, original);
    assert_eq!(row.seed_digest, seed);
    assert_eq!(row.record_digest, later_digest);
    assert_eq!(row.state, "done");
    assert_eq!(row.payload_json, done);
    assert!(!has_unfinished_checkpoint_on(&tx, &scope(1))?);
    assert!(has_dispatch_memory_checkpoint_on(&tx, &scope(1), "turn-a")?);
    assert_eq!(
        binding_header_material_on(&tx, &address)?,
        Some(("done".into(), done.len()))
    );
    tx.rollback()?;

    let row = load_checkpoint_on(&connection, &address)?.unwrap();
    assert_eq!(row.record_digest, original_digest);
    assert_eq!(row.state, "started");
    assert_eq!(row.payload_json, started);
    Ok(())
}

#[test]
fn startup_scan_excludes_retired_handoffs_but_retention_can_still_validate_them() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    assert_eq!(unfinished_retention_material_on(&connection)?, None);
    connection.execute_batch(DISPATCH_MEMORY_SCHEMA)?;
    let tx = connection.transaction()?;
    let digest = "a".repeat(64);
    let payload = r#"{"state":"started","text":"界"}"#;
    for (inc, turn, state, index) in [
        (2, "retired", "started", 1),
        (1, "current-界", "started", 2),
        (1, "previous", "done", 1),
    ] {
        write_checkpoint_tx(
            &tx,
            &key(inc, turn),
            &invocation("消息", index),
            state,
            &digest,
            &digest,
            payload,
        )?;
    }
    tx.execute(
        "INSERT INTO dispatch_memory_retired_handoffs (
            agent_id, identity_incarnation, turn_id, source_message_id, turn_index,
            seed_digest, checkpoint_digest, control_command_id, control_digest, run_id,
            runtime_lease_id, record_digest, payload_json
         ) VALUES ('agent-a', 2, 'retired', '消息', 1, ?1, ?1, 'stop-a', ?1, 'run-a',
                   'lease-a', ?1, '{}')",
        [&digest],
    )?;
    assert_eq!(
        startup_checkpoint_address_material_on(&tx, &scope(1))?,
        (1, "agent-a".len() + "current-界".len() + "消息".len() + 96)
    );
    assert_eq!(
        startup_checkpoint_address_material_on(&tx, &scope(2))?,
        (0, 0)
    );
    assert_eq!(
        unfinished_retention_material_on(&tx)?,
        Some((1, payload.len()))
    );

    let mut visited = Vec::new();
    visit_startup_checkpoint_addresses_on(&tx, &scope(1), &mut |turn, invocation| {
        visited.push((turn, invocation));
        Ok(())
    })?;
    assert_eq!(visited, vec![("current-界".into(), invocation("消息", 2))]);
    let mut turns = Vec::new();
    visit_unfinished_checkpoints_on(&tx, &mut |key, _| {
        turns.push(key.actual_dispatch_turn_id);
        Ok(())
    })?;
    assert_eq!(turns, ["current-界", "retired"]);
    Ok(())
}

#[test]
fn preflight_sizes_match_sql_headers_and_the_largest_linked_receipt() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    connection.execute_batch(DISPATCH_MEMORY_SCHEMA)?;
    connection.execute_batch(INPUT_MUTATION_RECEIPT_SCHEMA)?;
    let tx = connection.transaction()?;
    let address = key(1, "turn-a");
    let invocation = invocation("message-a", 1);
    let digest = "a".repeat(64);
    let at = "2026-12-01T00:00:00.123456789Z".parse()?;
    let mut expected = 0;
    for (nonce, repeat) in [("start", 1), ("member", 10), ("unrelated", 100)] {
        let prepared = PreparedInputMutation::new(
            InputMutationFamily::WorkItem,
            nonce.into(),
            vec![scope(1)],
            digest.clone(),
            at,
        )?;
        let outcome = serde_json::to_string(&"界".repeat(repeat))?;
        insert_receipt_tx(&tx, &prepared, &outcome, at, &digest)?;
        if nonce != "unrelated" {
            expected = expected.max(serde_json::to_string(&prepared)?.len() + outcome.len());
        }
    }
    let payload = serde_json::to_string(&serde_json::json!({
        "state": "pending",
        "start": {
            "key": address, "invocation": invocation,
            "source_sequence": 1, "source_kind": "operator_prompt", "digest": digest,
        },
        "original_start": {"command_nonce": "start"},
        "obligation": {"members": {"member": {"original": {"command_nonce": "member"}}}},
        "unused_body": "界".repeat(2000),
    }))?;
    write_checkpoint_tx(
        &tx,
        &address,
        &invocation,
        "pending",
        &digest,
        &digest,
        &payload,
    )?;

    assert_eq!(checkpoint_material_on(&tx, &address)?, (payload.len(), 1));
    assert_eq!(max_checkpoint_receipt_bytes_on(&tx, &address)?, expected);
    let header = load_binding_header_on(&tx, &address)?;
    assert_eq!(header.invocation, invocation);
    assert_eq!(header.state, header.payload_state);
    assert_eq!(
        binding_header_material_on(&tx, &address)?,
        Some(("pending".into(), header.header_json.len()))
    );
    let (retired, record_digest) = load_retired_header_on(&tx, &address)?;
    assert_eq!(
        retired_header_bytes_on(&tx, &address)?,
        retired.header_json.len()
    );
    assert_eq!(record_digest, digest);
    assert!(retired.header_json.len() < header.header_json.len());
    assert!(header.header_json.len() < payload.len());
    Ok(())
}
