use std::panic::{catch_unwind, AssertUnwindSafe};

use tempfile::tempdir;

use super::*;
use crate::{
    runtime_db::RuntimeDb,
    types::{BriefKind, TurnTerminalSummary, WaitConditionKind, WaitConditionStatus},
};

fn insert_repairable_candidate(db: &RuntimeDb, suffix: &str, turn_index: u64) -> Result<()> {
    let agent_id = "agent-a";
    let turn_id = format!("turn-{suffix}");
    let wait_id = format!("wait-{suffix}");
    let brief_id = format!("brief-{suffix}");
    let mut turn = TurnRecord::new(agent_id, &turn_id, turn_index);
    turn.waiting_condition_ids.push(wait_id.clone());
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 1,
    });
    let mut brief = BriefRecord::new(
        agent_id,
        BriefKind::Result,
        format!("result-{suffix}"),
        Some(format!("message-{suffix}")),
        None,
    );
    brief.id = brief_id;
    brief.turn_index = Some(turn_index);
    brief.finalizes_assistant_round_id = Some(format!("assistant-round-{suffix}"));
    turn.produced_brief_ids.push(brief.id.clone());
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, terminal_kind, created_at, completed_at,
                payload_json
             ) VALUES (?1, ?2, ?3, 'completed', ?4, ?5, ?6)",
            params![
                &turn.turn_id,
                turn.turn_index as i64,
                &turn.agent_id,
                turn.created_at.to_rfc3339(),
                turn.terminal
                    .as_ref()
                    .map(|terminal| terminal.completed_at.to_rfc3339()),
                serde_json::to_string(&turn)?,
            ],
        )?;
        tx.execute(
            "INSERT INTO briefs (
                evidence_id, agent_id, message_id, created_at, kind, preview, payload_json
             ) VALUES (?1, ?2, ?3, ?4, 'result', ?5, ?6)",
            params![
                &brief.id,
                &brief.agent_id,
                brief.related_message_id.as_deref(),
                brief.created_at.to_rfc3339(),
                &brief.text,
                serde_json::to_string(&brief)?,
            ],
        )?;
        Ok(())
    })?;
    db.wait_conditions().upsert(&WaitConditionRecord {
        id: wait_id,
        agent_id: agent_id.into(),
        work_item_id: Some(format!("work-{suffix}")),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::External,
        source: Some("WaitFor".into()),
        subject_ref: Some(format!("github:holon-run/holon#{suffix}")),
        waiting_for: "reviewer merge".into(),
        wake_sources: Vec::new(),
        continuation: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: Some(turn_id),
        trigger_message_id: None,
        triggered_at: None,
    })?;
    Ok(())
}

fn assert_qualified_brief_repair(deleting: bool, rollback: bool) -> Result<()> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
    };
    use crate::runtime_db::input_evidence_snapshot::{
        register_committed_input_evidence_tx, CanonicalInputEvidence as Fact,
        ExistingAdmissionInputProof,
    };
    let directory = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )?;
    insert_repairable_candidate(&db, "qualified", 1)?;
    let scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    db.transaction(|tx| {
        let identity = crate::types::AgentIdentityRecord::new(
            "agent-a",
            crate::types::AgentKind::Named,
            crate::types::AgentVisibility::Public,
            crate::types::AgentOwnership::SelfOwned,
            crate::types::AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &identity)?;
        let brief: crate::types::BriefRecord =
            serde_json::from_str(&tx.query_row::<String, _, _>(
                "SELECT payload_json FROM briefs WHERE evidence_id='brief-qualified'",
                [],
                |r| r.get(0),
            )?)?;
        let turn: TurnRecord = serde_json::from_str(&tx.query_row::<String, _, _>(
            "SELECT payload_json FROM turn_records WHERE turn_id='turn-qualified'",
            [],
            |r| r.get(0),
        )?)?;
        register_committed_input_evidence_tx(tx, &scope, &[Fact::Brief(brief), Fact::Turn(turn)])?;
        Ok(())
    })?;
    if deleting {
        db.transaction(|tx| {
            let mut identity: crate::types::AgentIdentityRecord =
                serde_json::from_str(&tx.query_row::<String, _, _>(
                    "SELECT payload_json FROM agent_identities WHERE agent_id='agent-a'",
                    [],
                    |r| r.get(0),
                )?)?;
            identity.status = crate::types::AgentRegistryStatus::Deleting;
            crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &identity)
        })?;
    }
    let read_original = || {
        db.transaction(|tx| {
        let brief: (String, Option<String>, Option<i64>) = tx.query_row(
            "SELECT payload_json,content_hash,created_event_seq FROM briefs WHERE evidence_id='brief-qualified'", [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        )?;
        let turn: (String, String) = tx.query_row(
            "SELECT payload_json,COALESCE((SELECT CAST(summary_revision AS TEXT)||':'||CAST(detail_revision AS TEXT)||':'||CAST(result_settled AS TEXT) FROM conversation_turn_revisions v WHERE v.agent_id=r.agent_id AND v.turn_id=r.turn_id),'legacy') FROM turn_records r WHERE turn_id='turn-qualified'", [],
            |r| Ok((r.get(0)?,r.get(1)?)),
        )?;
        let qualification: (u64, u64, u64, u64) = tx.query_row(
            "SELECT b.identity_incarnation,b.input_evidence_revision,
                    t.identity_incarnation,t.input_evidence_revision
             FROM briefs b JOIN turn_records t ON b.agent_id=t.agent_id
             WHERE b.evidence_id='brief-qualified' AND t.turn_id='turn-qualified'",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        )?;
        let events: i64 = tx.query_row("SELECT count(*) FROM audit_events WHERE agent_id='agent-a'", [], |r| r.get(0))?;
        Ok((brief,turn,qualification,events))
    })
    };
    let original = read_original()?;
    if rollback {
        db.transaction(|tx| {
            tx.execute_batch("CREATE TRIGGER fail_qualified_brief_repair BEFORE UPDATE OF input_evidence_revision ON briefs WHEN NEW.evidence_id='brief-qualified' BEGIN SELECT RAISE(ABORT,'fail after canonical Brief repair'); END")?;
            Ok(())
        })?;
    }
    let plan = directory.path().join("plan.sqlite");
    db.prepare_wait_final_brief_publication_repair(Some(&plan), false, None, 10, |_| {})?;
    let path = directory.path().join("runtime-maintenance.lock");
    let lease = crate::runtime_db::RuntimeDbLock::try_lock(&path)?;
    let authority = crate::runtime_db::OfflineInputMaintenance::for_database(&db, &lease, &path)?;
    let result = db.apply_wait_final_brief_publication_repair_plan_with_maintenance(
        &plan,
        10,
        None,
        |_| {},
        &authority,
    );
    if rollback {
        let error = result.unwrap_err();
        assert!(format!("{error:#}").contains("fail after canonical Brief repair"));
        assert_eq!(read_original()?, original);
        return Ok(());
    }
    assert_eq!(result?.repaired_briefs, 1);
    let (_, _, qualification, _) = read_original()?;
    let (brief_owner, brief_revision, turn_owner, turn_revision) = original.2;
    assert_eq!(
        qualification,
        (
            brief_owner,
            brief_revision + 1,
            turn_owner,
            turn_revision + 1
        )
    );
    db.transaction(|tx| {
        ExistingAdmissionInputProof::prepare_tx(
            tx,
            &scope,
            [
                Key::new(Family::Brief, "brief-qualified"),
                Key::new(Family::Turn, "turn-qualified"),
            ]
            .into_iter()
            .collect(),
            Default::default(),
        )?;
        let (payload, hash): (String, String) = tx.query_row(
            "SELECT payload_json,content_hash FROM briefs WHERE evidence_id='brief-qualified'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(hash, crate::runtime_db::evidence::content_hash(&payload));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn qualified_brief_repair_refreshes_linkage_hash_and_turn_revision_atomically() -> Result<()> {
    assert_qualified_brief_repair(false, false)
}

#[test]
fn deleting_brief_repair_refreshes_original_qualified_scope() -> Result<()> {
    assert_qualified_brief_repair(true, false)
}

#[test]
fn deleting_brief_repair_rolls_back_body_event_and_revisions_on_qualification_failure() -> Result<()>
{
    assert_qualified_brief_repair(true, true)
}

#[test]
fn repairs_wait_final_brief_publication_idempotently() -> Result<()> {
    let dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.sqlite.lock"),
    )?;
    let mut turn = TurnRecord::new("agent-a", "turn-a", 1);
    turn.current_work_item_id = Some("work-current".into());
    turn.waiting_condition_ids.push("wait-a".into());
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 1,
    });
    let mut brief = BriefRecord::new(
        "agent-a",
        BriefKind::Result,
        "result",
        Some("message-a".into()),
        None,
    );
    brief.id = "brief-a".into();
    brief.turn_index = Some(1);
    brief.finalizes_assistant_round_id = Some("assistant-round-a".into());
    turn.produced_brief_ids.push(brief.id.clone());
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, terminal_kind, created_at, completed_at,
                payload_json
             ) VALUES (?1, ?2, ?3, 'completed', ?4, ?5, ?6)",
            params![
                &turn.turn_id,
                turn.turn_index as i64,
                &turn.agent_id,
                turn.created_at.to_rfc3339(),
                turn.terminal
                    .as_ref()
                    .map(|terminal| terminal.completed_at.to_rfc3339()),
                serde_json::to_string(&turn)?,
            ],
        )?;
        tx.execute(
            "INSERT INTO briefs (
                evidence_id, agent_id, message_id, created_at, kind, preview, payload_json
             ) VALUES (?1, ?2, ?3, ?4, 'result', ?5, ?6)",
            params![
                &brief.id,
                &brief.agent_id,
                brief.related_message_id.as_deref(),
                brief.created_at.to_rfc3339(),
                &brief.text,
                serde_json::to_string(&brief)?,
            ],
        )?;
        tx.execute(
            "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, created_at, payload_json
             ) VALUES ('turn-corrupt', 2, 'agent-b', ?1, 'not-json')",
            [chrono::Utc::now().to_rfc3339()],
        )?;
        tx.execute(
            "INSERT INTO briefs (
                evidence_id, agent_id, created_at, kind, preview, payload_json
             ) VALUES ('brief-corrupt', 'agent-b', ?1, 'result', 'corrupt', 'not-json')",
            [chrono::Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })?;
    db.wait_conditions().upsert(&WaitConditionRecord {
        id: "wait-a".into(),
        agent_id: "agent-a".into(),
        work_item_id: Some("work-explicit".into()),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::External,
        source: Some("WaitFor".into()),
        subject_ref: Some("github:holon-run/holon#3034".into()),
        waiting_for: "reviewer merge".into(),
        wake_sources: Vec::new(),
        continuation: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: Some("turn-a".into()),
        trigger_message_id: None,
        triggered_at: None,
    })?;

    let plan_path = dir.path().join("repair-plan.sqlite");
    let interrupted = catch_unwind(AssertUnwindSafe(|| {
        let mut batches = 0;
        db.prepare_wait_final_brief_publication_repair(
            Some(&plan_path),
            false,
            Some("agent-a"),
            10,
            |_| {
                batches += 1;
                if batches == 1 {
                    panic!("simulated interruption after committed batch");
                }
            },
        )
    }));
    assert!(interrupted.is_err());
    let partial = Connection::open(&plan_path)?;
    assert_eq!(plan_metadata(&partial, "state")?.as_deref(), Some("briefs"));
    assert_eq!(
        partial.query_row("SELECT COUNT(*) FROM scan_briefs", [], |row| {
            row.get::<_, i64>(0)
        })?,
        1
    );
    assert_eq!(
        plan_metadata(&partial, "brief_processed")?.as_deref(),
        Some("1")
    );
    drop(partial);

    let resumed =
        db.prepare_wait_final_brief_publication_repair(Some(&plan_path), true, None, 10, |_| {})?;
    assert!(resumed.resumed);
    assert_eq!(resumed.agent_id.as_deref(), Some("agent-a"));
    assert_eq!(resumed.repairable_briefs, 1);
    assert_eq!(resumed.skipped_briefs, 0);
    let plan = Connection::open(&plan_path)?;
    for table in ["scan_briefs", "turn_refs", "event_refs", "inflight_turns"] {
        let columns = plan
            .prepare(&format!("PRAGMA table_info({table})"))?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(!columns.iter().any(|column| {
            column == "payload_json"
                || column.ends_with("_json")
                || column.contains("body")
                || column.contains("text")
        }));
    }
    drop(plan);
    db.preflight_wait_final_brief_publication_repair_plan(&plan_path)?;
    let applied =
        db.apply_wait_final_brief_publication_repair_plan(&plan_path, 10, None, |_| {})?;
    assert_eq!(applied.repaired_briefs, 1);
    let stored = db
        .evidence()
        .brief_by_id("agent-a", "brief-a")?
        .expect("repaired Brief");
    assert_eq!(stored.turn_id.as_deref(), Some("turn-a"));
    assert_eq!(stored.work_item_id.as_deref(), Some("work-explicit"));
    assert!(stored.created_event_seq.is_some());
    let conversation = db.conversation().summary_page("agent-a", 10, None, None)?;
    let repaired_turn = conversation
        .turns
        .iter()
        .find(|turn| turn.turn_id == "turn-a")
        .expect("repaired Turn in conversation");
    assert!(repaired_turn.brief_ids.contains(&"brief-a".to_string()));
    assert_eq!(
        repaired_turn.result,
        crate::domain::conversation::ResultState::Available
    );
    let events = db.audit_events().recent(Some("agent-a"), 10)?;
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "brief_created")
            .count(),
        1
    );

    let repeated = db.prepare_wait_final_brief_publication_repair(None, false, None, 10, |_| {})?;
    assert_eq!(repeated.repairable_briefs, 0);
    assert_eq!(repeated.repaired_briefs, 0);
    assert_eq!(
        db.audit_events()
            .recent(Some("agent-a"), 10)?
            .iter()
            .filter(|event| event.kind == "brief_created")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn skips_brief_without_referenced_wait_condition() -> Result<()> {
    let dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.sqlite.lock"),
    )?;
    let mut turn = TurnRecord::new("agent-a", "turn-orphan", 1);
    turn.waiting_condition_ids.push("wait-missing".into());
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 1,
    });
    let mut brief = BriefRecord::new("agent-a", BriefKind::Result, "orphan", None, None);
    brief.id = "brief-orphan".into();
    brief.finalizes_assistant_round_id = Some("assistant-round-a".into());
    turn.produced_brief_ids.push(brief.id.clone());
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, terminal_kind, created_at, completed_at,
                payload_json
             ) VALUES (?1, ?2, ?3, 'completed', ?4, ?5, ?6)",
            params![
                &turn.turn_id,
                turn.turn_index as i64,
                &turn.agent_id,
                turn.created_at.to_rfc3339(),
                turn.terminal
                    .as_ref()
                    .map(|terminal| terminal.completed_at.to_rfc3339()),
                serde_json::to_string(&turn)?,
            ],
        )?;
        tx.execute(
            "INSERT INTO briefs (
                evidence_id, agent_id, created_at, kind, preview, payload_json
             ) VALUES (?1, ?2, ?3, 'result', ?4, ?5)",
            params![
                &brief.id,
                &brief.agent_id,
                brief.created_at.to_rfc3339(),
                &brief.text,
                serde_json::to_string(&brief)?,
            ],
        )?;
        Ok(())
    })?;

    let report = db.prepare_wait_final_brief_publication_repair(None, false, None, 10, |_| {})?;
    assert_eq!(report.scanned_briefs, 1);
    assert_eq!(report.repairable_briefs, 0);
    assert_eq!(report.repaired_briefs, 0);
    assert_eq!(report.skipped_briefs, 1);
    assert_eq!(report.diagnostics[0].status, "skipped");
    assert!(report.diagnostics[0]
        .reason
        .contains("referenced WaitFor condition is missing"));
    assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    let stored = db
        .evidence()
        .brief_by_id("agent-a", "brief-orphan")?
        .expect("orphan Brief remains stored");
    assert!(stored.turn_id.is_none());
    assert!(stored.created_event_seq.is_none());
    Ok(())
}

#[test]
fn stale_candidate_rolls_back_the_entire_plan() -> Result<()> {
    let dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.sqlite.lock"),
    )?;
    insert_repairable_candidate(&db, "a", 1)?;
    insert_repairable_candidate(&db, "b", 2)?;
    let plan_path = dir.path().join("repair-plan.sqlite");
    let prepared =
        db.prepare_wait_final_brief_publication_repair(Some(&plan_path), false, None, 10, |_| {})?;
    assert_eq!(prepared.repairable_briefs, 2);

    db.connection()?.execute(
        "UPDATE wait_conditions
         SET payload_json = json_set(payload_json, '$.waiting_for', 'changed after prepare')
         WHERE wait_condition_id = 'wait-b'",
        [],
    )?;
    let error = db
        .apply_wait_final_brief_publication_repair_plan(&plan_path, 10, None, |_| {})
        .expect_err("stale candidate must reject the complete apply transaction");
    assert!(error.to_string().contains("changed after repair preflight"));

    for brief_id in ["brief-a", "brief-b"] {
        let stored = db
            .evidence()
            .brief_by_id("agent-a", brief_id)?
            .expect("candidate Brief remains stored");
        assert!(stored.turn_id.is_none());
        assert!(stored.created_event_seq.is_none());
    }
    assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    Ok(())
}

#[test]
fn turn_inserted_after_prepare_makes_plan_stale_without_writes() -> Result<()> {
    let dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.sqlite.lock"),
    )?;
    insert_repairable_candidate(&db, "a", 1)?;
    let plan_path = dir.path().join("repair-plan.sqlite");
    db.prepare_wait_final_brief_publication_repair(Some(&plan_path), false, None, 10, |_| {})?;
    let mut turn = TurnRecord::new("agent-a", "turn-second", 2);
    turn.produced_brief_ids.push("brief-a".into());
    db.connection()?.execute(
        "INSERT INTO turn_records(turn_id,turn_index,agent_id,created_at,payload_json)
         VALUES (?1,?2,?3,?4,?5)",
        params![
            turn.turn_id,
            turn.turn_index as i64,
            turn.agent_id,
            turn.created_at.to_rfc3339(),
            serde_json::to_string(&turn)?,
        ],
    )?;
    let error = db
        .apply_wait_final_brief_publication_repair_plan(&plan_path, 10, None, |_| {})
        .expect_err("new Turn reference must stale the plan");
    assert!(error.to_string().contains("newly references"));
    let brief = db
        .evidence()
        .brief_by_id("agent-a", "brief-a")?
        .expect("Brief remains");
    assert!(brief.turn_id.is_none());
    assert!(brief.created_event_seq.is_none());
    Ok(())
}

#[test]
fn non_stable_created_event_inserted_after_prepare_makes_plan_stale() -> Result<()> {
    let dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.sqlite.lock"),
    )?;
    insert_repairable_candidate(&db, "a", 1)?;
    let plan_path = dir.path().join("repair-plan.sqlite");
    db.prepare_wait_final_brief_publication_repair(Some(&plan_path), false, None, 10, |_| {})?;
    let brief = db
        .evidence()
        .brief_by_id("agent-a", "brief-a")?
        .expect("Brief exists");
    let mut event = brief_created_event_for(&brief)?;
    event.id = "non-stable-created-event".into();
    db.connection()?.execute(
        "INSERT INTO audit_events(audit_event_id,agent_id,kind,created_at,data_json)
         VALUES (?1,?2,?3,?4,?5)",
        params![
            event.id,
            brief.agent_id,
            event.kind,
            event.created_at.to_rfc3339(),
            serde_json::to_string(&event)?,
        ],
    )?;
    let error = db
        .apply_wait_final_brief_publication_repair_plan(&plan_path, 10, None, |_| {})
        .expect_err("new conflicting event must stale the plan");
    assert!(error.to_string().contains("newly conflicts"));
    let brief = db
        .evidence()
        .brief_by_id("agent-a", "brief-a")?
        .expect("Brief remains");
    assert!(brief.turn_id.is_none());
    assert!(brief.created_event_seq.is_none());
    Ok(())
}
