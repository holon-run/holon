//! Regression coverage for the #4445 startup seal backfill.
//!
//! A clean shutdown clears `agent_states.current_run_id` before a cross-version
//! upgrade, so the fixed v99 upgrade predicate seals nothing for a dispatch that
//! recovery still resolves (`MissingStart`). The backfill must restore exactly
//! that address from the migrated database and refuse every unprovable case.

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use super::*;
use crate::runtime_db::migrations::{
    apply_migration, backfill_legacy_dispatch_seals, ensure_legacy_dispatch_seals_backfilled,
    LEGACY_DISPATCH_SEALS_BACKFILLED_KEY, MIGRATIONS,
};

const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn stopped_upgrade_fixture() -> Result<Fixture> {
    let f = Fixture::new(false)?;
    f.db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_states SET current_run_id=NULL, status='asleep', payload_json=json_set(payload_json,'$.current_run_id',NULL,'$.status','asleep')",
            [],
        )?;
        tx.execute(
            "UPDATE turn_records SET terminal_kind='completed', completed_at=?1, payload_json=json_set(payload_json,'$.terminal',json_object('kind','completed'))",
            [f.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)],
        )?;
        Ok(())
    })?;
    Ok(f)
}

fn seal_rows(connection: &Connection) -> Result<Vec<(i64, String, String, u64)>> {
    let mut statement = connection.prepare(
        "SELECT identity_incarnation,turn_id,source_message_id,turn_index FROM dispatch_memory_legacy_dispatches ORDER BY turn_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn assert_not_repaired(mutate: impl FnOnce(&Fixture) -> Result<()>) -> Result<()> {
    let f = stopped_upgrade_fixture()?;
    mutate(&f)?;
    let mut connection = f.db.connection()?;
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert!(seal_rows(&connection)?.is_empty());
    Ok(())
}

#[test]
fn clean_shutdown_upgrade_backfills_the_dispatch_v99_missed() -> Result<()> {
    let f = stopped_upgrade_fixture()?;
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.name == "actual_dispatch_memory_responsibility")
        .unwrap();
    let mut connection = f.db.connection()?;
    connection.execute("DELETE FROM schema_migrations WHERE version=99", [])?;
    apply_migration(&mut connection, migration)?;
    assert!(
        seal_rows(&connection)?.is_empty(),
        "the fixed v99 predicate cannot seal a stopped dispatch"
    );
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert_eq!(
        seal_rows(&connection)?,
        vec![(
            1,
            f.start.key.actual_dispatch_turn_id.clone(),
            f.source.id.clone(),
            1
        )]
    );
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert_eq!(seal_rows(&connection)?.len(), 1, "backfill is idempotent");
    drop(connection);
    f.db.transaction(|tx| {
        assert!(is_legacy_dispatch_tx(
            tx,
            f.start.key(),
            f.start.invocation()
        )?);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn already_migrated_database_repairs_in_place_without_rerunning_v99() -> Result<()> {
    let f = stopped_upgrade_fixture()?;
    let mut connection = f.db.connection()?;
    assert!(seal_rows(&connection)?.is_empty());
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert_eq!(seal_rows(&connection)?.len(), 1);
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert_eq!(seal_rows(&connection)?.len(), 1);
    Ok(())
}

#[test]
fn backfill_skips_a_still_live_dispatch_run() -> Result<()> {
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute(
                "UPDATE agent_states SET current_run_id='run:live', payload_json=json_set(payload_json,'$.current_run_id','run:live')",
                [],
            )?;
            Ok(())
        })?;
        Ok(())
    })
}

#[test]
fn backfill_skips_unfinished_or_misindexed_turns() -> Result<()> {
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute(
                "UPDATE turn_records SET terminal_kind=NULL, completed_at=NULL, payload_json=json_remove(payload_json,'$.terminal')",
                [],
            )?;
            Ok(())
        })?;
        Ok(())
    })?;
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute(
                "UPDATE agent_states SET turn_index=2, payload_json=json_set(payload_json,'$.turn_index',2)",
                [],
            )?;
            Ok(())
        })?;
        Ok(())
    })
}

#[test]
fn backfill_skips_missing_or_reassigned_source_messages() -> Result<()> {
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute("DELETE FROM messages", [])?;
            Ok(())
        })?;
        Ok(())
    })?;
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute("UPDATE messages SET agent_id='other-agent'", [])?;
            Ok(())
        })?;
        Ok(())
    })?;
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute(
                "UPDATE turn_records SET payload_json=json_set(json_remove(payload_json,'$.trigger'),'$.input_message_ids',json('[]'))",
                [],
            )?;
            Ok(())
        })?;
        Ok(())
    })
}

#[test]
fn backfill_skips_state_without_current_binding_or_v99_record() -> Result<()> {
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute(
                "UPDATE agent_states SET payload_json=json_remove(payload_json,'$.current_execution_binding')",
                [],
            )?;
            Ok(())
        })?;
        Ok(())
    })?;
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute(
                "UPDATE turn_records SET created_at='2999-01-01T00:00:00.000Z'",
                [],
            )?;
            Ok(())
        })?;
        Ok(())
    })?;
    let f = stopped_upgrade_fixture()?;
    let mut connection = f.db.connection()?;
    connection.execute("DELETE FROM schema_migrations WHERE version=99", [])?;
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert!(seal_rows(&connection)?.is_empty());
    Ok(())
}

#[test]
fn backfill_skips_archived_identity() -> Result<()> {
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute(
                "UPDATE agent_identities SET status='archived', payload_json=json_set(payload_json,'$.status','archived')",
                [],
            )?;
            Ok(())
        })?;
        Ok(())
    })
}

#[test]
fn backfill_never_overwrites_existing_responsibility_records() -> Result<()> {
    assert_not_repaired(|f| {
        f.db.transaction(|tx| {
            tx.execute(
                "INSERT INTO dispatch_memory_checkpoints(agent_id,identity_incarnation,turn_id,source_message_id,turn_index,state,seed_digest,record_digest,payload_json) VALUES(?1,1,?2,?3,1,'started',?4,?4,'{}')",
                params![
                    &f.scope.agent_id,
                    &f.start.key.actual_dispatch_turn_id,
                    &f.source.id,
                    DIGEST
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    })?;
    let f = stopped_upgrade_fixture()?;
    let mut connection = f.db.connection()?;
    connection.execute(
        "INSERT INTO dispatch_memory_legacy_dispatches(agent_id,identity_incarnation,turn_id,source_message_id,turn_index) VALUES(?1,1,?2,'message:other',1)",
        params![&f.scope.agent_id, &f.start.key.actual_dispatch_turn_id],
    )?;
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert_eq!(
        seal_rows(&connection)?,
        vec![(
            1,
            f.start.key.actual_dispatch_turn_id.clone(),
            "message:other".to_string(),
            1
        )]
    );
    Ok(())
}

#[test]
fn backfill_skips_retired_handoff_records() -> Result<()> {
    let f = stopped_upgrade_fixture()?;
    let mut connection = f.db.connection()?;
    connection.execute(
        "INSERT INTO dispatch_memory_retired_handoffs(agent_id,identity_incarnation,turn_id,source_message_id,turn_index,seed_digest,checkpoint_digest,control_command_id,control_digest,run_id,runtime_lease_id,record_digest,payload_json) VALUES(?1,1,?2,?3,1,?4,?4,?5,?4,?5,?5,?4,'{}')",
        params![
            &f.scope.agent_id,
            &f.start.key.actual_dispatch_turn_id,
            &f.source.id,
            DIGEST,
            "control:retired"
        ],
    )?;
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert!(
        seal_rows(&connection)?.is_empty(),
        "a retired handoff on the owning agent must prevent legacy seal backfill"
    );

    // Deleting the retired handoff on the same database makes this address
    // sealable, proving source ownership and all other preconditions passed
    // and only the NOT EXISTS retired-handoff check prevented sealing.
    connection.execute(
        "DELETE FROM dispatch_memory_retired_handoffs WHERE agent_id=?1 AND identity_incarnation=1 AND turn_id=?2",
        params![&f.scope.agent_id, &f.start.key.actual_dispatch_turn_id],
    )?;
    backfill_legacy_dispatch_seals(&mut connection)?;
    assert_eq!(
        seal_rows(&connection)?,
        vec![(
            1,
            f.start.key.actual_dispatch_turn_id.clone(),
            f.source.id.clone(),
            1
        )]
    );
    Ok(())
}

#[test]
fn startup_seal_backfill_records_completion_marker_and_skips_repeat_scans() -> Result<()> {
    let f = stopped_upgrade_fixture()?;
    let mut connection = f.db.connection()?;
    let marker: Option<String> = connection
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [LEGACY_DISPATCH_SEALS_BACKFILLED_KEY],
            |row| row.get(0),
        )
        .optional()?;
    assert_eq!(marker.as_deref(), Some("1"));

    // Subsequent open-time calls skip scanning once the completion marker is set.
    ensure_legacy_dispatch_seals_backfilled(&mut connection)?;
    assert!(seal_rows(&connection)?.is_empty());

    // Clearing the marker simulates a newly upgraded pre-marker database: the
    // first call seals the stopped pre-v99 turn and persists the marker again.
    connection.execute(
        "DELETE FROM runtime_metadata WHERE key = ?1",
        [LEGACY_DISPATCH_SEALS_BACKFILLED_KEY],
    )?;
    ensure_legacy_dispatch_seals_backfilled(&mut connection)?;
    assert_eq!(seal_rows(&connection)?.len(), 1);
    let marker_after: String = connection.query_row(
        "SELECT value FROM runtime_metadata WHERE key = ?1",
        [LEGACY_DISPATCH_SEALS_BACKFILLED_KEY],
        |row| row.get(0),
    )?;
    assert_eq!(marker_after, "1");
    Ok(())
}

/// The full-history statement the candidate lookup replaced (#5319), kept only
/// as the oracle for the business-key comparison.
const FULL_HISTORY_SCAN_SQL: &str = "WITH readable_states AS MATERIALIZED (
             SELECT agent_id,payload_json,current_run_id,turn_index
             FROM agent_states WHERE json_valid(payload_json)
         ),
         readable_identities AS MATERIALIZED (
             SELECT agent_id,status,payload_json
             FROM agent_identities WHERE json_valid(payload_json)
         ),
         readable_turns AS MATERIALIZED (
             SELECT agent_id,turn_id,turn_index,terminal_kind,created_at,payload_json
             FROM turn_records WHERE json_valid(payload_json)
         )
         INSERT INTO dispatch_memory_legacy_dispatches(agent_id,identity_incarnation,turn_id,source_message_id,turn_index)
         SELECT s.agent_id,json_extract(i.payload_json,'$.incarnation'),t.turn_id,json_extract(s.payload_json,'$.current_execution_binding.source_message_id'),t.turn_index
         FROM readable_states s
         JOIN readable_identities i ON i.agent_id=s.agent_id
         JOIN readable_turns t ON t.agent_id=s.agent_id AND t.turn_id=json_extract(s.payload_json,'$.current_turn_id')
         JOIN messages m ON m.agent_id=s.agent_id AND m.evidence_id=json_extract(s.payload_json,'$.current_execution_binding.source_message_id')
         WHERE i.status IN ('active','deleting')
         AND json_extract(i.payload_json,'$.agent_id')=i.agent_id
         AND json_extract(i.payload_json,'$.status')=i.status
         AND json_extract(i.payload_json,'$.incarnation')>0
         AND json_type(s.payload_json,'$.current_execution_binding')='object'
         AND json_type(s.payload_json,'$.current_execution_binding.turn_id')='text'
         AND json_type(s.payload_json,'$.current_execution_binding.source_message_id')='text'
         AND json_type(s.payload_json,'$.current_turn_id')='text'
         AND json_extract(s.payload_json,'$.current_execution_binding.turn_id')=t.turn_id
         AND json_extract(s.payload_json,'$.current_turn_id')=t.turn_id
         AND t.turn_index=s.turn_index
         AND json_extract(s.payload_json,'$.turn_index')=s.turn_index
         AND s.current_run_id IS NULL
         AND json_extract(s.payload_json,'$.current_run_id') IS NULL
         AND t.terminal_kind IS NOT NULL
         AND json_type(t.payload_json,'$.terminal')='object'
         AND (m.turn_id IS NULL OR m.turn_id=t.turn_id)
         AND (EXISTS(SELECT 1 FROM json_each(json_extract(t.payload_json,'$.input_message_ids')) WHERE value=m.evidence_id)
              OR json_extract(t.payload_json,'$.trigger.message_id')=m.evidence_id)
         AND t.created_at < ?1
         AND NOT EXISTS (SELECT 1 FROM dispatch_memory_checkpoints c WHERE c.agent_id=s.agent_id AND c.identity_incarnation=json_extract(i.payload_json,'$.incarnation') AND c.turn_id=t.turn_id)
         AND NOT EXISTS (SELECT 1 FROM dispatch_memory_legacy_dispatches d WHERE d.agent_id=s.agent_id AND d.identity_incarnation=json_extract(i.payload_json,'$.incarnation') AND d.turn_id=t.turn_id)
         AND NOT EXISTS (SELECT 1 FROM dispatch_memory_retired_handoffs r WHERE r.agent_id=s.agent_id AND r.identity_incarnation=json_extract(i.payload_json,'$.incarnation') AND r.turn_id=t.turn_id)";

fn full_history_scan(tx: &Transaction<'_>) -> Result<usize> {
    let applied_at: String = tx.query_row(
        "SELECT applied_at FROM schema_migrations WHERE version = 99",
        [],
        |row| row.get(0),
    )?;
    Ok(tx.execute(FULL_HISTORY_SCAN_SQL, params![applied_at])?)
}

/// Clones the fixture agent's identity, Turn, and stopped State under a new
/// agent id, wiring both the cloned Turn and State to `source_message_id`.
fn clone_agent_with_source(
    tx: &Transaction<'_>,
    source: &str,
    target: &str,
    source_message_id: &str,
) -> Result<()> {
    tx.execute(
        r#"INSERT INTO agent_identities
         SELECT ?1,kind,visibility,ownership,profile_preset,status,parent_agent_id,lineage_parent_agent_id,delegated_from_task_id,created_at,updated_at,archived_at,json_set(payload_json,'$.agent_id',?1),name,name_key
         FROM agent_identities WHERE agent_id=?2"#,
        params![target, source],
    )?;
    tx.execute(
        r#"INSERT INTO turn_records
         SELECT ?1||':turn',turn_index,?1,run_id,current_work_item_id,?3,terminal_kind,created_at,completed_at,
                json_set(payload_json,'$.agent_id',?1,'$.turn_id',?1||':turn','$.trigger.message_id',?3,'$.input_message_ids',json_array(?3)),
                owner_kind,owner_id,replay_source_turn_id,content_deleted_at,identity_incarnation,input_evidence_revision,input_evidence_birth_seq
         FROM turn_records WHERE agent_id=?2"#,
        params![target, source, source_message_id],
    )?;
    tx.execute(
        r#"INSERT INTO agent_states
         SELECT ?1,status,turn_index,current_run_id,current_work_item_id,active_workspace_id,updated_at,
                json_set(payload_json,'$.agent_id',?1,'$.current_turn_id',?1||':turn','$.current_execution_binding.turn_id',?1||':turn','$.current_execution_binding.source_message_id',?3),
                control_revision
         FROM agent_states WHERE agent_id=?2"#,
        params![target, source, source_message_id],
    )?;
    Ok(())
}

/// Clones the fixture agent together with its own owned `messages` row so the
/// clone is sealable unless a caller applies a specific refusal mutation.
fn clone_agent_with_own_source(tx: &Transaction<'_>, f: &Fixture, target: &str) -> Result<String> {
    let mut cloned_source = f.source.clone();
    cloned_source.agent_id = target.to_string();
    cloned_source.id = format!("{target}:message");
    cloned_source.message_seq = None;
    let (cloned_source, inserted) = append_message_tx(tx, &cloned_source)?;
    assert!(inserted);
    clone_agent_with_source(tx, f.scope.agent_id.as_str(), target, &cloned_source.id)?;
    Ok(cloned_source.id)
}

/// One database holding an unmasked positive clone, every single-condition
/// refusal and corruption case (each owning its own source message so the
/// refusal condition is not masked by source ownership), a cross-agent
/// duplicate-source clone, and a reborn incarnation on the fixture agent.
fn mixed_history(f: &Fixture) -> Result<()> {
    let main = f.scope.agent_id.as_str();
    f.db.transaction(|tx| {
        // Positive control using the exact same cloning helper: proves each
        // refusal clone below would be sealed if its mutation were absent.
        clone_agent_with_own_source(tx, f, "eligible-clone")?;

        for agent in [
            "no-binding",
            "live-run",
            "unfinished-turn",
            "misindexed-turn",
            "sealed",
            "checkpointed",
            "retired",
            "archived",
            "post-v99",
            "missing-source",
            "corrupt-state",
            "corrupt-identity",
            "corrupt-turn",
        ] {
            clone_agent_with_own_source(tx, f, agent)?;
        }
        // Dedicated cross-agent duplicate-source case: addresses the fixture
        // agent's source message without owning it.
        clone_agent_with_source(tx, main, "duplicate-source", &f.source.id)?;

        tx.execute("UPDATE agent_states SET payload_json=json_remove(payload_json,'$.current_execution_binding') WHERE agent_id='no-binding'", [])?;
        tx.execute("UPDATE agent_states SET current_run_id='run:live',payload_json=json_set(payload_json,'$.current_run_id','run:live') WHERE agent_id='live-run'", [])?;
        tx.execute("UPDATE turn_records SET terminal_kind=NULL,completed_at=NULL,payload_json=json_remove(payload_json,'$.terminal') WHERE agent_id='unfinished-turn'", [])?;
        tx.execute("UPDATE agent_states SET turn_index=7,payload_json=json_set(payload_json,'$.turn_index',7) WHERE agent_id='misindexed-turn'", [])?;
        tx.execute(
            "INSERT INTO dispatch_memory_legacy_dispatches(agent_id,identity_incarnation,turn_id,source_message_id,turn_index) VALUES('sealed',1,'sealed:turn','sealed:message',1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO dispatch_memory_checkpoints(agent_id,identity_incarnation,turn_id,source_message_id,turn_index,state,seed_digest,record_digest,payload_json) VALUES('checkpointed',1,'checkpointed:turn','checkpointed:message',1,'done',?1,?1,'{}')",
            params![DIGEST],
        )?;
        tx.execute(
            "INSERT INTO dispatch_memory_retired_handoffs(agent_id,identity_incarnation,turn_id,source_message_id,turn_index,seed_digest,checkpoint_digest,control_command_id,control_digest,run_id,runtime_lease_id,record_digest,payload_json) VALUES('retired',1,'retired:turn','retired:message',1,?1,?1,?2,?1,?2,?2,?1,'{}')",
            params![DIGEST, "control:retired"],
        )?;
        // The fixture agent itself is on a later incarnation: the record held by
        // its previous incarnation must not block or satisfy this address.
        tx.execute(
            "UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',2) WHERE agent_id=?1",
            [main],
        )?;
        tx.execute(
            "INSERT INTO dispatch_memory_legacy_dispatches(agent_id,identity_incarnation,turn_id,source_message_id,turn_index) VALUES(?1,1,?2,?3,1)",
            params![main, &f.start.key.actual_dispatch_turn_id, f.source.id],
        )?;
        tx.execute("UPDATE agent_identities SET status='archived',payload_json=json_set(payload_json,'$.status','archived') WHERE agent_id='archived'", [])?;
        tx.execute("UPDATE turn_records SET created_at='2999-01-01T00:00:00.000Z' WHERE agent_id='post-v99'", [])?;
        tx.execute("UPDATE agent_states SET payload_json=json_set(payload_json,'$.current_execution_binding.source_message_id','message:never-appended') WHERE agent_id='missing-source'", [])?;
        tx.execute("UPDATE agent_states SET payload_json='{' WHERE agent_id='corrupt-state'", [])?;
        tx.execute("UPDATE agent_identities SET payload_json='not json' WHERE agent_id='corrupt-identity'", [])?;
        tx.execute("UPDATE turn_records SET payload_json='not json' WHERE agent_id='corrupt-turn'", [])?;
        Ok(())
    })
}

fn full_business_keys(connection: &Connection) -> Result<Vec<(String, i64, String, String, i64)>> {
    let mut statement = connection.prepare(
        "SELECT agent_id,identity_incarnation,turn_id,source_message_id,turn_index FROM dispatch_memory_legacy_dispatches ORDER BY agent_id,identity_incarnation,turn_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[test]
fn candidate_lookup_seals_the_same_business_keys_as_the_full_history_scan() -> Result<()> {
    let scanned = stopped_upgrade_fixture()?;
    mixed_history(&scanned)?;
    let scanned_connection = scanned.db.connection()?;
    // The mixed fixture seeds refusal records of its own; only what the scan
    // adds on top of them is the oracle.
    let baseline = full_business_keys(&scanned_connection)?;
    let tx = scanned_connection.unchecked_transaction()?;
    assert_eq!(full_history_scan(&tx)?, 2);
    tx.commit()?;
    let expected = full_business_keys(&scanned_connection)?;
    assert_eq!(expected.len(), baseline.len() + 2);
    let sealed_by_scan = expected
        .iter()
        .filter(|row| !baseline.contains(row))
        .map(|row| (row.0.as_str(), row.1))
        .collect::<Vec<_>>();
    assert_eq!(
        sealed_by_scan,
        vec![(scanned.scope.agent_id.as_str(), 2), ("eligible-clone", 1)]
    );

    let addressed = stopped_upgrade_fixture()?;
    mixed_history(&addressed)?;
    let mut addressed_connection = addressed.db.connection()?;
    backfill_legacy_dispatch_seals(&mut addressed_connection)?;
    assert_eq!(full_business_keys(&addressed_connection)?, expected);
    backfill_legacy_dispatch_seals(&mut addressed_connection)?;
    assert_eq!(
        full_business_keys(&addressed_connection)?,
        expected,
        "a second open adds nothing"
    );
    Ok(())
}

fn count_vm_steps(
    connection: &mut Connection,
    run: impl FnOnce(&mut Connection) -> Result<()>,
) -> Result<u64> {
    let steps = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&steps);
    connection.progress_handler(
        1,
        Some(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            false
        }),
    );
    let outcome = run(connection);
    connection.progress_handler(0, None::<fn() -> bool>);
    outcome?;
    Ok(steps.load(Ordering::Relaxed))
}

fn insert_unrelated_turns(
    tx: &Transaction<'_>,
    agent_id: &str,
    unrelated_turns: usize,
) -> Result<()> {
    let mut stmt = tx.prepare(
        r#"INSERT INTO turn_records
         SELECT 'turn:history:'||?1,1000+?1,agent_id,run_id,current_work_item_id,trigger_message_id,terminal_kind,created_at,completed_at,payload_json,owner_kind,owner_id,replay_source_turn_id,content_deleted_at,identity_incarnation,input_evidence_revision,input_evidence_birth_seq
         FROM turn_records WHERE agent_id=?2 LIMIT 1"#,
    )?;
    for index in 0..unrelated_turns {
        stmt.execute(params![index as i64, agent_id])?;
    }
    Ok(())
}

/// SQLite may satisfy the pre-#5319 statement's Turn join by key instead of
/// materializing it, so the old statement's cost is planner-dependent and is
/// not asserted. What must hold is the new contract itself: without a
/// supported dispatch address the lookup reads no Turn history at all.
#[test]
fn no_supported_candidate_reads_no_turn_history() -> Result<()> {
    fn addressed_lookup_steps(unrelated_turns: usize) -> Result<u64> {
        let f = stopped_upgrade_fixture()?;
        f.db.transaction(|tx| {
            tx.execute(
                "UPDATE agent_states SET payload_json=json_remove(payload_json,'$.current_execution_binding')",
                [],
            )?;
            insert_unrelated_turns(tx, &f.scope.agent_id, unrelated_turns)?;
            Ok(())
        })?;
        let mut connection = f.db.connection()?;
        count_vm_steps(&mut connection, |connection| {
            backfill_legacy_dispatch_seals(connection)
        })
    }
    let small = addressed_lookup_steps(50)?;
    let large = addressed_lookup_steps(3000)?;
    assert!(
        large <= small + 100,
        "the candidate lookup must not read unrelated history: {small} -> {large}"
    );
    Ok(())
}

#[test]
fn fixed_candidate_lookup_ignores_unrelated_turn_history() -> Result<()> {
    fn fixed_candidate_steps(unrelated_turns: usize, analyze: bool) -> Result<u64> {
        let f = stopped_upgrade_fixture()?;
        f.db.transaction(|tx| {
            insert_unrelated_turns(tx, &f.scope.agent_id, unrelated_turns)?;
            Ok(())
        })?;
        let mut connection = f.db.connection()?;
        if analyze {
            connection.execute_batch("ANALYZE;")?;
        }
        let steps = count_vm_steps(&mut connection, |connection| {
            backfill_legacy_dispatch_seals(connection)
        })?;
        assert_eq!(
            seal_rows(&connection)?,
            vec![(
                1,
                f.start.key.actual_dispatch_turn_id.clone(),
                f.source.id.clone(),
                1
            )],
            "fixed candidate must still be sealed when unrelated turn history grows"
        );
        Ok(steps)
    }
    for analyze in [false, true] {
        let small = fixed_candidate_steps(50, analyze)?;
        let large = fixed_candidate_steps(3000, analyze)?;
        assert!(
            large <= small + 100,
            "fixed-candidate lookup must not scale with unrelated turns (analyze={analyze}): {small} -> {large}"
        );
    }
    Ok(())
}

#[test]
fn failed_backfill_transaction_retries_after_reopen_without_a_marker() -> Result<()> {
    let f = stopped_upgrade_fixture()?;
    f.db.transaction(|tx| {
        tx.execute(
            "DELETE FROM runtime_metadata WHERE key = ?1",
            [LEGACY_DISPATCH_SEALS_BACKFILLED_KEY],
        )?;
        tx.execute_batch(
            "CREATE TRIGGER reject_seal BEFORE INSERT ON dispatch_memory_legacy_dispatches
             BEGIN SELECT RAISE(ABORT,'injected seal failure'); END;",
        )?;
        Ok(())
    })?;
    let Fixture {
        _directory: directory,
        db,
        ..
    } = f;
    let mut connection = db.connection()?;
    assert!(ensure_legacy_dispatch_seals_backfilled(&mut connection).is_err());
    let marker: Option<String> = connection
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [LEGACY_DISPATCH_SEALS_BACKFILLED_KEY],
            |row| row.get(0),
        )
        .optional()?;
    assert_eq!(marker, None);
    drop(connection);
    drop(db);

    // The fault is removed through a plain connection so the next open is the
    // retry, exactly as it would be for a real reopen without a marker.
    let raw = Connection::open(directory.path().join("runtime.sqlite"))?;
    raw.execute_batch("DROP TRIGGER reject_seal")?;
    drop(raw);
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )?;
    let connection = db.connection()?;
    assert_eq!(
        seal_rows(&connection)?.len(),
        1,
        "reopen retried the failed backfill without a marker"
    );
    let marker: String = connection.query_row(
        "SELECT value FROM runtime_metadata WHERE key = ?1",
        [LEGACY_DISPATCH_SEALS_BACKFILLED_KEY],
        |row| row.get(0),
    )?;
    assert_eq!(marker, "1");
    Ok(())
}
