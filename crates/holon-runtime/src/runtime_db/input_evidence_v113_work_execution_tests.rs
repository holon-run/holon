use super::*;
use crate::domain::execution_protocol::{WorkItemExecutionRecord, WorkItemExecutionState};

const LEGACY: &str =
    r#"{"source_revision":7,"state":{"state":"needs_repair","generation":3,"repair_id":"repair"}}"#;
const PAUSED: &str =
    r#"{"source_revision":7,"state":{"state":"paused","generation":3,"reason":"repair"}}"#;
const PROVEN: [&str; 4] = ["alias", "fixed", "overlay", "retired-marker"];
const UNPROVEN: [&str; 3] = ["retired-wrong-bytes", "wrong-bytes", "wrong-incarnation"];

/// Seed a committed writer proof on a historical schema, before canonical
/// rows carried ownership and revisions.
pub(super) fn insert_historical_writer_proof(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
    fingerprint: &Fingerprint,
    digest: &str,
    seed_id: Option<&str>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO input_evidence_current
         (agent_id,identity_incarnation,family,record_id,revision,content_digest,
          fingerprint_json,availability,qualification,seed_id)
         VALUES (?1,?2,?3,?4,1,?5,?6,'present','committed_writer',?7)",
        params![
            scope.agent_id,
            scope.identity_incarnation,
            key.family.as_str(),
            key.id,
            digest,
            serde_json::to_string(fingerprint)?,
            seed_id,
        ],
    )?;
    Ok(())
}

#[test]
fn v113_work_execution_keeps_scoped_proofs_and_the_pause_across_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("runtime.sqlite");
    let lock = directory.path().join("runtime.lock");
    let mut connection = Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 112) {
        apply_migration(&mut connection, migration)?;
    }
    let scope = scope();
    let tx = connection.transaction()?;
    upsert_agent_identity_tx(&tx, &identity())?;
    upsert_agent_state_tx(&tx, &AgentState::new("agent-a"))?;
    tx.execute_batch(
        "INSERT INTO execution_protocol_partitions VALUES('agent-a','2026-10-12');
         INSERT INTO episode_continuity_seeds(
           seed_id,agent_id,policy_version,boundary_id,identity_incarnation,
           source_kind,roots_json,candidate_payloads_json,import_required,captured_at
         ) VALUES ('seed-a','agent-a',1,'fixture',1,'upgrade_identity','{}','[]',0,'2026-10-12');",
    )?;
    tx.execute(
        "INSERT INTO runtime_metadata(key,value,created_at,updated_at)
         VALUES(?1,'fixture','2026-10-12','2026-10-12')
         ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
        [holon_storage::episode_continuity::UPGRADE_BOUNDARY_KEY],
    )?;
    // Identity upsert installs a Fresh binding; this fixture represents an upgraded identity.
    assert_eq!(
        tx.execute(
            "UPDATE agent_episode_continuity
             SET mode='legacy_adopted',seed_id='seed-a',bound_at='2026-10-12'
             WHERE agent_id='agent-a' AND identity_incarnation=1 AND policy_version=1
               AND mode='fresh_empty'",
            [],
        )?,
        1
    );
    let digest = bytes_digest(PAUSED.as_bytes());
    for id in PROVEN.into_iter().chain(UNPROVEN) {
        let key = Key::new(Family::WorkExecution, id);
        // v113 changes the marker, and v125 repairs it only for byte-proven rows.
        let (lifecycle, payload) = if id.starts_with("retired-") {
            ("needs_repair", LEGACY)
        } else {
            ("paused", PAUSED)
        };
        tx.execute(
            "INSERT INTO execution_protocol_work_items VALUES('agent-a',?1,7,3,?2,?3)",
            params![id, lifecycle, payload],
        )?;
        let mut before = fingerprint_on(&tx, "agent-a", &key)?.unwrap();
        assert_eq!(before.revision_marker, format!("7:3:{lifecycle}"));
        if matches!(
            id,
            "alias"
                | "retired-marker"
                | "retired-wrong-bytes"
                | "wrong-bytes"
                | "wrong-incarnation"
        ) {
            let writer = InputEvidenceScope {
                identity_incarnation: if id == "wrong-incarnation" { 2 } else { 1 },
                ..scope.clone()
            };
            let proof_digest = bytes_digest(if id.ends_with("wrong-bytes") {
                b"wrong bytes"
            } else {
                payload.as_bytes()
            });
            insert_historical_writer_proof(
                &tx,
                &writer,
                &key,
                &before,
                &proof_digest,
                Some("seed-a"),
            )?;
        } else {
            before.frozen_payload_digest = Some(digest.clone());
            let proof = serde_json::to_string(&before)?;
            tx.execute(
                "INSERT INTO input_evidence_eligibility(seed_id,capture_phase,family,record_id,fingerprint_json,mandatory) VALUES('seed-a','upgrade','work_execution',?1,?2,1)",
                params![id, proof],
            )?;
            if id == "overlay" {
                tx.execute(
                    "INSERT INTO input_evidence_seed_recovery_current
                     (seed_id,family,record_id,revision,fingerprint_json,origin_kind)
                     VALUES('seed-a','work_execution',?1,2,?2,'fixed_member')",
                    params![id, proof],
                )?;
                // The fixed phase still witnesses membership, but only the
                // recovery overlay can prove the row's fingerprint.
                tx.execute(
                    "UPDATE input_evidence_eligibility SET fingerprint_json='{}' WHERE record_id='overlay'",
                    [],
                )?;
            }
        }
    }
    tx.commit()?;
    // Let the released migrations repair the historical Work proofs. The
    // fixture's fixed members model a capture of that repaired v129 state;
    // the independently witnessed writer rows still exercise v113/v125.
    for migration in MIGRATIONS
        .iter()
        .filter(|m| (113..=129).contains(&m.version))
    {
        apply_migration(&mut connection, migration)?;
    }
    let manifest = {
        let mut statement = connection.prepare(
            "SELECT record_id,fingerprint_json FROM input_evidence_eligibility
             WHERE seed_id='seed-a' AND capture_phase='upgrade' ORDER BY record_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                Key::new(Family::WorkExecution, row.get::<_, String>(0)?),
                row.get::<_, String>(1)?,
                None::<String>,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let empty = bytes_digest(b"[]");
    let seal = bytes_digest(&serde_json::to_vec(&(manifest, &empty, &empty))?);
    connection.execute(
        "INSERT INTO input_evidence_captures VALUES('seed-a','upgrade',1,1,?1)",
        [seal],
    )?;
    drop(connection);

    let expected = WorkItemExecutionRecord {
        source_revision: 7,
        state: WorkItemExecutionState::Paused {
            generation: 3,
            reason: "repair".into(),
        },
    };
    // First open runs v130; second opens the already-migrated DB.
    for reopened in [false, true] {
        let db = RuntimeDb::open_and_migrate(&path, &lock)?;
        let records = db.transitions().observer_live_work_execution("agent-a")?;
        db.transaction(|tx| {
            let binding = binding_on(tx, &scope)?;
            for id in PROVEN {
                let key = Key::new(Family::WorkExecution, id);
                let fingerprint = fingerprint_on(tx, "agent-a", &key)?.unwrap();
                assert_eq!(fingerprint.revision_marker, "7:3:paused");
                assert_eq!(records[id], expected);
                validate_existing_input_evidence_inner_tx(tx, &scope, &key)?;
                let observed =
                    observe_input_qualification_tx(tx, &scope, &binding, &key, fingerprint)?;
                match observed.canonical.unwrap() {
                    CanonicalInputEvidence::WorkExecution {
                        work_item_id,
                        record,
                    } => {
                        assert_eq!(work_item_id, id);
                        assert_eq!(record, expected);
                    }
                    _ => panic!("expected WorkExecution"),
                }
                let expected_payload = if id == "retired-marker" {
                    LEGACY
                } else {
                    PAUSED
                };
                assert_eq!(observed.digest, bytes_digest(expected_payload.as_bytes()));
                assert_eq!(
                    payload_on(tx, "agent-a", &key)?.as_deref(),
                    Some(expected_payload)
                );
                assert_eq!(observed.revision, if id == "overlay" { 2 } else { 1 });
            }

            let other = InputEvidenceScope {
                identity_incarnation: 2,
                ..scope.clone()
            };
            for id in PROVEN.into_iter().chain(UNPROVEN) {
                let key = Key::new(Family::WorkExecution, id);
                assert_eq!(
                    canonical_input::revision_on(tx, &other, &key)?,
                    None,
                    "{id} in the wrong incarnation"
                );
                if UNPROVEN.contains(&id) {
                    assert_eq!(
                        canonical_input::revision_on(tx, &scope, &key)?,
                        None,
                        "{id} without proof in the bound incarnation"
                    );
                }
            }
            if reopened {
                let mut request = request(InputWindowSelector::RecentBriefs, 0);
                request.windows.clear();
                request
                    .mandatory_roots
                    .extend(PROVEN.map(|id| Key::new(Family::WorkExecution, id)));
                let input = current(prepare_input_evidence_snapshot_tx(tx, &scope, &request)?)
                    .resident
                    .capture()?;
                for key in request.mandatory_roots {
                    assert!(input.lookup(&key)?.is_some(), "missing {}", key.id);
                }
            }
            Ok(())
        })?;
    }
    let backups = std::fs::read_dir(directory.path())?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|file| file.extension().is_some_and(|ext| ext == "bak"))
        .collect::<Vec<_>>();
    assert_eq!(
        backups.len(),
        1,
        "same-version reopen must not create another backup"
    );
    let backup =
        Connection::open_with_flags(&backups[0], rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: String = backup.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    assert_eq!(integrity, "ok");
    let lifecycle: String = backup.query_row(
        "SELECT lifecycle_state FROM execution_protocol_work_items WHERE work_item_id='retired-marker'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(lifecycle, "paused", "v113 already repaired the lifecycle");
    let columns: i64 = backup.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('execution_protocol_work_items')
         WHERE name='identity_incarnation'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(columns, 0, "backup must predate canonical ownership");
    Ok(())
}
