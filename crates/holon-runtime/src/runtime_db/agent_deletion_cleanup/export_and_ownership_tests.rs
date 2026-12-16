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
