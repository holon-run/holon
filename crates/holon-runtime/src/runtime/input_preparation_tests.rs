use super::*;
use crate::{
    config::StateMemoryLimits,
    runtime::{
        mutation_owner::{MutationOwner, MutationOwnerError},
        resident_input_evidence::{InputEvidenceFamily as Family, InputEvidenceKey as Key},
    },
    runtime_db::{
        evidence::{append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx},
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
    },
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    },
};

struct Fixture {
    _dir: tempfile::TempDir,
    db: RuntimeDb,
    owner: MutationOwner,
    scope: InputEvidenceScope,
    budget: InputEvidenceBudgetLedger,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        let scope = InputEvidenceScope {
            agent_id: "preparation-agent".into(),
            identity_incarnation: 1,
        };
        let state = Arc::new(AgentState::new(&scope.agent_id));
        db.transaction(|tx| {
            upsert_agent_identity_tx(
                tx,
                &AgentIdentityRecord::new(
                    &scope.agent_id,
                    AgentKind::Named,
                    AgentVisibility::Public,
                    AgentOwnership::SelfOwned,
                    AgentProfilePreset::PublicNamed,
                    None,
                    None,
                ),
            )?;
            upsert_agent_state_tx(tx, &state)
        })?;
        let owner = MutationOwner::standalone(&scope.agent_id, scope.identity_incarnation);
        {
            let mut reservation = owner.reserve().await?;
            reservation.begin("initial-state".into())?;
            reservation.committed(state.clone(), None)?;
            reservation.publish(state)?;
        }
        Ok(Self {
            _dir: dir,
            db,
            owner,
            scope,
            budget: InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?,
        })
    }

    fn request(&self) -> InputEvidenceLoadRequest {
        InputEvidenceLoadRequest {
            query: None,
            selected_completion_brief_ids: Default::default(),
            interrupted_sources: Default::default(),
            windows: Vec::new(),
            mandatory_roots: Default::default(),
            record_limit: 512,
            byte_limit: 1024 * 1024,
        }
    }

    fn append(&self, qualify: bool) -> Result<MessageEnvelope> {
        self.db.transaction(|tx| {
            let message = MessageEnvelope::new(
                &self.scope.agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "exact requested dependency".into(),
                },
            );
            let (stored, inserted) = append_message_tx(tx, &message)?;
            assert!(inserted);
            if qualify {
                register_committed_input_evidence_tx(
                    tx,
                    &self.scope,
                    &[CanonicalInputEvidence::Message(stored.clone())],
                )?;
            }
            Ok(stored)
        })
    }

    fn prepare(
        &self,
        reservation: &MutationReservation,
        root: &AgentSnapshot,
        request: &InputEvidenceLoadRequest,
    ) -> Result<InputPreparation> {
        prepare_reserved_input_domains(
            &self.db,
            reservation,
            root,
            InputPreparationCause::ValidatedRecovery,
            request,
            12,
            &self.budget,
        )
    }

    fn publish(
        &self,
        reservation: &mut MutationReservation,
        prepared: PreparedInputDomains,
    ) -> Result<Arc<AgentSnapshot>> {
        reservation.begin("prepared-domain-install".into())?;
        // Publish every domain required by the preparation fast path.
        reservation.committed_prepared_with_scheduling_domains(
            prepared.state.clone(),
            Some(prepared.episodes),
            Some(prepared.inputs),
            None,
            None,
            Some(prepared.scheduling),
        )?;
        Ok(reservation.publish(prepared.state)?)
    }
}

#[tokio::test]
async fn preparation_request_sql_clone_rejects_before_sidecar_commit() -> Result<()> {
    use crate::diagnostics::resource_io::{admit_cloned_value, ResourceReadMaterial};
    let fixture = Fixture::new().await?;
    let reservation = fixture.owner.reserve().await?;
    let original = fixture.owner.capture()?.unwrap();
    let request = fixture.request();
    let measure = ResourceReadMaterial::new(&fixture.budget, &fixture.scope)?;
    {
        let _active = measure.enter();
        admit_cloned_value(&request)?;
        // The SQL selector stays live beside the subsequent request clone.
        admit_cloned_value(
            &crate::runtime::resident_scheduling::SchedulingCaptureRequest::current().required_keys,
        )?;
    }
    let (bytes, records) = measure.finish()?;
    drop(measure);
    let phase =
        ResourceReadMaterial::with_test_limits(&fixture.budget, &fixture.scope, bytes, records)?;
    {
        let _active = phase.enter();
        admit_cloned_value(&request)?;
        let error = match fixture.prepare(&reservation, &original, &request) {
            Err(error) => error,
            Ok(_) => anyhow::bail!("SQL preparation bypassed its request-copy gate"),
        };
        assert_eq!(
            crate::runtime_error::describe_runtime_error(&error).code,
            "context_resource_exhausted",
            "{error:#}"
        );
    }
    assert!(phase.finish().is_err());
    assert_eq!(fixture.owner.capture()?.unwrap().token, original.token);
    drop(phase);
    // Successful preparation also owns the loader's two key copies and
    // resident coverage. Keep the earlier SQL-copy and pending-key pressure.
    let ample = ResourceReadMaterial::new(&fixture.budget, &fixture.scope)?;
    {
        let _active = ample.enter();
        let InputPreparation::Prepared(prepared) = fixture
            .prepare(&reservation, &original, &request)
            .context("cold SQL request-copy preparation")?
        else {
            anyhow::bail!("unprepared root requires preparation")
        };
        let coverage = prepared.scheduling.coverage();
        assert!(coverage.active_timers.is_empty());
        assert!(coverage.pending_wakes.is_empty());
        assert!(coverage.active_triggers.is_empty());
        assert!(coverage.required_keys.is_empty());
        assert!(coverage.observations.is_empty());
        assert_eq!(coverage.history.len(), 3);
        assert!(coverage.history.values().all(|history| {
            history.keys.is_empty() && history.loaded_keys.is_empty() && history.is_exhaustive
        }));
    }
    let cold_total = ample.finish()?;
    drop(ample);
    // A warm reload repeats the same read-only load; it never repeats the
    // cold path's failed read plus writer re-prepare (#4707).
    let warm = ResourceReadMaterial::new(&fixture.budget, &fixture.scope)?;
    {
        let _active = warm.enter();
        assert!(matches!(
            fixture.prepare(&reservation, &original, &request)?,
            InputPreparation::Prepared(_)
        ));
    }
    let total = warm.finish()?;
    // Window hydration is read-only (#4707): the cold path no longer pays a
    // failed read plus a writer re-prepare, so a warm reload costs the same
    // read footprint, never more.
    assert!(total.0 <= cold_total.0 && total.1 <= cold_total.1);
    drop(warm);
    assert!(total.0 > bytes && total.1 > records);
    let exact =
        ResourceReadMaterial::with_test_limits(&fixture.budget, &fixture.scope, total.0, total.1)?;
    {
        let _active = exact.enter();
        assert!(matches!(
            fixture
                .prepare(&reservation, &original, &request)
                .context("warm exact SQL request-copy preparation")?,
            InputPreparation::Prepared(_)
        ));
    }
    assert_eq!(exact.finish()?, total);
    drop(exact);
    for (byte_limit, record_limit) in [(total.0 - 1, total.1), (total.0, total.1 - 1)] {
        let short = ResourceReadMaterial::with_test_limits(
            &fixture.budget,
            &fixture.scope,
            byte_limit,
            record_limit,
        )?;
        {
            let _active = short.enter();
            let error = fixture
                .prepare(&reservation, &original, &request)
                .err()
                .context("insufficient warm material must reject preparation")?;
            assert_eq!(
                crate::runtime_error::describe_runtime_error(&error).code,
                "context_resource_exhausted",
                "{error:#}"
            );
        }
        assert!(short.finish().is_err());
        assert_eq!(fixture.owner.capture()?.unwrap().token, original.token);
    }
    drop(reservation);
    // A Message alone is history, not a pending queue input. Seed a fresh
    // owner before its first preparation so qualification covers the queue.
    let fixture = Fixture::new().await?;
    let message = fixture.append(true)?;
    let mut reservation = fixture.owner.reserve().await?;
    let mut state = (*fixture.owner.capture()?.unwrap().state).clone();
    state.pending = 1;
    fixture.db.transaction(|tx| {
        upsert_agent_state_tx(tx, &state)?;
        crate::runtime_db::repositories::upsert_queue_entry_tx(
            tx,
            &crate::types::QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: fixture.scope.agent_id.clone(),
                priority: message.priority.clone(),
                status: crate::types::QueueEntryStatus::Queued,
                created_at: message.created_at,
                updated_at: message.created_at,
            },
        )
    })?;
    let state = Arc::new(state);
    reservation.begin("pending-input-fixture".into())?;
    reservation.committed(state.clone(), None)?;
    let original = reservation.publish(state)?;
    assert_eq!(original.state.pending, 1);
    let key_pressure =
        ResourceReadMaterial::with_test_limits(&fixture.budget, &fixture.scope, bytes, records)?;
    {
        let _active = key_pressure.enter();
        let error = match fixture.prepare(&reservation, &original, &request) {
            Err(error) => error,
            Ok(_) => anyhow::bail!("pending key bypassed its insertion gate"),
        };
        assert_eq!(
            crate::runtime_error::describe_runtime_error(&error).code,
            "context_resource_exhausted",
            "{error:#}"
        );
    }
    assert!(key_pressure.finish().is_err());
    assert_eq!(fixture.owner.capture()?.unwrap().token, original.token);
    drop(key_pressure);
    let full = ResourceReadMaterial::new(&fixture.budget, &fixture.scope)?;
    {
        let _active = full.enter();
        let InputPreparation::Prepared(prepared) = fixture
            .prepare(&reservation, &original, &request)
            .context("full pending-key SQL preparation")?
        else {
            anyhow::bail!("pending input requires preparation")
        };
        assert!(prepared
            .inputs
            .mandatory_roots()
            .contains(&Key::new(Family::Message, &message.id)));
    }
    assert!(full.finish()?.0 > bytes);
    Ok(())
}

#[tokio::test]
async fn input_none_prepares_exact_domains_without_publishing_or_business_ticket() -> Result<()> {
    let fixture = Fixture::new().await?;
    let reservation = fixture.owner.reserve().await?;
    let original = fixture.owner.capture()?.unwrap();
    let InputPreparation::Prepared(prepared) =
        fixture.prepare(&reservation, &original, &fixture.request())?
    else {
        panic!("unprepared root incorrectly treated as ready")
    };
    assert_eq!(prepared.original_token, original.token);
    assert_eq!(
        prepared.facts.state.as_deref(),
        Some(original.state.as_ref())
    );
    assert_eq!(
        prepared.facts.identity.as_ref().unwrap().incarnation,
        fixture.scope.identity_incarnation
    );
    assert!(prepared.facts.control_revision.is_some());
    assert_eq!(prepared.queue.len(), 0);
    assert!(prepared.inputs.belongs_to(&fixture.scope));
    assert!(reservation.recovery()?.is_none());
    assert!(Arc::ptr_eq(&original, &fixture.owner.capture()?.unwrap()));
    assert!(original.input_evidence.is_none());
    Ok(())
}

#[tokio::test]
async fn already_prepared_request_does_not_query_durable_inputs() -> Result<()> {
    let fixture = Fixture::new().await?;
    let mut reservation = fixture.owner.reserve().await?;
    let original = fixture.owner.capture()?.unwrap();
    let InputPreparation::Prepared(prepared) =
        fixture.prepare(&reservation, &original, &fixture.request())?
    else {
        panic!("expected preparation")
    };
    let published = fixture.publish(&mut reservation, prepared)?;
    // Test-only corruption behind the owner proves this fast path performs no
    // SQL acquisition; legitimate canonical writers must hold this reservation.
    fixture.db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_states SET payload_json='invalid' WHERE agent_id=?1",
            [&fixture.scope.agent_id],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        fixture.prepare(&reservation, &published, &fixture.request())?,
        InputPreparation::AlreadyPrepared
    ));
    Ok(())
}

#[tokio::test]
async fn unknown_business_ticket_is_not_reprepared_or_cleared() -> Result<()> {
    let fixture = Fixture::new().await?;
    let mut reservation = fixture.owner.reserve().await?;
    let original = fixture.owner.capture()?.unwrap();
    let key = reservation.begin("original-indeterminate-family".into())?;
    let error = fixture
        .prepare(&reservation, &original, &fixture.request())
        .err()
        .unwrap();
    assert!(matches!(error.downcast_ref::<MutationOwnerError>(),
        Some(MutationOwnerError::NeedsReconcile(actual)) if actual == &key));
    assert_eq!(reservation.recovery()?.unwrap().key, key);
    assert!(reservation.recovery()?.unwrap().committed_state.is_none());
    Ok(())
}

#[tokio::test]
async fn stale_publication_generation_cannot_prepare_even_with_equal_state() -> Result<()> {
    let fixture = Fixture::new().await?;
    let mut reservation = fixture.owner.reserve().await?;
    let old = fixture.owner.capture()?.unwrap();
    reservation.begin("same-state-new-generation".into())?;
    reservation.committed(old.state.clone(), None)?;
    let new = reservation.publish(old.state.clone())?;
    assert_ne!(old.token, new.token);
    assert!(fixture
        .prepare(&reservation, &old, &fixture.request())
        .is_err());
    assert!(Arc::ptr_eq(&new, &fixture.owner.capture()?.unwrap()));
    assert!(reservation.recovery()?.is_none());
    Ok(())
}

#[tokio::test]
async fn exact_dependency_prepares_current_scope_and_readonly_adoption_preserves_old_root(
) -> Result<()> {
    let fixture = Fixture::new().await?;
    let mut reservation = fixture.owner.reserve().await?;
    let old = fixture.owner.capture()?.unwrap();
    let InputPreparation::Prepared(prepared) =
        fixture.prepare(&reservation, &old, &fixture.request())?
    else {
        panic!("expected preparation")
    };
    let published = fixture.publish(&mut reservation, prepared)?;
    let qualified = fixture.append(true)?;
    let mut request = fixture.request();
    request
        .mandatory_roots
        .insert(Key::new(Family::Message, &qualified.id));
    let InputPreparation::Prepared(prepared) =
        fixture.prepare(&reservation, &published, &request)?
    else {
        panic!("missing exact dependency incorrectly treated as ready")
    };
    let captured = prepared.inputs.capture_for_request(&request)?;
    assert!(captured
        .lookup(&Key::new(Family::Message, &qualified.id))?
        .is_some());
    drop(captured);
    let unqualified = fixture.append(false)?;
    request
        .mandatory_roots
        .insert(Key::new(Family::Message, &unqualified.id));
    // Reads trust canonical rows (#4707): an unregistered exact dependency
    // loads read-only instead of failing with a qualification demand.
    let InputPreparation::Prepared(prepared) =
        fixture.prepare(&reservation, &published, &request)?
    else {
        panic!("unregistered exact dependency must load read-only");
    };
    let captured = prepared.inputs.capture_for_request(&request)?;
    assert!(captured
        .lookup(&Key::new(Family::Message, &unqualified.id))?
        .is_some());
    drop(captured);
    // The read must not mint the shadow alias or rebase the published root.
    assert!(Arc::ptr_eq(&published, &fixture.owner.capture()?.unwrap()));
    let count: i64 = fixture.db.connection()?.query_row(
        "SELECT COUNT(*) FROM input_evidence_current WHERE agent_id=?1 AND identity_incarnation=?2 AND record_id=?3",
        rusqlite::params![fixture.scope.agent_id, fixture.scope.identity_incarnation, unqualified.id], |r| r.get(0))?;
    assert_eq!(count, 0);
    assert!(reservation.recovery()?.is_none());
    Ok(())
}

#[tokio::test]
async fn changed_canonical_state_or_retired_identity_never_rebases_published_state() -> Result<()> {
    let fixture = Fixture::new().await?;
    let reservation = fixture.owner.reserve().await?;
    let old = fixture.owner.capture()?.unwrap();
    let mut changed = old.state.as_ref().clone();
    changed.turn_index += 1;
    fixture
        .db
        .transaction(|tx| upsert_agent_state_tx(tx, &changed))?;
    assert!(fixture
        .prepare(&reservation, &old, &fixture.request())
        .is_err());
    fixture.db.transaction(|tx| {
        let mut identity = AgentIdentityRecord::new(
            &fixture.scope.agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        identity.incarnation = 2;
        upsert_agent_identity_tx(tx, &identity)
    })?;
    let error = fixture
        .prepare(&reservation, &old, &fixture.request())
        .err()
        .unwrap();
    assert!(matches!(
        error
            .downcast_ref::<crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError>(
            ),
        Some(crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError::RetiredScope)
    ));
    assert!(Arc::ptr_eq(&old, &fixture.owner.capture()?.unwrap()));
    assert_eq!(old.token.identity_incarnation, 1);
    assert!(reservation.recovery()?.is_none());
    Ok(())
}

#[tokio::test]
async fn malformed_pending_provider_recovery_survives_restart_without_hydration_grant() -> Result<()>
{
    use crate::{
        runtime::{
            tests::support::{context_config, StubProvider},
            RuntimeHandle,
        },
        types::{AdmissionContext, MessageDeliverySurface},
    };
    let home = tempfile::tempdir()?;
    let create = || {
        RuntimeHandle::new(
            "malformed-pending-restart",
            home.path().to_path_buf(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "malformed-pending-restart".into(),
            context_config(),
        )
    };
    let runtime = create()?;
    let mut malformed = MessageEnvelope::new(
        "malformed-pending-restart",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "invalid directive must reach audited admission rejection".into(),
        },
    );
    malformed.delivery_surface = Some(MessageDeliverySurface::RuntimeSystem);
    malformed.admission_context = Some(AdmissionContext::RuntimeOwned);
    malformed.causation_id = Some("untrusted-source-message".into());
    malformed.source_refs.insert(
        "source_message_id".into(),
        "untrusted-source-message".into(),
    );
    malformed
        .source_refs
        .insert("source_turn_id".into(), "untrusted-source-turn".into());
    malformed.metadata = None;
    let queued = runtime.enqueue(malformed).await?;
    drop(runtime);
    let restarted = create()?;
    let mut mutation = restarted.begin_mutation().await?;
    mutation
        .prepare_owner_inputs(
            [Key::new(Family::Message, &queued.id)]
                .into_iter()
                .collect(),
            [queued.id.clone()].into_iter().collect(),
        )
        .await?;
    let inputs = mutation.capture_input_evidence()?;
    assert_eq!(mutation.state.pending, 1);
    assert!(mutation
        .queue
        .peek()
        .is_some_and(|message| message.id == queued.id));
    let record = inputs
        .lookup(&Key::new(Family::Message, &queued.id))?
        .expect("canonical malformed queued input missing");
    let crate::runtime::resident_input_evidence::PreparedInputEvidence::Message(stored) =
        &record.record
    else {
        panic!("expected canonical queued Message")
    };
    assert!(crate::runtime::provider_recovery::continuity_sources(stored).is_err());
    assert!(inputs
        .lookup(&Key::new(Family::Message, "untrusted-source-message"))
        .is_err());
    assert!(inputs
        .lookup(&Key::new(Family::Turn, "untrusted-source-turn"))
        .is_err());
    Ok(())
}

#[tokio::test]
async fn qualified_preparation_reads_while_the_writer_is_occupied() -> Result<()> {
    use std::{sync::mpsc, time::Duration};
    let fixture = Fixture::new().await?;
    let reservation = fixture.owner.reserve().await?;
    let original = fixture.owner.capture()?.unwrap();
    let mut request = fixture.request();
    request.query = Some(crate::runtime::resident_input_evidence::InputQueryRead {
        selection: Default::default(),
        ledger: fixture.budget.clone(),
    });
    // Populate qualification, but retain the original unpublished domain cut.
    let initial = fixture.prepare(&reservation, &original, &request)?;
    assert!(matches!(initial, InputPreparation::Prepared(_)));
    drop(initial);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    std::thread::scope(|threads| -> Result<()> {
        let db = fixture.db.clone();
        let writer = threads.spawn(move || {
            db.transaction(|_| {
                entered_tx.send(())?;
                release_rx.recv_timeout(Duration::from_secs(5))?;
                Ok(())
            })
        });
        entered_rx.recv_timeout(Duration::from_secs(5))?;
        let (read_tx, read_rx) = mpsc::channel();
        let fixture_ref = &fixture;
        let reservation_ref = &reservation;
        let original_ref = &original;
        let request_ref = &request;
        let reader = threads.spawn(move || {
            let result = fixture_ref.prepare(reservation_ref, original_ref, request_ref);
            read_tx.send(()).unwrap();
            result
        });
        let completed_before_writer = read_rx.recv_timeout(Duration::from_secs(3)).is_ok();
        release_tx.send(())?;
        writer.join().expect("writer panicked")?;
        let prepared = match reader.join().expect("reader panicked")? {
            InputPreparation::Prepared(prepared) => prepared,
            InputPreparation::AlreadyPrepared => {
                anyhow::bail!("original root has no prepared domains")
            }
        };
        assert!(
            completed_before_writer,
            "qualified reconstruction must not wait for writer admission"
        );
        assert_eq!(prepared.state.as_ref(), original.state.as_ref());
        assert_eq!(prepared.original_token, original.token);
        assert!(fixture.owner.capture()?.unwrap().input_evidence.is_none());
        Ok(())
    })?;
    Ok(())
}

#[tokio::test]
async fn expired_preparation_read_does_not_initialize_qualification() -> Result<()> {
    use std::time::Instant;
    let fixture = Fixture::new().await?;
    let reservation = fixture.owner.reserve().await?;
    let original = fixture.owner.capture()?.unwrap();
    let rows = || {
        fixture.db.read_for_preparation(|tx| {
            Ok(tx.query_row(
                "SELECT (SELECT COUNT(*) FROM scheduling_domain_current WHERE agent_id=?1),
                    (SELECT COUNT(*) FROM input_query_birth_cursors WHERE agent_id=?1)",
                [&fixture.scope.agent_id],
                |row| Ok((row.get::<_, usize>(0)?, row.get::<_, usize>(1)?)),
            )?)
        })
    };
    let before = rows()?;
    let scoped = fixture
        .db
        .with_read_scope(crate::runtime_db::RuntimeDbReadScope::new(Instant::now()));
    let error = prepare_reserved_input_domains(
        &scoped,
        &reservation,
        &original,
        InputPreparationCause::ValidatedRecovery,
        &fixture.request(),
        12,
        &fixture.budget,
    )
    .err()
    .context("expired read must propagate before initialization")?;
    assert!(error.is::<crate::runtime_db::RuntimeDbRetryableError>());
    assert_eq!(rows()?, before);
    assert_eq!(fixture.owner.capture()?.unwrap().token, original.token);
    Ok(())
}

#[tokio::test]
async fn input_birth_cursor_preparation_preserves_qualified_history() -> Result<()> {
    use crate::{
        runtime::resident_input_evidence::{InputQueryRead, InputWindowSelector},
        runtime_db::{
            evidence::append_transcript_entry_tx, input_evidence_snapshot::InputWindowRequest,
        },
        types::{TranscriptEntry, TranscriptEntryKind},
    };

    for history_len in [16, 256] {
        let fixture = Fixture::new().await?;
        let reservation = fixture.owner.reserve().await?;
        let original = fixture.owner.capture()?.unwrap();
        // Warm Scheduling first. Coverage and the missing query cursor are
        // both derived read-only (#4707); the history below must still load
        // without any writer-side baseline repair.
        drop(fixture.prepare(&reservation, &original, &fixture.request())?);
        fixture.db.transaction(|tx| {
            let mut history = Vec::new();
            for _ in 0..history_len {
                let entry = TranscriptEntry::new(
                    &fixture.scope.agent_id,
                    TranscriptEntryKind::AssistantRound,
                    Some(1),
                    None,
                    serde_json::json!({"blocks": [{"type":"text","text":"x".repeat(8192)}]}),
                );
                let (entry, inserted) = append_transcript_entry_tx(tx, &entry)?;
                assert!(inserted);
                history.push(CanonicalInputEvidence::Transcript(entry));
            }
            register_committed_input_evidence_tx(tx, &fixture.scope, &history)?;
            Ok(())
        })?;
        let cursor = || {
            fixture.db.read_for_preparation(|tx| {
                use rusqlite::OptionalExtension;
                Ok(tx.query_row(
                    "SELECT high_water FROM input_query_birth_cursors WHERE agent_id=?1 AND identity_incarnation=?2",
                    rusqlite::params![fixture.scope.agent_id, fixture.scope.identity_incarnation],
                    |row| row.get::<_, u64>(0),
                ).optional()?)
            })
        };
        assert_eq!(cursor()?, None);
        fixture.db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER reject_scheduling_rewrite
                 BEFORE UPDATE ON scheduling_domain_current
                 BEGIN SELECT RAISE(ABORT, 'birth cursor repair must leave Scheduling to the reader'); END;",
            )?;
            Ok(())
        })?;
        let mut request = fixture.request();
        request.query = Some(InputQueryRead {
            selection: Default::default(),
            ledger: fixture.budget.clone(),
        });
        let selector = InputWindowSelector::RecentTranscript;
        request.windows.push(InputWindowRequest {
            selector: selector.clone(),
            limit: history_len,
        });

        let trace = std::env::var_os("HOLON_TRACE_INPUT_PREPARATION_FIXTURE").map(|_| {
            tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .without_time()
                    .with_ansi(false)
                    .with_test_writer()
                    .with_env_filter(tracing_subscriber::EnvFilter::new(
                        "holon::runtime_db::connection=trace,holon::runtime::input_preparation=trace",
                    ))
                    .finish(),
            )
        });
        let load = || -> Result<Vec<Key>> {
            let InputPreparation::Prepared(prepared) =
                fixture.prepare(&reservation, &original, &request)?
            else {
                anyhow::bail!("the prepared cut has not been published");
            };
            assert_eq!(prepared.original_token, original.token);
            assert_eq!(prepared.inputs.query_coverage()?.birth_cursor, 0);
            let capture = prepared.inputs.capture_for_request(&request)?;
            let records = capture.window(&selector, history_len)?;
            assert_eq!(records.len(), history_len);
            Ok(records
                .iter()
                .map(|record| record.locator.key.clone())
                .collect())
        };
        let cold = std::time::Instant::now();
        let first = load()?;
        let cold_elapsed = cold.elapsed();
        let warm = std::time::Instant::now();
        assert_eq!(load()?, first);
        if trace.is_some() {
            eprintln!(
                "input preparation fixture history={history_len} cold_us={} warm_us={}",
                cold_elapsed.as_micros(),
                warm.elapsed().as_micros()
            );
        }
        // The reader derives the birth cursor from the member ledger (#4707);
        // a pure preparation read never stamps the baseline cursor row.
        assert_eq!(cursor()?, None);
        fixture.db.transaction(|tx| {
            tx.execute_batch("DROP TRIGGER reject_scheduling_rewrite;")?;
            tx.execute(
                "DELETE FROM scheduling_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",
                rusqlite::params![fixture.scope.agent_id, fixture.scope.identity_incarnation],
            )?;
            Ok(())
        })?;
        let scheduling = std::time::Instant::now();
        assert_eq!(load()?, first);
        if trace.is_some() {
            eprintln!(
                "Scheduling qualification fixture history={history_len} total_us={}",
                scheduling.elapsed().as_micros()
            );
            fixture.db.transaction(|tx| {
                tx.execute(
                    "DELETE FROM scheduling_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",
                    rusqlite::params![fixture.scope.agent_id, fixture.scope.identity_incarnation],
                )?;
                Ok(())
            })?;
            // Exercise the original full-loader writer on the same fixture.
            fixture.db.transaction_with_context(
                crate::runtime_db::write_queue::RuntimeDbWriteContext::sync(
                    "runtime_db.input_preparation_fixture",
                    "full_qualification",
                ),
                |tx| {
                    crate::runtime_db::input_preparation::prepare_input_with_scheduling_tx(
                        tx,
                        &fixture.scope,
                        &original.state,
                        &request,
                        12,
                        &fixture.budget,
                        &crate::runtime::resident_scheduling::SchedulingCaptureRequest::current(),
                    )?;
                    Ok(())
                },
            )?;
        }
        assert!(Arc::ptr_eq(&original, &fixture.owner.capture()?.unwrap()));
        assert!(reservation.recovery()?.is_none());
    }
    Ok(())
}
