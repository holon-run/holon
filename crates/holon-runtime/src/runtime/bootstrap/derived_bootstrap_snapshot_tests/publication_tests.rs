use super::*;
use crate::{
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        resident_input_evidence::InputEvidenceScope, resident_scheduling::SchedulingCaptureRequest,
        resident_task::TaskCaptureRequest, resident_work::WorkCaptureRequest,
    },
    runtime_db::{
        evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        repositories, scheduling_snapshot, task_recovery, work_snapshot,
    },
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState,
        AgentVisibility, TaskKind, TaskRecord, TaskStatus, TimerRecord, TimerStatus,
        WaitConditionRecord, WorkItemRecord, WorkItemState,
    },
};
use rusqlite::{params, Transaction};

const AGENT: &str = "derived";

// As in the domain loader tests, use fixed, migration-qualified canonical
// records. Don't grant authority by constructing aliases in the test.
fn fixture() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let temp = tempfile::tempdir()?;
    let mut conn = external_connection(&temp)?;
    ensure_migration_table(&conn)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 89) {
        apply_migration(&mut conn, migration)?;
    }
    let tx = conn.transaction()?;
    let identity = AgentIdentityRecord::new(
        AGENT,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    upsert_agent_identity_tx(&tx, &identity)?;
    upsert_agent_state_tx(&tx, &AgentState::new(AGENT))?;
    let at = chrono::Utc::now();
    let mut work = WorkItemRecord::new(AGENT, "objective", WorkItemState::Open);
    work.id = "work".into();
    tx.execute(
        "INSERT INTO work_items(work_item_id,agent_id,state,objective,revision,created_at,updated_at,payload_json)
         VALUES(?1,?2,'open',?3,?4,?5,?6,?7)",
        params![work.id, AGENT, work.objective, work.revision, work.created_at.to_rfc3339(),
            work.updated_at.to_rfc3339(), serde_json::to_string(&work)?],
    )?;
    let task = TaskRecord {
        id: "task".into(),
        agent_id: AGENT.into(),
        kind: TaskKind::ChildAgentTask,
        status: TaskStatus::Running,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: Some(work.id),
        summary: None,
        detail: Some(serde_json::json!({"child_agent_id":"child"})),
        recovery: None,
    };
    repositories::upsert_task_tx(&tx, &task)?;
    let wait: WaitConditionRecord = serde_json::from_value(serde_json::json!({
        "id":"wait", "agent_id":AGENT,"status":"active","kind":"task","waiting_for":"task",
        "wake_sources":[{"kind":"task_result","task_id":"task"}],"created_at":at,"updated_at":at
    }))?;
    let stamp = at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    tx.execute(
        "INSERT INTO wait_conditions(wait_condition_id,agent_id,status,kind,waiting_for,created_at,updated_at,payload_json)
         VALUES('wait',?1,'active','task','task',?2,?2,?3)",
        params![AGENT, stamp, serde_json::to_string(&wait)?],
    )?;
    repositories::upsert_timer_tx(
        &tx,
        &TimerRecord {
            id: "timer".into(),
            agent_id: AGENT.into(),
            created_at: at,
            duration_ms: 1000,
            interval_ms: Some(1000),
            repeat: true,
            status: TimerStatus::Active,
            content: holon_domain::TimerContent::from_legacy_summary(Some("timer".into())),
            next_fire_at: Some(at + chrono::Duration::seconds(1)),
            last_fired_at: Some(at),
            fire_count: 1,
            paused_remaining_ms: None,
            schedule_generation: 0,
            calendar: None,
        },
    )?;
    tx.commit()?;
    drop(conn);
    let db = open_derived_db(&temp)?;
    Ok((temp, db))
}

fn construct(tx: &Transaction<'_>) -> Result<serde_json::Value> {
    let scope = InputEvidenceScope {
        agent_id: AGENT.into(),
        identity_incarnation: 1,
    };
    let budget = InputEvidenceBudgetLedger::new(Default::default())?;
    let record_limit = 4096;
    let byte_limit = 4 * 1024 * 1024;
    let tasks = task_recovery::prepare_bootstrap_task_domains_tx(
        tx,
        &scope,
        &AgentState::new(AGENT),
        &TaskCaptureRequest::current(),
        &[],
        record_limit,
        byte_limit,
        &budget,
    )?;
    let mut capture = WorkCaptureRequest::current();
    capture
        .mandatory_roots
        .extend(tasks.work_roots.iter().map(|id| {
            use crate::runtime::resident_work::{WorkFamily, WorkKey};
            WorkKey::new(WorkFamily::Work, id)
        }));
    let work = work_snapshot::prepare_work_domain_snapshot_tx(
        tx,
        &scope,
        &work_snapshot::WorkDomainLoadRequest {
            capture,
            record_limit,
            byte_limit,
        },
    )?
    .require_current()?;
    let scheduling = scheduling_snapshot::prepare_scheduling_domain_snapshot_tx(
        tx,
        &scope,
        &scheduling_snapshot::SchedulingDomainLoadRequest {
            capture: SchedulingCaptureRequest::current(),
            record_limit,
            byte_limit,
        },
        &budget,
    )?
    .require_current()?;
    Ok(serde_json::json!([
        tasks.resident.coverage(),
        work.resident.coverage(),
        scheduling.resident.coverage()
    ]))
}

fn bootstrap(db: &RuntimeDb) -> Result<serde_json::Value> {
    load_derived_bootstrap_domains(db, AGENT, 1, derived_context(AGENT), construct)
}

#[test]
fn unchanged_publication_never_enters_writer() -> Result<()> {
    let (temp, db) = fixture()?;
    let conn = external_connection(&temp)?;
    let initial = bootstrap(&db)?;
    for id in ["task", "work", "wait", "timer"] {
        assert!(
            initial.to_string().contains(&format!("\"{id}\"")),
            "{initial}"
        );
    }
    let version = || conn.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0));
    let before = (version()?, write_admissions(&db));
    assert_eq!(bootstrap(&db)?, initial);
    assert_eq!((version()?, write_admissions(&db)), before);
    Ok(())
}

#[test]
fn exact_observers_edges_and_domain_publications_are_repaired() -> Result<()> {
    let (temp, db) = fixture()?;
    let conn = external_connection(&temp)?;
    let initial = bootstrap(&db)?;
    let index = || -> Result<(String, String)> {
        let read = |sql| conn.query_row(sql, [], |r| r.get::<_, String>(0));
        Ok((
            read("SELECT json_group_array(json_array(task_id,child_agent_id,task_revision,content_digest,projection_digest)) FROM task_status_child_observers")?,
            read("SELECT json_group_array(json_array(edge_kind,source_id,wait_id,availability,revision)) FROM work_domain_wait_edges")?,
        ))
    };
    let expected = index()?;
    assert!(expected.0.contains("child") && expected.1.contains("task"));
    for change in [
        "DELETE FROM task_status_child_observers",
        "UPDATE task_status_child_observers SET child_agent_id='other'",
        "UPDATE task_status_child_observers SET task_revision=task_revision+1",
        "UPDATE task_status_child_observers SET projection_digest=hex(zeroblob(32))",
        "UPDATE task_status_child_observers SET content_digest=hex(zeroblob(32))",
        "INSERT INTO task_status_child_observers SELECT agent_id,identity_incarnation,'zzz',child_agent_id,task_revision,content_digest,projection_digest FROM task_status_child_observers",
        "DELETE FROM work_domain_wait_edges",
        "UPDATE work_domain_wait_edges SET source_id='other'",
        "UPDATE work_domain_wait_edges SET revision=revision+1",
        "INSERT INTO work_domain_wait_edges SELECT agent_id,edge_kind,'zzz',wait_id,availability,revision FROM work_domain_wait_edges",
        "DELETE FROM work_domain_result_heads",
        "DELETE FROM task_domain_current",
        "DELETE FROM work_domain_current",
        "DELETE FROM scheduling_domain_current",
    ] {
        assert_eq!(conn.execute(change, [])?, 1, "{change}");
        let admissions = write_admissions(&db);
        assert_eq!(bootstrap(&db)?, initial, "{change}");
        assert_eq!(write_admissions(&db), admissions + 1, "{change}");
        assert_eq!(index()?, expected, "{change}");
        assert_eq!(bootstrap(&db)?, initial);
        assert_eq!(write_admissions(&db), admissions + 1);
    }
    Ok(())
}

#[test]
fn pruned_wait_refuses_and_rolls_back_earlier_task_repair() -> Result<()> {
    let (temp, db) = fixture()?;
    bootstrap(&db)?;
    let conn = external_connection(&temp)?;
    conn.execute_batch(
        "DELETE FROM task_status_child_observers;
         UPDATE work_domain_wait_edges SET availability='pruned';",
    )?;
    let err = bootstrap(&db).unwrap_err();
    assert!(format!("{err:#}").contains("pruned"), "{err:#}");
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM task_status_child_observers",
            [],
            |r| r.get::<_, u64>(0),
        )?,
        0
    );
    Ok(())
}

#[test]
fn same_queue_and_external_writer_can_commit_during_real_read() -> Result<()> {
    let (temp, db) = fixture()?;
    let expected = bootstrap(&db)?;
    let conn = external_connection(&temp)?;
    conn.execute_batch("CREATE TABLE probe(value INTEGER)")?;
    let admissions = write_admissions(&db);
    let projection = load_derived_bootstrap_domains(&db, AGENT, 1, derived_context(AGENT), |tx| {
        let projection = construct(tx)?;
        // Synchronize with both commits before releasing this pinned reader.
        db.transaction(|writer| {
            writer.execute("INSERT INTO probe VALUES(1)", [])?;
            Ok(())
        })?;
        conn.execute("INSERT INTO probe VALUES(2)", [])?;
        assert_eq!(
            tx.query_row("SELECT count(*) FROM probe", [], |r| r.get::<_, u64>(0))?,
            0
        );
        Ok(projection)
    })?;
    assert_eq!(write_admissions(&db), admissions + 1);
    assert_eq!(projection, expected);
    assert_eq!(
        conn.query_row("SELECT count(*) FROM probe", [], |r| r.get::<_, u64>(0))?,
        2
    );
    Ok(())
}

#[test]
fn losing_probe_rebuilds_with_new_delegation_and_terminal_member() -> Result<()> {
    use crate::{
        runtime::resident_task::{TaskFamily, TaskKey},
        runtime_db::task_snapshot,
        types::{WorkItemDelegationRecord, WorkItemDelegationState},
    };
    let (temp, db) = fixture()?;
    let initial = bootstrap(&db)?;
    let conn = external_connection(&temp)?;
    conn.execute("DELETE FROM work_domain_wait_edges", [])?;
    let winner = std::cell::RefCell::new(None);
    let actual = load_derived_bootstrap_domains(&db, AGENT, 1, derived_context(AGENT), |tx| {
        let total_changes = || tx.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0));
        let changes = total_changes()?;
        let result = construct(tx);
        if winner.borrow().is_some() {
            assert_eq!(total_changes()?, changes);
            return result;
        }
        assert!(result.is_err());
        let at = chrono::Utc::now();
        db.work_item_delegations()
            .upsert(&WorkItemDelegationRecord {
                delegation_id: "new-delegation".into(),
                parent_agent_id: "another-parent".into(),
                parent_work_item_id: "parent-work".into(),
                child_agent_id: "child".into(),
                child_work_item_id: "child-work".into(),
                state: WorkItemDelegationState::Open,
                result_summary: None,
                created_at: at,
                updated_at: at,
            })?;
        db.transaction(|tx| {
            let scope = InputEvidenceScope {
                agent_id: AGENT.into(),
                identity_incarnation: 1,
            };
            let task = TaskRecord {
                id: "new-terminal".into(),
                agent_id: AGENT.into(),
                kind: TaskKind::CommandTask,
                status: TaskStatus::Completed,
                created_at: at,
                updated_at: at,
                parent_message_id: None,
                work_item_id: None,
                summary: None,
                detail: None,
                recovery: None,
            };
            let keys = std::collections::BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
            let proof = task_snapshot::prepare_task_write_tx(tx, &scope, &keys)?;
            repositories::upsert_task_tx(tx, &task)?;
            task_snapshot::register_task_writes_tx(
                tx,
                &proof,
                &keys,
                &AgentState::new(AGENT),
                &task_snapshot::TaskDomainLoadRequest {
                    capture: TaskCaptureRequest::current(),
                    query: Default::default(),
                    recovery_at: None,
                    record_limit: 4096,
                    byte_limit: 4 * 1024 * 1024,
                },
            )?;
            Ok(())
        })?;
        winner.replace(Some(bootstrap(&db)?));
        result
    })?;
    assert_eq!(Some(&actual), winner.borrow().as_ref());
    assert_ne!(actual, initial);
    assert!(actual.to_string().contains("new-terminal"));
    assert!(actual.to_string().contains("new-delegation"));
    Ok(())
}
