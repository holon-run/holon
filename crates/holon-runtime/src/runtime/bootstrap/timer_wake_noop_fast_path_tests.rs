use super::*;
use crate::{
    host::RuntimeHost,
    provider::StubProvider,
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        mutation_owner::{MutationOwnerError, MutationReservation},
        resident_input_evidence::InputEvidenceScope,
        resident_scheduling::{SchedulingCaptureRequest, SchedulingFamily, SchedulingKey},
        resident_work::{WorkCaptureRequest, WorkFamily, WorkKey},
    },
    runtime_db::{
        input_evidence_snapshot::CanonicalInputEvidence,
        scheduling_snapshot::{
            prepare_scheduling_write_tx, register_scheduling_writes_tx, SchedulingDomainLoadRequest,
        },
        work_snapshot::{prepare_work_write_tx, register_work_writes_tx, WorkDomainLoadRequest},
    },
    types::{
        AgentCanonicalRecordSet, AgentIdentityRecord, AgentKind, AgentOwnership,
        AgentProfilePreset, AgentRegistryStatus, AgentVisibility, AuthorityClass, MessageBody,
        MessageEnvelope, MessageKind, MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus,
        TimerRecord, TimerStatus, TurnRecord, TurnTerminalKind, TurnTerminalSummary,
        WaitConditionKind, WaitConditionRecord, WaitConditionStatus, WakeSource,
    },
};
use std::collections::BTreeSet;

fn write_admissions(db: &RuntimeDb) -> u64 {
    db.reader_pool_writer_weak_for_tests()
        .upgrade()
        .expect("writer state alive")
        .write_channel_admissions_for_tests()
        .expect("write queue healthy")
}

fn build_for_test(
    host: &RuntimeHost,
    data_dir: PathBuf,
    workspace: PathBuf,
    agent_id: &str,
) -> Result<RuntimeHandle> {
    RuntimeHandle::new_internal(
        agent_id,
        data_dir,
        workspace,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        agent_id.into(),
        ContextConfig::default(),
        ContextConfig::default(),
        None,
        RuntimeModelCatalog::default(),
        Vec::new(),
        crate::tool::helpers::DEFAULT_TOOL_OUTPUT_TOKENS,
        crate::tool::helpers::MAX_TOOL_OUTPUT_TOKENS,
        crate::web::WebConfig::default(),
        None,
        Some(host.runtime_db().clone()),
        Some(host.bridge()),
        None,
        Arc::new(SystemClock),
    )
}

fn setup_host(home: &std::path::Path, agent_id: &str) -> RuntimeHost {
    std::fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = AppConfig::load_with_home(Some(home.to_path_buf())).unwrap();
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap();
    host.runtime_db()
        .agent_identities()
        .create_with_relations(
            &AgentIdentityRecord::new(
                agent_id,
                AgentKind::Default,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ),
            &AgentCanonicalRecordSet::default(),
        )
        .unwrap();
    host
}

fn scheduling_request() -> SchedulingDomainLoadRequest {
    SchedulingDomainLoadRequest {
        capture: SchedulingCaptureRequest::current(),
        record_limit: 4096,
        byte_limit: 16 * 1024 * 1024,
    }
}

fn work_request() -> WorkDomainLoadRequest {
    WorkDomainLoadRequest {
        capture: WorkCaptureRequest::current(),
        record_limit: 4096,
        byte_limit: 16 * 1024 * 1024,
    }
}

fn sample_timer(
    agent_id: &str,
    timer_id: &str,
    status: TimerStatus,
    now: chrono::DateTime<chrono::Utc>,
) -> TimerRecord {
    TimerRecord {
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
        id: timer_id.into(),
        agent_id: agent_id.into(),
        created_at: now,
        duration_ms: 60_000,
        interval_ms: Some(60_000),
        repeat: true,
        status,
        content: holon_domain::TimerContent::from_legacy_summary(Some(timer_id.into())),
        next_fire_at: Some(now + chrono::Duration::seconds(60)),
        last_fired_at: Some(now),
        fire_count: 1,
    }
}

fn publish_timer_in_scope(
    db: &RuntimeDb,
    scope: &InputEvidenceScope,
    budget: &InputEvidenceBudgetLedger,
    timer: &TimerRecord,
) -> Result<()> {
    let state = db
        .agent_states()
        .latest(&scope.agent_id)?
        .expect("agent state present");
    let req = scheduling_request();
    let keys = BTreeSet::from([SchedulingKey::new(SchedulingFamily::Timer, &timer.id)]);
    db.transaction(|tx| {
        let proof = prepare_scheduling_write_tx(tx, scope, &keys, &req, budget)?;
        crate::runtime_db::repositories::upsert_timer_tx(tx, timer)?;
        register_scheduling_writes_tx(tx, &proof, &keys, &state, &req)?;
        Ok(())
    })
}

fn insert_timer_message_with_queue(
    db: &RuntimeDb,
    scope: &InputEvidenceScope,
    timer_id: &str,
    message_id: &str,
    fire_count: u64,
    queue_status: QueueEntryStatus,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<MessageEnvelope> {
    let state = db
        .agent_states()
        .latest(&scope.agent_id)?
        .expect("agent state present");
    db.transaction(|tx| {
        let mut message = MessageEnvelope::new(
            &scope.agent_id,
            MessageKind::TimerTick,
            MessageOrigin::Timer {
                timer_id: timer_id.into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "timer tick".into(),
            },
        );
        message.id = message_id.into();
        message.created_at = now;
        message.metadata = Some(serde_json::json!({ "timer_fire_count": fire_count }));
        let (message, _) = crate::runtime_db::evidence::append_message_tx(tx, &message)?;
        crate::runtime_db::input_evidence_snapshot::register_committed_input_evidence_tx(
            tx,
            scope,
            &[CanonicalInputEvidence::Message(message.clone())],
        )?;
        let entry = QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: scope.agent_id.clone(),
            priority: message.priority.clone(),
            status: queue_status.clone(),
            created_at: message.created_at,
            updated_at: message.created_at,
        };
        crate::runtime_db::repositories::upsert_queue_entry_tx(tx, &entry)?;
        tx.execute(
            "UPDATE queue_entries SET identity_incarnation = ?2, current_read_revision = 1
             WHERE message_id = ?1",
            rusqlite::params![message.id, scope.identity_incarnation],
        )?;
        if matches!(
            queue_status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) {
            let mut next_state = state.clone();
            next_state.pending += 1;
            crate::runtime_db::evidence::upsert_agent_state_tx(tx, &next_state)?;
        }
        Ok(message)
    })
}

#[tokio::test]
async fn reserved_noop_fast_path_skips_writer_creates_no_empty_ticket_and_matches_scope_facts() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let agent_id = "noop-fast-path";
    let host = setup_host(home.path(), agent_id);
    let data_dir = home.path().join(agent_id);

    // First bootstrap initializes `scheduling_domain_current` and durable state.
    let runtime = build_for_test(
        &host,
        data_dir.clone(),
        workspace.path().to_path_buf(),
        agent_id,
    )
    .unwrap();
    let incarnation = runtime.inner.identity_incarnation;
    let scope = InputEvidenceScope {
        agent_id: agent_id.into(),
        identity_incarnation: incarnation,
    };
    drop(runtime);

    let db = host.runtime_db();
    let budget = InputEvidenceBudgetLedger::new(Default::default()).unwrap();
    let now = chrono::Utc::now();

    // Publish an active timer in `scheduling_domain_current` so the fast path also
    // verifies live timer frontier ownership and completeness without touching the writer.
    publish_timer_in_scope(
        db,
        &scope,
        &budget,
        &sample_timer(agent_id, "active-timer", TimerStatus::Active, now),
    )
    .unwrap();

    let imported = db.bootstrap_scope_facts(&scope).unwrap();
    let (_owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();

    let before = write_admissions(db);
    let reserved = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now,
            &imported,
            &mut reservation,
        )
        .unwrap();
    assert_eq!(
        write_admissions(db),
        before,
        "true no-op wake normalization must take zero single-writer turns"
    );
    assert!(
        reservation.recovery().unwrap().is_none(),
        "true no-op must not open or leave behind an empty reservation ticket"
    );
    drop(reservation);

    let direct = db
        .timers()
        .normalize_wakes_for_recovery_in_scope(&scope, &budget, now)
        .unwrap();
    assert_eq!(write_admissions(db), before + 1);
    assert_eq!(reserved.scope_facts, direct.scope_facts);
    assert_eq!(reserved.result, direct.result);
    assert_eq!(reserved.queue_entries, direct.queue_entries);
    assert_eq!(
        reserved.scheduling_ack.qualified_actual_keys,
        direct.scheduling_ack.qualified_actual_keys
    );
    assert_eq!(
        reserved.scheduling_ack.invalidation,
        direct.scheduling_ack.invalidation
    );
}

#[tokio::test]
async fn missing_or_mismatched_scheduling_current_and_scope_drift_enter_writer() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let agent_id = "current-init-and-drift";
    let host = setup_host(home.path(), agent_id);
    let data_dir = home.path().join(agent_id);
    let runtime =
        build_for_test(&host, data_dir, workspace.path().to_path_buf(), agent_id).unwrap();
    let scope = InputEvidenceScope {
        agent_id: agent_id.into(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    drop(runtime);

    let db = host.runtime_db();
    let budget = InputEvidenceBudgetLedger::new(Default::default()).unwrap();
    let now = chrono::Utc::now();

    // 1. Missing `scheduling_domain_current` row (first-time / uninitialized current row)
    //    must NOT take the read-only shortcut; it must enter the IMMEDIATE writer.
    let saved_current: (i64, String) = db
        .connection()
        .unwrap()
        .query_row(
            "SELECT revision, coverage_json FROM scheduling_domain_current WHERE agent_id = ?1",
            [&scope.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    db.connection()
        .unwrap()
        .execute(
            "DELETE FROM scheduling_domain_current WHERE agent_id = ?1",
            [&scope.agent_id],
        )
        .unwrap();
    let imported = db.bootstrap_scope_facts(&scope).unwrap();
    let (_owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();
    let before = write_admissions(db);
    let ack = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now,
            &imported,
            &mut reservation,
        )
        .unwrap();
    assert_eq!(
        write_admissions(db),
        before + 1,
        "missing scheduling_domain_current must fall back to the writer transaction"
    );
    assert!(reservation.recovery().unwrap().is_none());
    assert_eq!(ack.scope_facts, imported);
    drop(reservation);

    // 2. Corrupt/mismatched `scheduling_domain_current.revision` -> enters writer and fails cleanly.
    db.connection()
        .unwrap()
        .execute(
            "INSERT INTO scheduling_domain_current (agent_id, revision, coverage_json)
             VALUES (?1, ?2, ?3)",
            rusqlite::params![scope.agent_id, saved_current.0 + 99, saved_current.1],
        )
        .unwrap();
    let (_owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();
    let before = write_admissions(db);
    let err = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now,
            &imported,
            &mut reservation,
        )
        .err()
        .expect("mismatched scheduling_domain_current revision must be rejected");
    assert!(format!("{err:#}").contains("Scheduling coverage revision differs"));
    assert_eq!(
        write_admissions(db),
        before + 1,
        "revision mismatch must execute and fail through the authoritative writer transaction"
    );
    assert!(
        reservation.recovery().unwrap().is_none(),
        "DefinitelyNotCommitted failure must clear the reservation ticket"
    );
    drop(reservation);

    // 3. Restore valid `scheduling_domain_current`, then test `expected_facts` control_revision drift
    //    and open/mismatched reservation rejection.
    db.connection()
        .unwrap()
        .execute(
            "UPDATE scheduling_domain_current SET revision = ?2 WHERE agent_id = ?1",
            rusqlite::params![scope.agent_id, saved_current.0],
        )
        .unwrap();
    let mut stale_expected = imported.clone();
    stale_expected.control_revision = Some(stale_expected.control_revision.unwrap_or(1) + 1);
    let (_owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();
    let before = write_admissions(db);
    let drifted_ack = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now,
            &stale_expected,
            &mut reservation,
        )
        .unwrap();
    assert_eq!(
        write_admissions(db),
        before + 1,
        "drifted expected_facts must re-read inside the IMMEDIATE write transaction"
    );
    assert_eq!(drifted_ack.scope_facts, imported);
    assert!(reservation.recovery().unwrap().is_none());

    // Calling with wrong scope or pre-opened ticket must fail fast without touching the writer.
    let wrong_scope = InputEvidenceScope {
        agent_id: scope.agent_id.clone(),
        identity_incarnation: scope.identity_incarnation + 1,
    };
    let before = write_admissions(db);
    let wrong_err = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &wrong_scope,
            &budget,
            now,
            &imported,
            &mut reservation,
        )
        .err()
        .expect("wrong scope must fail reservation check");
    assert!(matches!(
        wrong_err.downcast_ref::<MutationOwnerError>(),
        Some(MutationOwnerError::TicketMismatch)
    ));
    assert_eq!(write_admissions(db), before);

    reservation.begin(crate::ids::audit_event_id()).unwrap();
    let active_ticket_err = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now,
            &imported,
            &mut reservation,
        )
        .err()
        .expect("pre-opened ticket must fail idle reservation check");
    assert!(matches!(
        active_ticket_err.downcast_ref::<MutationOwnerError>(),
        Some(MutationOwnerError::TicketMismatch)
    ));
    assert_eq!(write_admissions(db), before);
    MutationReservation::definitely_not_committed_all(std::slice::from_mut(&mut reservation))
        .unwrap();
}

#[tokio::test]
async fn wake_creation_terminal_source_and_cancelled_timer_wait_all_enter_writer() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let agent_id = "mutation-fallbacks";
    let host = setup_host(home.path(), agent_id);
    let data_dir = home.path().join(agent_id);

    let runtime = build_for_test(
        &host,
        data_dir.clone(),
        workspace.path().to_path_buf(),
        agent_id,
    )
    .unwrap();
    let scope = InputEvidenceScope {
        agent_id: agent_id.into(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    drop(runtime);

    let db = host.runtime_db();
    let budget = InputEvidenceBudgetLedger::new(Default::default()).unwrap();
    let now = chrono::Utc::now();

    publish_timer_in_scope(
        db,
        &scope,
        &budget,
        &sample_timer(agent_id, "wake-timer", TimerStatus::Active, now),
    )
    .unwrap();
    publish_timer_in_scope(
        db,
        &scope,
        &budget,
        &sample_timer(agent_id, "wait-timer", TimerStatus::Active, now),
    )
    .unwrap();

    // 1. Interrupted timer message needing wake creation -> enters writer and creates pending wake.
    insert_timer_message_with_queue(
        db,
        &scope,
        "wake-timer",
        "interrupted-tick",
        1,
        QueueEntryStatus::Interrupted,
        now,
    )
    .unwrap();
    let imported = db.bootstrap_scope_facts(&scope).unwrap();
    let (_owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();
    let before = write_admissions(db);
    let created_ack = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now,
            &imported,
            &mut reservation,
        )
        .unwrap();
    assert_eq!(write_admissions(db), before + 1);
    assert_eq!(created_ack.result.created_wakes, 1);
    assert!(db.timers().pending_wake("wake-timer").unwrap().is_some());
    assert!(reservation.recovery().unwrap().is_none());
    drop(reservation);

    // 2. Pending terminal source (queue entry aborted while wake still pending) -> enters writer and retires wake.
    let mut state_after_abort = db.agent_states().latest(agent_id).unwrap().unwrap();
    state_after_abort.pending = 0;
    db.transaction(|tx| {
        let entry = QueueEntryRecord {
            message_id: "interrupted-tick".into(),
            agent_id: scope.agent_id.clone(),
            priority: Priority::Next,
            status: QueueEntryStatus::Aborted,
            created_at: now,
            updated_at: now + chrono::Duration::seconds(1),
        };
        crate::runtime_db::repositories::upsert_queue_entry_tx(tx, &entry)?;
        tx.execute(
            "UPDATE queue_entries SET identity_incarnation = ?2, current_read_revision = 1
             WHERE message_id = ?1",
            rusqlite::params![entry.message_id, scope.identity_incarnation],
        )?;
        // `upsert_queue_entry_tx` retires pending wakes on terminal queue writes;
        // restore the historical pending orphan (and drop its side-effect retirement audit)
        // so bootstrap recovery must retire it from scratch.
        tx.execute(
            "DELETE FROM audit_events WHERE audit_event_id = 'audit:timer-wake-terminal-retired:interrupted-tick'",
            [],
        )?;
        tx.execute(
            "UPDATE timer_wakes SET status = 'pending', updated_at = created_at, cancelled_at = NULL
             WHERE timer_id = 'wake-timer' AND message_id = 'interrupted-tick'",
            [],
        )?;
        let mut turn = TurnRecord::new(&scope.agent_id, "terminal-turn", 1);
        turn.created_at = now;
        turn.input_message_ids.push("interrupted-tick".into());
        turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Aborted,
            reason: Some("aborted".into()),
            no_brief_reason: None,
            completed_at: now + chrono::Duration::seconds(1),
            duration_ms: 100,
        });
        crate::runtime_db::repositories::upsert_turn_record_tx(tx, &turn)?;
        crate::runtime_db::input_evidence_snapshot::register_committed_input_evidence_tx(
            tx,
            &scope,
            &[CanonicalInputEvidence::Turn(turn)],
        )?;
        crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state_after_abort)?;
        Ok(())
    })
    .unwrap();
    let imported = db.bootstrap_scope_facts(&scope).unwrap();
    let (_owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();
    let before = write_admissions(db);
    let terminal_ack = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now + chrono::Duration::seconds(2),
            &imported,
            &mut reservation,
        )
        .unwrap();
    assert_eq!(write_admissions(db), before + 1);
    assert_eq!(terminal_ack.result.invalidated_wakes, 1);
    assert!(db.timers().pending_wake("wake-timer").unwrap().is_none());
    assert!(reservation.recovery().unwrap().is_none());
    drop(reservation);

    // 3. Cancelled timer with an active wait condition -> enters writer and settles wait condition.
    publish_timer_in_scope(
        db,
        &scope,
        &budget,
        &sample_timer(agent_id, "wait-timer", TimerStatus::Cancelled, now),
    )
    .unwrap();
    let state_for_wait = db.agent_states().latest(agent_id).unwrap().unwrap();
    let w_req = work_request();
    let wait_keys = BTreeSet::from([WorkKey::new(WorkFamily::Wait, "wait-on-cancelled-timer")]);
    db.transaction(|tx| {
        let proof = prepare_work_write_tx(tx, &scope, &wait_keys)?;
        let wait = WaitConditionRecord {
            id: "wait-on-cancelled-timer".into(),
            agent_id: agent_id.into(),
            work_item_id: None,
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::Timer,
            source: None,
            subject_ref: Some("wait-timer".into()),
            waiting_for: "wait-timer".into(),
            wake_sources: vec![WakeSource::Timer {
                wake_at: now + chrono::Duration::seconds(60),
            }],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        };
        crate::runtime_db::repositories::upsert_wait_condition_tx(tx, &wait)?;
        register_work_writes_tx(
            tx,
            &proof,
            &wait_keys,
            &BTreeSet::new(),
            &state_for_wait,
            &w_req,
        )?;
        Ok(())
    })
    .unwrap();
    let imported = db.bootstrap_scope_facts(&scope).unwrap();
    let (_owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();
    let before = write_admissions(db);
    let wait_ack = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now + chrono::Duration::seconds(3),
            &imported,
            &mut reservation,
        )
        .unwrap();
    assert_eq!(write_admissions(db), before + 1);
    assert_eq!(wait_ack.result.settled_wait_conditions.len(), 1);
    assert!(reservation.recovery().unwrap().is_none());
    drop(reservation);

    // 4. Retired (`Deleting`) identity -> enters writer, fails with DefinitelyNotCommitted,
    //    and leaves reservation clean.
    let mut retiring_identity = db
        .agent_identities()
        .latest_for_mutation(agent_id)
        .unwrap()
        .unwrap();
    retiring_identity.status = AgentRegistryStatus::Deleting;
    retiring_identity.revision += 1;
    db.transaction(|tx| {
        crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &retiring_identity)
    })
    .unwrap();
    let (_owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();
    let before = write_admissions(db);
    let retired_err = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            now + chrono::Duration::seconds(4),
            &imported,
            &mut reservation,
        )
        .err()
        .expect("retired identity must fail normalization");
    assert_eq!(write_admissions(db), before + 1);
    assert_eq!(
        crate::runtime_db::persistence_certainty(&retired_err),
        Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
    );
    assert!(reservation.recovery().unwrap().is_none());
}

#[tokio::test]
async fn concurrent_mutation_waits_for_bootstrap_reservation_and_never_loses_wake() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let agent_id = "concurrent-wake-safety";
    let host = Arc::new(setup_host(home.path(), agent_id));
    let data_dir = home.path().join(agent_id);

    let runtime =
        build_for_test(&host, data_dir, workspace.path().to_path_buf(), agent_id).unwrap();
    let scope = InputEvidenceScope {
        agent_id: agent_id.into(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    drop(runtime);

    let db = host.runtime_db();
    let budget = InputEvidenceBudgetLedger::new(Default::default()).unwrap();
    let imported = db.bootstrap_scope_facts(&scope).unwrap();
    let (owner, mut bootstrap_reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();

    // Spawn a concurrent wake producer that follows the single-owner admission contract:
    // it attempts to reserve the same scope's `MutationOwner` while the no-op bootstrap probe runs.
    let (attempting_tx, attempting_rx) = tokio::sync::oneshot::channel::<()>();
    let wake_committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wake_committed_writer = Arc::clone(&wake_committed);
    let host_writer = Arc::clone(&host);
    let scope_writer = scope.clone();
    let producer = tokio::spawn(async move {
        let _ = attempting_tx.send(());
        let mut wake_reservation = owner.reserve().await.expect("reserve after bootstrap");
        wake_reservation
            .begin(crate::ids::audit_event_id())
            .expect("begin wake mutation");
        let message = MessageEnvelope::new(
            &scope_writer.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "concurrent wake arriving during bootstrap".into(),
            },
        );
        let appended = host_writer
            .runtime_db()
            .messages()
            .append_with_index_changes_in_scope(&scope_writer, &message, &[])
            .unwrap()
            .record;
        let mut state = host_writer
            .runtime_db()
            .agent_states()
            .latest(&scope_writer.agent_id)
            .unwrap()
            .unwrap();
        state.pending += 1;
        host_writer
            .runtime_db()
            .transaction(|tx| {
                let entry = QueueEntryRecord {
                    message_id: appended.id.clone(),
                    agent_id: scope_writer.agent_id.clone(),
                    priority: appended.priority.clone(),
                    status: QueueEntryStatus::Queued,
                    created_at: appended.created_at,
                    updated_at: appended.created_at,
                };
                crate::runtime_db::repositories::upsert_queue_entry_tx(tx, &entry)?;
                tx.execute(
                    "UPDATE queue_entries SET identity_incarnation = ?2, current_read_revision = 1
                     WHERE message_id = ?1",
                    rusqlite::params![appended.id, scope_writer.identity_incarnation],
                )?;
                crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)
            })
            .unwrap();
        let updated = host_writer
            .runtime_db()
            .bootstrap_scope_facts(&scope_writer)
            .unwrap();
        finish_bootstrap_metadata_phase(&mut wake_reservation, updated).unwrap();
        wake_committed_writer.store(true, std::sync::atomic::Ordering::SeqCst);
        appended.id
    });

    attempting_rx.await.unwrap();
    tokio::task::yield_now().await;
    assert!(
        !wake_committed.load(std::sync::atomic::Ordering::SeqCst),
        "concurrent wake producer must remain fenced behind bootstrap_reservation"
    );

    let before = write_admissions(db);
    let noop = db
        .timers()
        .normalize_wakes_for_recovery_in_scope_reserved(
            &scope,
            &budget,
            chrono::Utc::now(),
            &imported,
            &mut bootstrap_reservation,
        )
        .unwrap();
    assert_eq!(write_admissions(db), before);
    assert_eq!(noop.scope_facts.state.as_ref().unwrap().pending, 0);
    assert!(
        !wake_committed.load(std::sync::atomic::Ordering::SeqCst),
        "concurrent wake must still be fenced until bootstrap releases reservation"
    );

    drop(bootstrap_reservation);
    let queued_message_id = producer.await.unwrap();
    assert!(wake_committed.load(std::sync::atomic::Ordering::SeqCst));
    let pending_after = db.bootstrap_pending_metadata(&scope, &budget).unwrap();
    assert_eq!(pending_after.count, 1);
    assert_eq!(
        db.queue_entries()
            .latest(&queued_message_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued
    );
}
