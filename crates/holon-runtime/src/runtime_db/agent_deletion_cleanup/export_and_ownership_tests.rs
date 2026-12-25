use std::{sync::mpsc, thread, time::Duration};

use anyhow::{Context, Result};
use chrono::Utc;

use super::*;
use crate::{
    runtime_db::{evidence::upsert_agent_identity_tx, index_outbox::RuntimeIndexChange},
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility, AuthorityClass,
        MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    },
};

fn fixture() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    for id in ["a", "b"] {
        let identity = AgentIdentityRecord::new(
            id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.transaction(|tx| upsert_agent_identity_tx(tx, &identity))?;
    }
    Ok((dir, db))
}

fn fence(db: &RuntimeDb) -> Result<()> {
    let revision = db.transaction(|tx| Ok(identity_tx(tx, "a")?.revision))?;
    db.agent_deletions().begin("a", revision, "test", false)?;
    Ok(())
}

fn insert_message(db: &RuntimeDb, agent: &str, id: &str) -> Result<()> {
    let mut message = MessageEnvelope::new(
        agent,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: format!("private content of {agent}"),
        },
    );
    message.id = id.into();
    db.messages()
        .upsert_with_index_changes(&message, &[RuntimeIndexChange::for_message(&message)])?;
    Ok(())
}

#[test]
fn export_private_history_reads_snapshot_without_blocking_on_writer_queue() -> Result<()> {
    let (_dir, db) = fixture()?;
    insert_message(&db, "a", "message-a")?;
    fence(&db)?;

    // Dropping `release_tx` on unwind unblocks `holder` automatically even if an
    // assertion panics while the writer transaction is open.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let db_writer = db.clone();
    let holder = thread::spawn(move || -> Result<()> {
        db_writer.transaction(|_tx| {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
    });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .context("holder did not enter RuntimeDbWriteQueue transaction")?;
    let archive = export_private_history(&db, "a", 1)?;
    assert_eq!(archive["agent_id"], "a");
    assert_eq!(archive["tables"]["messages"].as_array().unwrap().len(), 1);
    let _ = release_tx.send(());
    holder.join().expect("writer holder thread")?;
    Ok(())
}

#[test]
fn automatic_command_ownership_uses_receipt_scope_index_and_rejects_mismatches() -> Result<()> {
    let (_dir, db) = fixture()?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;

    db.with_read(|connection| {
        let sql = format!("EXPLAIN QUERY PLAN {AUTO_COMMAND_RECEIPT_SIDE_MISMATCH_SQL}");
        let mut stmt = connection.prepare(&sql)?;
        let details = stmt
            .query_map(["a"], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(
            details
                .iter()
                .any(|detail| detail.contains("idx_input_mutation_receipt_single_agent")),
            "receipt-side ownership check must use idx_input_mutation_receipt_single_agent: {details:?}"
        );
        assert!(
            !details.iter().any(|detail| {
                detail.contains("SCAN r") || detail.contains("SCAN input_mutation_receipts")
            }),
            "receipt-side ownership check must not full-scan input_mutation_receipts: {details:?}"
        );
        Ok(())
    })?;

    let scopes_a = r#"[{"agent_id":"a","identity_incarnation":1}]"#;
    let scopes_b = r#"[{"agent_id":"b","identity_incarnation":1}]"#;
    let scopes_ab =
        r#"[{"agent_id":"a","identity_incarnation":1},{"agent_id":"b","identity_incarnation":1}]"#;

    let set_raw_auto_and_receipt = |payload_json: &str,
                                    receipt_scopes: Option<&str>|
     -> Result<()> {
        db.transaction(|tx| {
                tx.execute("DELETE FROM dispatch_memory_auto_commands", [])?;
                tx.execute("DELETE FROM input_mutation_receipts", [])?;
                let digest_a = "a".repeat(64);
                let digest_b = "b".repeat(64);
                let digest_c = "c".repeat(64);
                let digest_d = "d".repeat(64);
                tx.execute(
                    "INSERT INTO dispatch_memory_auto_commands(
                       command_nonce, base_command_digest, final_command_digest, metadata_digest, payload_json
                     ) VALUES ('nonce-1', ?1, ?2, ?3, ?4)",
                    rusqlite::params![digest_a, digest_b, digest_c, payload_json],
                )?;
                if let Some(scopes) = receipt_scopes {
                    tx.execute(
                        "INSERT INTO input_mutation_receipts(
                           command_nonce, family, phase_version, command_digest, scope_digest,
                           scopes_json, prepared_at, prepared_json, outcome_json, committed_at, result_digest
                         ) VALUES (
                           'nonce-1', 'audit', 1, ?1, ?1,
                           ?2, '2026-12-16T00:00:00Z', '{}', '{}', '2026-12-16T00:00:00Z', ?1
                         )",
                        rusqlite::params![digest_d, scopes],
                    )?;
                }
                Ok(())
            })
    };

    let set_auto_and_receipt = |auto_base: &str,
                                auto_final: &str,
                                receipt_scopes: Option<&str>|
     -> Result<()> {
        let payload = serde_json::json!({
                "base": { "scopes": serde_json::from_str::<serde_json::Value>(auto_base)? },
                "final_descriptor": { "scopes": serde_json::from_str::<serde_json::Value>(auto_final)? },
            })
            .to_string();
        set_raw_auto_and_receipt(&payload, receipt_scopes)
    };

    for (case, base, final_desc, receipt) in [
        ("missing_receipt", scopes_a, scopes_a, None),
        ("base_mismatch", scopes_a, scopes_b, Some(scopes_b)),
        ("final_mismatch", scopes_a, scopes_b, Some(scopes_a)),
        (
            "receipt_single_mismatch",
            scopes_b,
            scopes_b,
            Some(scopes_a),
        ),
    ] {
        set_auto_and_receipt(base, final_desc, receipt)?;
        let err = format!("{:#}", export_private_history(&db, "a", 1).unwrap_err());
        assert!(
            err.contains("automatic command history has no matching original ownership source"),
            "case={case}: unexpected error {err}"
        );
    }

    // Incomplete or malformed payload/scope shapes also fail closed rather than
    // silently bypassing automatic-command ownership checks.
    for (case, payload_json, receipt) in [
        (
            "missing_final_scopes",
            r#"{"base":{"scopes":[{"agent_id":"a","identity_incarnation":1}]},"final_descriptor":{}}"#,
            Some(scopes_a),
        ),
        ("empty_payload_object", r#"{}"#, Some(scopes_a)),
        (
            "non_text_scope_member",
            r#"{"base":{"scopes":[{"agent_id":"b","identity_incarnation":1}]},"final_descriptor":{"scopes":[{"agent_id":"b","identity_incarnation":1}]}}"#,
            Some(r#"[{"agent_id":123},{"agent_id":"a","identity_incarnation":1}]"#),
        ),
    ] {
        set_raw_auto_and_receipt(payload_json, receipt)?;
        assert!(
            export_private_history(&db, "a", 1).is_err(),
            "case={case} must fail closed"
        );
    }

    // Multi-scope receipt mismatch is also caught by both the receipt-side
    // SQL predicate and export_private_history's shared-command fence.
    set_auto_and_receipt(scopes_b, scopes_b, Some(scopes_ab))?;
    db.transaction(|tx| {
        assert!(exists(tx, AUTO_COMMAND_RECEIPT_SIDE_MISMATCH_SQL, "a")?);
        Ok(())
    })?;
    assert!(export_private_history(&db, "a", 1).is_err());

    // Consistent single-agent pair passes export and purge.
    set_auto_and_receipt(scopes_a, scopes_a, Some(scopes_a))?;
    assert!(export_private_history(&db, "a", 1).is_ok());
    purge_private_history(&db, "a", 1, Utc::now())?;
    Ok(())
}

#[test]
fn batched_purge_prepares_every_table_and_drains_without_rowid_fts_and_resumed_batches(
) -> Result<()> {
    let (_dir, db) = fixture()?;
    for idx in 0..7 {
        insert_message(&db, "a", &format!("msg-a-{idx}"))?;
    }
    insert_message(&db, "b", "msg-b-keep")?;
    db.transaction(|tx| {
        for idx in 0..5 {
            tx.execute(
                "INSERT INTO current_read_prune_tombstones
                    (agent_id, family, record_id, prune_revision)
                 VALUES ('a', 'event', ?1, ?2)",
                rusqlite::params![format!("rec-{idx}"), idx + 1],
            )?;
            tx.execute(
                "INSERT INTO queue_injection_requests
                    (agent_id, message_id, turn_id, requested_at)
                 VALUES ('a', ?1, 'turn-a', '2026-12-25T00:00:00Z')",
                [format!("inject-a-{idx}")],
            )?;
        }
        tx.execute(
            "INSERT INTO queue_injection_requests
                (agent_id, message_id, turn_id, requested_at)
             VALUES ('b', 'inject-b-keep', 'turn-b', '2026-12-25T00:00:00Z')",
            [],
        )?;
        tx.execute_batch(
            "CREATE TABLE memory_documents (
                document_key TEXT PRIMARY KEY, agent_id TEXT NOT NULL, body TEXT NOT NULL);
             CREATE VIRTUAL TABLE memory_documents_fts USING fts5(document_key UNINDEXED, body);
             CREATE TABLE memory_documents_fts_rows(document_key TEXT PRIMARY KEY, fts_rowid INTEGER);",
        )?;
        for idx in 0..3 {
            let key = format!("doc-a-{idx}");
            tx.execute(
                "INSERT INTO memory_documents VALUES (?1, 'a', 'secret body')",
                [&key],
            )?;
            tx.execute(
                "INSERT INTO memory_documents_fts(document_key, body) VALUES (?1, 'secret body')",
                [&key],
            )?;
            tx.execute(
                "INSERT INTO memory_documents_fts_rows VALUES (?1, ?2)",
                rusqlite::params![key, idx + 1],
            )?;
        }
        tx.execute(
            "INSERT INTO memory_documents VALUES ('doc-b-keep', 'b', 'keep body')",
            [],
        )?;
        tx.execute(
            "INSERT INTO memory_documents_fts(document_key, body) VALUES ('doc-b-keep', 'keep body')",
            [],
        )?;
        Ok(())
    })?;

    // Every existing purge selection (normal, WITHOUT ROWID, and FTS5) must
    // prepare cleanly under batched_delete_sql.
    db.transaction(|tx| {
        let mut selections = Vec::new();
        for &(table, predicate) in PURGE_ONLY_TABLES {
            if table_exists(tx, table)? {
                selections.push((table, predicate.to_owned()));
            }
        }
        selections.extend(private_history_selections_tx(tx)?);
        for (table, predicate) in selections {
            let sql = batched_delete_sql(table, &predicate);
            tx.prepare(&sql)
                .with_context(|| format!("preparing batched delete SQL for {table}"))?;
        }
        Ok(())
    })?;

    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;

    // Run with batch_rows = 2 to force multiple committed transactions across
    // FTS5 children, WITHOUT ROWID tables, and normal private tables.
    purge_private_history_with_batch_rows(&db, "a", 1, Utc::now(), 2)?;

    db.with_read(|conn| {
        let raw_proof: String = conn.query_row(
            "SELECT value FROM runtime_metadata WHERE key = 'agent_deletion_cleanup:a'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            raw_proof,
            r#"{"incarnation":1,"settled":true,"purged":true}"#
        );
        let remaining_b: i64 = conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE agent_id = 'b'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(remaining_b, 1);
        let remaining_inject_a: i64 = conn.query_row(
            "SELECT COUNT(*) FROM queue_injection_requests WHERE agent_id = 'a'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(remaining_inject_a, 0);
        let remaining_inject_b: i64 = conn.query_row(
            "SELECT COUNT(*) FROM queue_injection_requests WHERE agent_id = 'b'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(remaining_inject_b, 1);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn batch_private_history_verification_shares_auto_command_scan_and_preserves_outcomes() -> Result<()>
{
    let (_dir, db) = fixture()?;
    let identity_c = AgentIdentityRecord::new(
        "c",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.transaction(|tx| upsert_agent_identity_tx(tx, &identity_c))?;

    for id in ["a", "b", "c"] {
        insert_message(&db, id, &format!("msg-{id}"))?;
        let rev = db.transaction(|tx| Ok(identity_tx(tx, id)?.revision))?;
        db.agent_deletions().begin(id, rev, "test", false)?;
        settle_execution(&db, id, 1, Utc::now())?;
        purge_private_history(&db, id, 1, Utc::now())?;
    }

    // Inject an orphan automatic-command row naming only `b`, and re-insert
    // private message residue only for `c`.
    db.transaction(|tx| {
        let dig = "a".repeat(64);
        let payload_b = serde_json::json!({
            "base": { "scopes": [{ "agent_id": "b", "identity_incarnation": 1 }] },
            "final_descriptor": { "scopes": [{ "agent_id": "b", "identity_incarnation": 1 }] }
        })
        .to_string();
        tx.execute(
            "INSERT INTO dispatch_memory_auto_commands(
               command_nonce, base_command_digest, final_command_digest, metadata_digest, payload_json
             ) VALUES ('orphan-b', ?1, ?1, ?1, ?2)",
            rusqlite::params![dig, payload_b],
        )?;
        Ok(())
    })?;
    insert_message(&db, "c", "residue-c")?;

    let ids = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let outcomes = verify_private_history_cleared_batch(&db, &ids)?;
    assert!(outcomes["a"].is_ok(), "clean agent a must pass");
    let err_b = format!("{:#}", outcomes["b"].as_ref().unwrap_err());
    assert!(
        err_b.contains("automatic command history has no matching original ownership source"),
        "mismatched agent b must fail closed: {err_b}"
    );
    let err_c = format!("{:#}", outcomes["c"].as_ref().unwrap_err());
    let single_err_c = format!(
        "{:#}",
        assert_private_history_cleared(&db, "c").unwrap_err()
    );
    assert!(
        err_c.contains("private history remains in ") && err_c == single_err_c,
        "residue agent c must match single-agent failure ({single_err_c}): {err_c}"
    );
    Ok(())
}
