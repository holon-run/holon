#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_deletion_purges_only_owned_current_run_abort_intents() -> Result<()> {
    use crate::runtime_db::current_run_abort::CurrentRunAbortIntent;
    use rusqlite::params;

    let (_home, host) = test_host();
    let agent_id = "delete-after-abort";
    let agent = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent)?;
    let db = host.runtime_db();
    db.agent_identities().upsert(&agent)?;

    let other_agent_id = host.config().default_agent_id.clone();
    let other_incarnation = host.active_agent_identity(&other_agent_id)?.incarnation;
    db.transaction(|tx| {
        for (owner, incarnation) in [
            (agent_id, agent.incarnation),
            (other_agent_id.as_str(), other_incarnation),
        ] {
            let intent = CurrentRunAbortIntent {
                agent_id: owner.into(),
                identity_incarnation: incarnation,
                owner_epoch: 1,
                run_id: "run-aborted".into(),
                runtime_lease_id: "abort-lease".into(),
                activation_id: None,
                source_message_id: "abort-input".into(),
                turn_id: Some("abort-turn".into()),
                stop_after_abort: true,
                requested_at: Utc::now(),
            };
            tx.execute(
                "INSERT INTO current_run_abort_intents
                 (agent_id, identity_incarnation, run_id, source_message_id, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    intent.agent_id,
                    intent.identity_incarnation,
                    intent.run_id,
                    intent.source_message_id,
                    serde_json::to_string(&intent)?,
                ],
            )?;
        }
        Ok(())
    })?;

    let (_, job, created) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await?;
    assert!(created);
    host.execute_deletion_job(job).await?;
    let completed = db
        .agent_deletions()
        .latest_for_agent(agent_id)?
        .expect("deletion job");
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(db, agent_id)?;
    db.transaction(|tx| {
        let count = |owner: &str| {
            tx.query_row(
                "SELECT COUNT(*) FROM current_run_abort_intents WHERE agent_id = ?1",
                [owner],
                |row| row.get::<_, i64>(0),
            )
        };
        assert_eq!(count(agent_id)?, 0);
        assert_eq!(count(&other_agent_id)?, 1);
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_deletion_purges_only_owned_acp_model_requests() -> Result<()> {
    use rusqlite::params;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let other = host.active_agent_identity(&host.config().default_agent_id)?;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO acp_model_requests
                (agent_id, incarnation, revision, model_id, thinking_revision, thinking_level)
             VALUES (?1, ?2, 1, 'other-model', 1, 'high')",
            params![other.agent_id, other.incarnation],
        )?;
        Ok(())
    })?;

    // The table holds at most one request per agent.
    for (agent_id, request) in [
        ("delete-model-unset", Some((None, None))),
        ("delete-model-set", Some((Some("selected-model"), None))),
        ("delete-thinking-only", Some((None, Some("xhigh")))),
        (
            "delete-model-and-thinking",
            Some((Some("selected-model"), Some("high"))),
        ),
        ("delete-no-model-request", None),
    ] {
        let agent = AgentIdentityRecord::new(
            agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        host.append_agent_identity(&agent)?;
        db.agent_identities().upsert(&agent)?;
        if let Some((model_id, thinking_level)) = request {
            db.transaction(|tx| {
                tx.execute(
                    "INSERT INTO acp_model_requests
                        (agent_id, incarnation, revision, model_id, thinking_revision, thinking_level)
                     VALUES (?1, ?2, 1, ?3, 1, ?4)",
                    params![agent_id, agent.incarnation, model_id, thinking_level],
                )?;
                Ok(())
            })?;
        }

        let (_, job, created) = host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await?;
        assert!(created);
        host.execute_deletion_job(job).await?;
        let completed = db
            .agent_deletions()
            .latest_for_agent(agent_id)?
            .expect("deletion job");
        assert_eq!(completed.status, AgentDeletionStatus::Completed, "{agent_id}");
        crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(db, agent_id)?;

        db.transaction(|tx| {
            let mut stmt = tx.prepare(
                "SELECT agent_id, model_id, thinking_level FROM acp_model_requests",
            )?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(
                rows,
                [(
                    other.agent_id.clone(),
                    Some("other-model".into()),
                    Some("high".into()),
                )]
            );
            Ok(())
        })?;
    }
    Ok(())
}

async fn pause_deletion_before_private_purge(host: &RuntimeHost, mut job: AgentDeletionJob) {
    if job.archive_path.is_none() {
        // Give internal cleanup fixtures the same pre-purge observation barrier.
        job.archive_path = Some(
            host.config()
                .data_dir
                .join("archives")
                .join(format!("{}.tar.gz", job.deletion_id)),
        );
        host.runtime_db().agent_deletions().update(&job).unwrap();
    }
    fs::create_dir_all(job.archive_path.as_ref().unwrap()).unwrap();
    assert!(host
        .execute_deletion_job(job.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("phase Archive"));
    let paused = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&job.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(paused.phase, AgentDeletionPhase::Archive);
    assert_eq!(paused.status, AgentDeletionStatus::RetryableFailed);
}

async fn resume_deletion_after_archive_failure(host: &RuntimeHost, agent_id: &str) {
    let mut job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    fs::remove_dir(job.archive_path.as_ref().unwrap()).unwrap();
    job.next_attempt_at = Some(Utc::now());
    host.runtime_db().agent_deletions().update(&job).unwrap();
    host.execute_deletion_job(job).await.unwrap();
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        host.runtime_db(),
        agent_id,
    )
    .unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_retires_legacy_destructive_operations_without_executing_them() -> Result<()> {
    use crate::types::{ToolExecutionRecord, ToolExecutionStatus, TurnRecord};
    use holon_domain::{TurnTerminalKind, TurnTerminalSummary};
    use rusqlite::params;
    use serde_json::json;

    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let db_path = host.runtime_db().path().to_path_buf();
    let ledger_exists = |db: &rusqlite::Connection| -> rusqlite::Result<bool> {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'destructive_operations')",
            [],
            |row| row.get(0),
        )
    };
    assert!(!ledger_exists(&rusqlite::Connection::open(&db_path)?)?);
    let runtime = host.default_runtime().await?;
    let work = runtime
        .create_work_item("existing work".into(), None, None, Vec::new())
        .await?;
    let agent_id = &work.agent_id;
    let incarnation = host.active_agent_identity(agent_id)?.incarnation;
    let storage = host.agent_storage(agent_id)?;
    let now = Utc::now();
    let legacy = [
        ("old-scheduled", "scheduled"),
        ("old-interrupted", "daemon_interrupted"),
        ("old-verified", "verified"),
    ];
    let finished = TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: now,
        duration_ms: 0,
    };
    let interrupted = TurnTerminalSummary {
        kind: TurnTerminalKind::Interrupted,
        reason: Some("startup_recovery/destructive_operation_verify_only".into()),
        ..finished.clone()
    };
    for (index, (id, phase)) in legacy.iter().enumerate() {
        let mut turn = TurnRecord::new(agent_id, *id, index as u64 + 1);
        turn.current_work_item_id = Some(work.id.clone());
        turn.terminal = match *phase {
            "daemon_interrupted" => Some(interrupted.clone()),
            "verified" => Some(finished.clone()),
            _ => None,
        };
        storage.append_turn(&turn)?;
    }

    let marker_dir = tempfile::tempdir()?;
    let command_marker = marker_dir.path().join("operation-ran");
    let verify_marker = marker_dir.path().join("verification-ran");
    let command = format!("printf marker > '{}'", command_marker.display());
    let verification = format!("printf marker > '{}'", verify_marker.display());
    let receipt = ToolExecutionRecord {
        id: "old-tool-receipt".into(),
        agent_id: agent_id.clone(),
        work_item_id: Some(work.id.clone()),
        turn_index: 3,
        turn_id: Some("old-verified".into()),
        tool_name: "ScheduleDestructiveOperation".into(),
        created_at: now,
        completed_at: Some(now),
        duration_ms: 0,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: json!({"command": command}),
        output: json!({"phase": "scheduled"}),
        summary: "historical dispatch receipt".into(),
        call_binding: None,
        invocation_surface: None,
    };
    storage.append_tool_execution(&receipt)?;
    drop(runtime);
    drop(storage);
    host.shutdown().await?;
    drop(host);

    {
        let mut connection = rusqlite::Connection::open(&db_path)?;
        let db = connection.transaction()?;
        // Restore only the retired v120 schema pieces in the disposable fixture.
        let migration = holon_storage::migrations::MIGRATIONS
            .iter()
            .find(|migration| migration.name == "destructive_operation_fences")
            .unwrap();
        db.execute_batch(migration.sql)?;
        // Roll migration history back to just before the retire migration so
        // startup replays it, instead of leaving a hole when newer migrations
        // exist beyond it.
        let retire_version = holon_storage::migrations::MIGRATIONS
            .iter()
            .find(|migration| migration.name == "retire_destructive_operation_scheduler")
            .expect("retire migration is published")
            .version;
        db.execute_batch(
            "ALTER TABLE destructive_operations ADD COLUMN command_digest TEXT NOT NULL DEFAULT '';
             INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES ('destructive_operation_closed:old-closed', '1', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);",
        )?;
        // The current writer does not create the shadow evidence v121-era
        // Work would already have. Restore it before dropping v125 ownership.
        crate::runtime_db::work_snapshot::restore_legacy_work_alias_for_test(
            &db, agent_id, &work.id,
        )?;
        crate::runtime_db::migrations::rewind_to_v125_schema_for_test(&db)?;
        crate::runtime_db::migrations::rewind_canonical_work_schema_for_test(&db)?;
        db.execute(
            "DELETE FROM schema_migrations WHERE version >= ?1",
            [retire_version],
        )?;
        for (id, phase) in legacy {
            db.execute(
                "INSERT INTO destructive_operations
                 (operation_id, owner_turn_id, owner_work_item_id, phase, verification_target,
                  recovery_policy, created_at, updated_at, command_digest)
                 VALUES (?1,?1,?2,?3,?4,'verify_only',?5,?5,'fixture-digest')",
                params![id, work.id, phase, verification, now.to_rfc3339()],
            )?;
            assert_eq!(
                db.execute(
                    "UPDATE turn_records
                     SET payload_json = json_set(payload_json, '$.destructive_operation_id', ?1)
                     WHERE turn_id = ?1",
                    [id],
                )?,
                1,
            );
        }
        // v120's writers froze InputEvidence separately from the canonical
        // rows. Use this fixture's persisted bodies and Message assignments,
        // not post-v130 ownership. Freeze Turns with the fence still present
        // so v121 retirement and v123 fingerprint repair both run on them.
        let mut read = db.prepare(
            "WITH legacy(family, id, payload, hash, seq, turn_index, created_at,
                         owner_kind, owner_id, revision_marker, related_turn_id) AS (
                SELECT 'message', m.evidence_id, m.payload_json, m.content_hash,
                       m.message_seq, NULL, m.created_at, NULL, NULL, 'canonical_body',
                       a.turn_id
                FROM messages m LEFT JOIN conversation_input_assignments a
                  ON a.agent_id=m.agent_id AND a.message_id=m.evidence_id
                WHERE m.agent_id=?1
                UNION ALL
                SELECT 'turn', turn_id, payload_json, NULL, NULL, turn_index,
                       created_at, owner_kind, owner_id, 'canonical_body', NULL
                FROM turn_records WHERE agent_id=?1
                UNION ALL
                SELECT 'tool_execution', evidence_id, payload_json, content_hash,
                       NULL, NULL, created_at, NULL, NULL, 'canonical_body', NULL
                FROM tool_executions WHERE agent_id=?1 AND evidence_id=?3
                UNION ALL
                SELECT 'work_execution', work_item_id, payload_json, NULL,
                       NULL, NULL, '', NULL, NULL,
                       source_revision||':'||generation||':'||lifecycle_state, NULL
                FROM execution_protocol_work_items WHERE agent_id=?1 AND work_item_id=?2
             )
             SELECT family, id, payload, json_object(
                'content_hash', hash, 'sequence', seq, 'turn_index', turn_index,
                'created_at', created_at, 'owner_kind', owner_kind, 'owner_id', owner_id,
                'revision_marker', revision_marker, 'related_turn_id', related_turn_id,
                'payload_bytes', length(CAST(payload AS BLOB))
             ) FROM legacy",
        )?;
        let mut rows = read.query(params![agent_id, work.id, receipt.id])?;
        while let Some(row) = rows.next()? {
            let payload = row.get_ref(2)?.as_str()?;
            let hash = holon_storage::evidence::content_hash(payload);
            assert_eq!(
                db.execute(
                    "INSERT INTO input_evidence_current
                     (agent_id, identity_incarnation, family, record_id, revision,
                      content_digest, fingerprint_json, availability, qualification)
                     VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, 'present', 'committed_writer')",
                    params![
                        agent_id,
                        incarnation,
                        row.get_ref(0)?.as_str()?,
                        row.get_ref(1)?.as_str()?,
                        hash.strip_prefix("sha256:").unwrap(),
                        row.get_ref(3)?.as_str()?,
                    ],
                )?,
                1
            );
        }
        drop(rows);
        drop(read);
        db.commit()?;
    }

    for startup in 0..2 {
        let host =
            RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("done")))?;
        host.recover_orphaned_queue_claims_at_startup()
            .await
            .with_context(|| format!("orphan claim recovery on cold start {startup}"))?;
        assert!(!command_marker.exists());
        assert!(!verify_marker.exists());
        let db = host.runtime_db();
        db.transaction(|tx| {
            assert!(!ledger_exists(tx)?);
            assert_eq!(
                tx.query_row(
                    "SELECT COUNT(*) FROM runtime_metadata WHERE key GLOB 'destructive_operation_closed:*'",
                    [],
                    |row| row.get::<_, u64>(0),
                )?,
                0,
            );
            assert_eq!(
                tx.query_row(
                    "SELECT COUNT(*) FROM turn_records
                     WHERE json_type(payload_json,'$.destructive_operation_id') IS NOT NULL",
                    [],
                    |row| row.get::<_, u64>(0),
                )?,
                0,
            );
            Ok(())
        })?;
        for (id, phase) in legacy {
            let turn = db.turn_records().by_id(Some(agent_id), id)?.unwrap();
            assert_eq!(turn.current_work_item_id.as_deref(), Some(work.id.as_str()));
            let terminal = turn.terminal.unwrap();
            if phase == "scheduled" {
                assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
                assert_eq!(
                    terminal.reason.as_deref(),
                    Some("startup_recovery/external_side_effect_indeterminate"),
                );
            } else if phase == "daemon_interrupted" {
                assert_eq!(terminal, interrupted);
            } else {
                assert_eq!(terminal, finished);
            }
        }
        let preserved = db
            .evidence()
            .tool_execution_by_id(agent_id, &receipt.id)?
            .unwrap();
        assert_eq!(preserved.input, receipt.input);
        assert_eq!(preserved.output, receipt.output);
        assert_eq!(preserved.status, receipt.status);
        let runtime = host
            .default_runtime()
            .await
            .with_context(|| format!("default runtime on cold start {startup}"))?;
        let (_, picked) = runtime
            .pick_work_item(work.id.clone())
            .await
            .with_context(|| format!("pick existing WorkItem after cold start {startup}"))?;
        assert_eq!(picked.id, work.id);
        let continued = runtime
            .update_work_item_fields(
                work.id.clone(),
                Some(format!("authorized follow-up after startup {startup}")),
                None,
                None,
                None,
                None,
            )
            .await
            .with_context(|| format!("edit existing WorkItem after cold start {startup}"))?;
        assert_eq!(
            continued.objective,
            format!("authorized follow-up after startup {startup}")
        );
        host.shutdown().await?;
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_terminalizes_triggered_waits() {
    for legacy_index_proof in [false, true] {
        let fixture = provider_test_config(Some("dummy-token"));
        let host = RuntimeHost::new(fixture.config).unwrap();
        host.default_runtime().await.unwrap();
        let agent_id = "unconsumed-deletion";
        host.create_named_agent(agent_id, None).await.unwrap();
        let now = Utc::now();
        let turn = crate::types::TurnRecord::new(agent_id, "operation-turn", 1);
        host.agent_storage(agent_id)
            .unwrap()
            .append_turn(&turn)
            .unwrap();
        let mut wait = WaitConditionRecord {
            id: "triggered-before-deletion".into(),
            agent_id: agent_id.into(),
            work_item_id: None,
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::External,
            source: None,
            subject_ref: None,
            waiting_for: "outside event".into(),
            wake_sources: Vec::new(),
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: Some(turn.turn_id.clone()),
            trigger_message_id: None,
            triggered_at: None,
        };
        host.runtime_db().wait_conditions().upsert(&wait).unwrap();
        wait.status = WaitConditionStatus::Triggered;
        wait.trigger_message_id = Some("unconsumed-wake".into());
        wait.triggered_at = Some(now);
        host.runtime_db().wait_conditions().upsert(&wait).unwrap();
        let (_, mut job, _) = host
            .begin_public_agent_deletion(agent_id, false, "test")
            .await
            .unwrap();
        if legacy_index_proof {
            crate::runtime_db::agent_deletion_cleanup::settle_execution(
                host.runtime_db(),
                agent_id,
                1,
                Utc::now(),
            )
            .unwrap();
            // Model an old proof that omitted unresolved waits.
            host.runtime_db()
                .transaction(|tx| {
                    tx.execute(
                        "UPDATE wait_conditions SET status = 'triggered', cancelled_at = NULL,
                         payload_json = ?1 WHERE wait_condition_id = ?2",
                        rusqlite::params![serde_json::to_string(&wait)?, wait.id],
                    )?;
                    Ok(())
                })
                .unwrap();
            job.phase = AgentDeletionPhase::Index;
            host.runtime_db().agent_deletions().update(&job).unwrap();
        }
        pause_deletion_before_private_purge(&host, job).await;
        let cancelled = host
            .runtime_db()
            .wait_conditions()
            .latest_for_agent(agent_id)
            .unwrap()
            .into_iter()
            .find(|record| record.id == wait.id)
            .unwrap();
        assert_eq!(cancelled.status, WaitConditionStatus::Cancelled);
        assert!(cancelled.cancelled_at.is_some());
        assert_eq!(cancelled.trigger_message_id, wait.trigger_message_id);
        resume_deletion_after_archive_failure(&host, agent_id).await;
        host.create_public_named_agent_with_name(
            agent_id,
            None,
            None,
            None,
            None,
            AgentBootstrapExecution::Inline,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            host.agent_identity_record(agent_id)
                .unwrap()
                .unwrap()
                .incarnation,
            2
        );
        assert!(host
            .runtime_db()
            .wait_conditions()
            .latest_for_agent(agent_id)
            .unwrap()
            .is_empty());
        host.shutdown().await.unwrap();
    }
}

#[cfg(holon_lib_test_shard = "d")]
async fn wait_for_agent_deletion_idle(host: &RuntimeHost, agent_id: &str) {
    use rusqlite::OptionalExtension;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ready = host
                .runtime_db()
                .with_read(|conn| {
                    let open_turns: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM turn_records WHERE agent_id=?1 AND terminal_kind IS NULL",
                        [agent_id],
                        |r| r.get(0),
                    )?;
                    let open_attempts: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM execution_protocol_attempts WHERE agent_id=?1 AND lifecycle_state='open'",
                        [agent_id],
                        |r| r.get(0),
                    )?;
                    if open_turns > 0 || open_attempts > 0 {
                        return Ok(false);
                    }
                    let Some(raw) = conn
                        .query_row(
                            "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                            [agent_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                    else {
                        return Ok(true);
                    };
                    let state: AgentState = serde_json::from_str(&raw)?;
                    if state.current_run_id.is_some()
                        || state.status == AgentStatus::AwakeRunning
                    {
                        return Ok(false);
                    }
                    if state.current_turn_id.is_none()
                        && state.current_execution_binding.is_none()
                        && state.current_turn_work_item_id.is_none()
                    {
                        return Ok(true);
                    }
                    Ok(state.last_turn_terminal.as_ref().is_some_and(|terminal| {
                        Some(terminal.turn_id.as_str()) == state.current_turn_id.as_deref()
                            && terminal.turn_index == state.turn_index
                    }))
                })
                .unwrap();
            if ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("agent {agent_id} did not settle before deletion admission"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn recreated_agent_initializes_each_incarnation_without_old_bootstrap_replay() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host =
        RuntimeHost::new_with_provider(fixture.config, Arc::new(StubProvider::new("done")))
            .unwrap();
    let agent_id = "clean-slate-intro";
    host.default_runtime().await.unwrap();
    let mut previous: Option<AgentBootstrapRecord> = None;
    for incarnation in 1..=34 {
        host.create_public_named_agent_with_name(
            agent_id,
            None,
            None,
            None,
            None,
            AgentBootstrapExecution::Inline,
            true,
        )
        .await
        .unwrap();
        let runtime = host.get_public_agent(agent_id).await.unwrap();
        let bootstrap = host
            .runtime_db()
            .agent_bootstraps()
            .latest(agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(bootstrap.incarnation, Some(incarnation));
        let messages = runtime.storage().read_recent_messages(10).unwrap();
        assert_eq!(messages.len(), 1, "replacement must not inherit history");
        assert_eq!(
            messages[0].id,
            format!("agent_bootstrap_message:{agent_id}:{incarnation}")
        );
        if let Some(mut old) = previous.take() {
            assert!(host
                .apply_agent_initial_message_bootstrap(&old)
                .await
                .is_err());
            assert!(host
                .record_agent_bootstrap_result(
                    &mut old,
                    AgentBootstrapStepKind::InitialMessage,
                    Ok(()),
                )
                .is_err());
            assert_eq!(
                host.runtime_db()
                    .agent_bootstraps()
                    .latest(agent_id)
                    .unwrap(),
                Some(bootstrap.clone())
            );
        }
        previous = Some(bootstrap);
        if incarnation < 34 {
            wait_for_agent_deletion_idle(&host, agent_id).await;
            let (_, job, _) = host
                .begin_public_agent_deletion(agent_id, false, "test")
                .await
                .unwrap();
            host.execute_deletion_job(job).await.unwrap();
        }
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deleting_a_provider_blocked_turn_leaves_no_working_state_after_recreation() {
    let fixture = provider_test_config(Some("dummy-token"));
    let started = Arc::new(Notify::new());
    let host = RuntimeHost::new_with_provider(
        fixture.config,
        Arc::new(BlockingProvider {
            started: started.clone(),
        }),
    )
    .unwrap();
    let agent_id = "deleted-provider-turn";
    host.default_runtime().await.unwrap();
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    let runtime = host.get_public_agent(agent_id).await.unwrap();
    let started_wait = started.notified();
    tokio::pin!(started_wait);
    started_wait.as_mut().enable();
    runtime
        .enqueue(MessageEnvelope::new(
            agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "block until this incarnation is deleted".into(),
            },
        ))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), &mut started_wait)
        .await
        .expect("the old incarnation must enter the provider");
    let before = host
        .runtime_db()
        .conversation()
        .summary_snapshot(agent_id, 20, None, "test", "operator")
        .unwrap()
        .unwrap();
    assert_eq!(before.value.active_turns.len(), 1);

    let err = host
        .begin_public_agent_deletion(agent_id, false, "test")
        .await
        .unwrap_err();
    assert_eq!(
        format!("{err}"),
        "runtime database operation failed",
        "public projection must retain safe error summary: {err}"
    );
    let crate::host::PublicAgentError::Runtime(runtime_err) = err else {
        panic!("expected PublicAgentError::Runtime, got {err:?}");
    };
    assert!(
        format!("{runtime_err:#}").contains("unknown_execution"),
        "live provider-blocked turn must be rejected until settled: {runtime_err:#}"
    );
    let descriptor = crate::runtime_error::describe_runtime_error(&runtime_err);
    assert_eq!(
        descriptor
            .safe_context
            .get("error_category")
            .map(String::as_str),
        Some("deletion_execution_unsettled")
    );
    assert_eq!(
        descriptor
            .safe_context
            .get("missing_evidence")
            .map(String::as_str),
        Some("no_matching_terminal_evidence")
    );
    runtime
        .abort_current_run(crate::runtime::CurrentRunAbortRequest {
            run_id: None,
            mode: crate::runtime::CurrentRunAbortMode::StopAfterAbort,
        })
        .await
        .unwrap();
    wait_for_agent_deletion_idle(&host, agent_id).await;

    let (_, job, _) = host
        .begin_public_agent_deletion(agent_id, false, "test")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), host.execute_deletion_job(job))
        .await
        .expect("deletion must not wait for a blocked provider")
        .unwrap();
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    let after = host
        .runtime_db()
        .conversation()
        .summary_snapshot(agent_id, 20, None, "test", "operator")
        .unwrap()
        .unwrap();
    assert!(after.value.active_turns.is_empty());
    assert!(after.value.turns.is_empty());
    assert!(after.value.pending_inputs.is_empty());
    let replacement = host.get_public_agent(agent_id).await.unwrap();
    assert!(replacement
        .storage()
        .read_recent_messages(100)
        .unwrap()
        .is_empty());
    host.shutdown().await.unwrap();
}

#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[tokio::test]
async fn bootstrap_admission_retry_does_not_duplicate_an_already_enqueued_intro() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let agent_id = "intro-before-receipt";
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        true,
    )
    .await
    .unwrap();
    let mut bootstrap = host
        .runtime_db()
        .agent_bootstraps()
        .latest(agent_id)
        .unwrap()
        .unwrap();
    // Model the crash window after enqueue, before the step receipt.
    bootstrap.initial_message.status = AgentBootstrapStepStatus::Pending;
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&bootstrap)
        .unwrap();
    host.reconcile_agent_bootstrap(agent_id).await.unwrap();
    host.reconcile_agent_bootstrap(agent_id).await.unwrap();
    let runtime = host.get_public_agent(agent_id).await.unwrap();
    assert_eq!(runtime.storage().read_recent_messages(10).unwrap().len(), 1);
    assert_eq!(
        host.runtime_db()
            .agent_bootstraps()
            .latest(agent_id)
            .unwrap()
            .unwrap()
            .initial_message
            .status,
        AgentBootstrapStepStatus::Succeeded
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_archive_is_opt_in_and_is_not_replacement_context() {
    let (_home, host) = test_host();
    let agent_id = "explicit-history-archive";
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    let old_home = host.agent_data_dir(agent_id);
    fs::write(old_home.join("memory/self.md"), "old private memory").unwrap();
    let (_, job, _) = host
        .begin_public_agent_deletion_with_archive(agent_id, false, "test", true)
        .await
        .unwrap();
    let archive = job.archive_path.clone().unwrap();
    host.execute_deletion_job(job).await.unwrap();
    assert!(archive.is_file());
    assert!(!old_home.exists());
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        host.agent_identity_record(agent_id)
            .unwrap()
            .unwrap()
            .incarnation,
        2
    );
    assert!(!fs::read_to_string(old_home.join("memory/self.md"))
        .unwrap_or_default()
        .contains("old private memory"));
    assert!(host
        .get_public_agent(agent_id)
        .await
        .unwrap()
        .storage()
        .read_recent_messages(10)
        .unwrap()
        .is_empty());
    assert!(archive.is_file(), "explicit archive is user-retained");
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn failed_deletion_archive_preserves_source_and_blocks_recreation() {
    let (_home, host) = test_host();
    let agent_id = "archive-failure-source";
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    let old_home = host.agent_data_dir(agent_id);
    fs::write(old_home.join("memory/self.md"), "preserve on failure").unwrap();
    let (_, job, _) = host
        .begin_public_agent_deletion_with_archive(agent_id, false, "test", true)
        .await
        .unwrap();
    // An invalid existing destination cannot be replaced by an implicit backup.
    fs::create_dir_all(job.archive_path.as_ref().unwrap()).unwrap();
    let _ = host.execute_deletion_job(job).await;
    let (_, current) = host.public_agent_deletion_status(agent_id).unwrap();
    let current = current.unwrap();
    assert_eq!(current.status, AgentDeletionStatus::RetryableFailed);
    assert_eq!(current.phase, AgentDeletionPhase::Archive);
    assert_eq!(
        fs::read_to_string(old_home.join("memory/self.md")).unwrap(),
        "preserve on failure"
    );
    assert!(host
        .create_public_named_agent_with_name(
            agent_id,
            None,
            None,
            None,
            None,
            AgentBootstrapExecution::Inline,
            false,
        )
        .await
        .is_err());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_restart_does_not_rebuild_bootstrap_row_for_deleted_tombstone() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config.clone()).unwrap();
    let agent_id = "restart-bootstrap-tombstone";
    host.default_runtime().await.unwrap();
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    assert!(host
        .runtime_db()
        .agent_bootstraps()
        .latest(agent_id)
        .unwrap()
        .is_some());

    let (_, job, _) = host
        .begin_public_agent_deletion(agent_id, false, "test")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    let completed = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(
        host.agent_identity_record(agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert!(host
        .runtime_db()
        .agent_bootstraps()
        .latest(agent_id)
        .unwrap()
        .is_none());
    drop(host);

    // Restart semantics: constructing a fresh Host on the same data dir must
    // not restore the purged bootstrap row for the Deleted tombstone.
    let restarted = RuntimeHost::new(fixture.config).unwrap();
    assert!(restarted
        .runtime_db()
        .agent_bootstraps()
        .latest(agent_id)
        .unwrap()
        .is_none());
    assert_eq!(
        restarted
            .agent_identity_record(agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    let tombstone_job = restarted
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(tombstone_job.status, AgentDeletionStatus::Completed);
    assert_eq!(tombstone_job.deletion_id, completed.deletion_id);
    let outcome = restarted
        .scan_legacy_deletion_residue_batch()
        .await
        .unwrap();
    assert_eq!(outcome.created, 0);
    assert_eq!(
        restarted
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::Completed
    );
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        restarted.runtime_db(),
        agent_id,
    )
    .unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cleanup_repair_repurges_residue_after_completed_purge() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let agent_id = "repair-repurge-bootstrap-residue";
    host.default_runtime().await.unwrap();
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    let (_, job, _) = host
        .begin_public_agent_deletion(agent_id, false, "test")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        host.runtime_db(),
        agent_id,
    )
    .unwrap();

    // Replay the incident: a legacy writer restores a purged private row
    // after the deletion already completed.
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(agent_id))
        .unwrap();

    let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(outcome.created, 1);
    let repair = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(repair.mode, AgentDeletionMode::CleanupRepair);

    host.execute_deletion_job(repair.clone()).await.unwrap();

    // The repair converged: the residue is purged again and the tombstone
    // job completes instead of retrying at the Quiesce gate forever.
    assert!(host
        .runtime_db()
        .agent_bootstraps()
        .latest(agent_id)
        .unwrap()
        .is_none());
    let finished = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(finished.status, AgentDeletionStatus::Completed);
    assert_eq!(finished.deletion_id, repair.deletion_id);
    assert_eq!(
        host.agent_identity_record(agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        host.runtime_db(),
        agent_id,
    )
    .unwrap();
    let repeated = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(repeated.created, 0);
}

/// #4711: a Completed deletion job is verified by the residue scanner exactly
/// once; the persisted marker then makes later scan rounds skip the
/// multi-table assert so idle rounds stop paying the periodic slow read.
/// The marker is the trust boundary: replayed dirty residue after
/// verification does not re-trigger the scanner, while marker-less discovery
/// keeps the reverse capability covered by
/// `cleanup_repair_repurges_residue_after_completed_purge`.
#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_residue_scan_verifies_completed_jobs_once_then_skips() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let agent_id = "residue-verify-once";
    host.default_runtime().await.unwrap();
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    let (_, job, _) = host
        .begin_public_agent_deletion(agent_id, false, "test")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        host.runtime_db(),
        agent_id,
    )
    .unwrap();

    // First visit: the marker-less Completed job is verified once and the
    // clean result is persisted as the skip marker.
    let before = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert!(before.residue_verified_at.is_none());
    let first = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(first.created, 0);
    let marked = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert!(
        marked.residue_verified_at.is_some(),
        "clean verification persists the skip marker"
    );

    // Exhaust the cursor so the next pass visits the agent again, then prove
    // the verified job is skipped without rewriting its payload.
    while host
        .scan_legacy_deletion_residue_batch()
        .await
        .unwrap()
        .cursor
        .is_some()
    {}
    for _ in 0..2 {
        let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
        assert_eq!(outcome.created, 0);
    }
    let after = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(after, marked, "verified marker must stop scan rewrites");

    // Trust boundary: with the marker standing, replayed dirty residue does
    // not re-trigger the scanner.
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(agent_id))
        .unwrap();
    let skipped = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(skipped.created, 0);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn daemon_coordinator_paces_legacy_residue_drain() {
    let (_home, host) = test_host();

    fn residue_cursor(host: &RuntimeHost) -> Option<String> {
        match host.runtime_db().connection().unwrap().query_row(
            "SELECT value FROM runtime_metadata WHERE key = 'legacy_deletion_repair_cursor'",
            [],
            |row| row.get::<_, String>(0),
        ) {
            Ok(value) => Some(value),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(error) => panic!("failed to read legacy residue cursor: {error}"),
        }
    }

    fn consumed_identities(host: &RuntimeHost, cursor: &str) -> i64 {
        host.runtime_db()
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM agent_identities WHERE agent_id <= ?1",
                [cursor],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    }

    // Seed enough identities that one scan pass needs several batches, so
    // the coordinator's drain pacing is observable.
    for index in 0..256u32 {
        let identity = AgentIdentityRecord::new(
            format!("residue-pace-{index:03}"),
            AgentKind::Default,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        host.runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
    }
    for index in 0..48 {
        retained_cleanup_fixture(&host, &format!("residue-observed-{index:03}"));
    }
    // Start from a persisted batch cursor, as after a daemon restart. Surface
    // fixture/scan errors directly rather than treating them as timing failures.
    let first = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(
        first.scanned,
        crate::deletion::LEGACY_DELETION_REPAIR_BATCH_LIMIT
    );
    assert!(first.cursor.is_some());
    assert_eq!(residue_cursor(&host), first.cursor);
    assert_eq!(
        consumed_identities(&host, first.cursor.as_deref().unwrap()),
        16
    );
    host.spawn_daemon_deletion_coordinator();

    // A paced drain (LEGACY_RESIDUE_DRAIN_INTERVAL = 200ms) must keep the
    // pass in progress after one second. An unpaced drain re-arming the
    // shared sweep at ~1ms finishes every batch in milliseconds, clears the
    // cursor, and burns a core on large databases (#3884).
    let started = tokio::time::Instant::now();
    let mut saw_cursor = false;
    let mut samples = Vec::new();
    while started.elapsed() < Duration::from_secs(1) {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let cursor = residue_cursor(&host);
        saw_cursor |= cursor.is_some();
        samples.push((started.elapsed(), cursor));
    }
    assert!(
        saw_cursor,
        "coordinator lost the legacy residue cursor: {samples:?}; remaining identities={}",
        consumed_identities(&host, "zzzz")
    );
    let cursor =
        residue_cursor(&host).expect("paced drain must not finish the whole scan pass within 1s");
    let consumed = consumed_identities(&host, &cursor);
    assert!(
        consumed <= 128,
        "unexpected drain progress after 1s: {consumed} identities"
    );
    let observed: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM subagent_cleanup_observations
             WHERE child_agent_id LIKE 'residue-observed-%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    // The first coordinator sweep starts one due daily reminder discovery
    // round, which paginates through every supervised child (3 pages of 16)
    // and records exactly one observation per child. The paced legacy residue
    // continuation must not add repeat observation work on top of that round.
    assert_eq!(
        observed, 48,
        "one daily reminder round must observe every supervised child once; residue continuation must not repeat responsibility observations"
    );

    // Check progress with a generous deadline, independently of 1s throughput.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while residue_cursor(&host).is_some() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "paced legacy residue drain never completed the scan pass"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    host.shutdown_daemon_deletion_coordinator().await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn daemon_coordinator_runs_later_residue_without_repeating_maintenance() {
    let (_home, host) = test_host();
    for index in 0..48 {
        let identity = AgentIdentityRecord::new(
            format!("later-residue-{index:03}"),
            AgentKind::Default,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        host.runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
    }
    let agent_id = "zz-later-residue";
    let mut deleted = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    deleted.status = AgentRegistryStatus::Deleted;
    host.append_agent_identity(&deleted).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&deleted)
        .unwrap();
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(agent_id))
        .unwrap();

    let agents_root = host.config().data_dir.join("agents");
    let startup_trash = agents_root.join("startup.deleting_trash");
    fs::create_dir_all(&startup_trash).unwrap();
    host.spawn_daemon_deletion_coordinator();
    tokio::time::timeout(Duration::from_secs(5), async {
        while startup_trash.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("startup maintenance sweep must run");
    // Once the startup sweep finishes, continuation batches must not run it
    // again. The tombstone is beyond the startup batch and needs a new wake.
    let later_trash = agents_root.join("later.deleting_trash");
    fs::create_dir_all(&later_trash).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if host
                .runtime_db()
                .agent_deletions()
                .latest_for_agent(agent_id)
                .unwrap()
                .is_some_and(|job| job.status == AgentDeletionStatus::Completed)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("later residue job must finish without waiting for the 60s sweep");
    assert!(
        later_trash.exists(),
        "residue drain repeated trash maintenance"
    );
    assert!(host
        .runtime_db()
        .agent_bootstraps()
        .latest(agent_id)
        .unwrap()
        .is_none());
    host.shutdown_daemon_deletion_coordinator().await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn daemon_coordinator_notified_before_residue_cursor_commit() {
    let (_home, host) = test_host();
    let agent_id = "a-partial-residue";
    let mut deleted = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    deleted.status = AgentRegistryStatus::Deleted;
    host.runtime_db()
        .agent_identities()
        .upsert(&deleted)
        .unwrap();
    for index in 0..20 {
        let identity = AgentIdentityRecord::new(
            format!("z-partial-residue-{index:03}"),
            AgentKind::Default,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        host.runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
    }
    assert!(
        tokio::time::timeout(
            Duration::from_millis(10),
            host.inner.daemon_deletion_notify.notified()
        )
        .await
        .is_err(),
        "fixture must not leave a deletion wake"
    );
    host.runtime_db()
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_residue_cursor_commit
             BEFORE INSERT ON runtime_metadata
             WHEN NEW.key = 'legacy_deletion_repair_cursor'
             BEGIN SELECT RAISE(ABORT, 'injected legacy residue cursor failure'); END;",
        )
        .unwrap();

    let error = host.scan_legacy_deletion_residue_batch().await.unwrap_err();
    assert!(
        format!("{error:#}").contains("injected legacy residue cursor failure"),
        "{error:#}"
    );
    let admitted = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)
        .unwrap()
        .expect("admission must commit before the cursor failure");
    assert_eq!(admitted.status, AgentDeletionStatus::Pending);
    tokio::time::timeout(
        Duration::from_millis(100),
        host.inner.daemon_deletion_notify.notified(),
    )
    .await
    .expect("committed admission must notify even when the scan later fails");
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn daemon_coordinator_defers_failed_residue_scan_to_safety_sweep() {
    let (_home, host) = test_host();
    let identity = AgentIdentityRecord::new(
        "broken-residue",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.runtime_db()
        .agent_identities()
        .upsert(&identity)
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE agent_identities SET payload_json = '{}' WHERE agent_id = ?1",
            [&identity.agent_id],
        )
        .unwrap();
    assert!(host.scan_legacy_deletion_residue_batch().await.is_err());
    for index in 0..16 {
        retained_cleanup_fixture(&host, &format!("failed-scan-observed-{index:03}"));
    }
    host.spawn_daemon_deletion_coordinator();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let observed: i64 = host
                .runtime_db()
                .connection()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM subagent_cleanup_observations
                     WHERE child_agent_id LIKE 'failed-scan-observed-%'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            if observed == 16 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scan errors must not prevent responsibility observations");
    // Restore deliberately corrupted storage without asking the identity writer
    // to accept an invalid previous incarnation.
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE agent_identities SET payload_json = ?1 WHERE agent_id = ?2",
            rusqlite::params![serde_json::to_string(&identity).unwrap(), identity.agent_id],
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let cursor_count: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM runtime_metadata WHERE key = 'legacy_deletion_repair_cursor'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        cursor_count, 0,
        "failed scan must not schedule a drain retry"
    );
    host.shutdown_daemon_deletion_coordinator().await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_delete_status_covers_admitted_parent_supervised_child() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "tmp_child_operator_delete_status");
    let (_, admitted, _) = host
        .begin_public_agent_deletion(&child.agent_id, false, "test")
        .await
        .expect("operator deletion must admit a private parent-supervised child");
    let (identity, job) = host
        .public_agent_deletion_status(&child.agent_id)
        .expect("deletion status must read the same surface that admitted the job");
    assert_eq!(identity.agent_id, child.agent_id);
    assert_eq!(
        job.expect("admitted job must be visible").deletion_id,
        admitted.deletion_id
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_delete_status_reads_deleted_parent_supervised_child_tombstone() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "tmp_child_operator_delete_tombstone");
    let (_, job, _) = host
        .begin_public_agent_deletion(&child.agent_id, false, "test")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    let (identity, job) = host
        .public_agent_deletion_status(&child.agent_id)
        .expect("deleted tombstone must remain observable on the operator delete surface");
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(identity.visibility, AgentVisibility::Private);
    assert_eq!(job.unwrap().status, AgentDeletionStatus::Completed);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_delete_status_keeps_public_self_owned_surface() {
    let (_home, host) = test_host();
    let agent_id = "public-delete-status";
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    let (_, job, _) = host
        .begin_public_agent_deletion(agent_id, false, "test")
        .await
        .unwrap();
    let (_, status) = host
        .public_agent_deletion_status(agent_id)
        .expect("public self-owned deletion status must keep working");
    assert_eq!(status.unwrap().deletion_id, job.deletion_id);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_delete_status_does_not_cover_unrelated_private_agent() {
    let (_home, host) = test_host();
    let mut identity = AgentIdentityRecord::new(
        "private-standalone",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PrivateChild,
        None,
        None,
    );
    identity.durability = Some(AgentDurability::Ephemeral);
    host.append_agent_identity(&identity).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&identity)
        .unwrap();
    assert!(matches!(
        host.public_agent_deletion_status("private-standalone"),
        Err(PublicAgentError::Private { .. })
    ));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_delete_status_reads_private_agent_job_after_supervision_ends() {
    let (_home, host) = test_host();
    let mut identity = AgentIdentityRecord::new(
        "private-stranded-job",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PrivateChild,
        None,
        None,
    );
    identity.durability = Some(AgentDurability::Ephemeral);
    host.append_agent_identity(&identity).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&identity)
        .unwrap();
    let (_, job, created) = host
        .runtime_db()
        .agent_deletions()
        .begin(&identity.agent_id, identity.revision, "operator", false)
        .unwrap();
    assert!(created);

    let (visible_identity, visible_job) = host
        .operator_agent_deletion_status(&identity.agent_id)
        .expect("operator read must stay reachable after the agent lost its delete surface");
    assert_eq!(visible_identity.agent_id, identity.agent_id);
    assert_eq!(
        visible_job
            .expect("stranded job must be readable")
            .deletion_id,
        job.deletion_id
    );
    assert!(matches!(
        host.public_agent_deletion_status(&identity.agent_id),
        Err(PublicAgentError::Private { .. })
    ));
}

fn queue_pending_artifact(
    host: &RuntimeHost,
    agent_id: &str,
    relative_path: &str,
) -> Result<()> {
    host.runtime_db().connection()?.execute(
        "INSERT INTO pending_artifact_deletions (agent_id, relative_path, created_at)
         VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_id, relative_path, Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

fn write_agent_home_file(
    host: &RuntimeHost,
    agent_id: &str,
    relative_path: &str,
    contents: &str,
) -> Result<()> {
    let target = host
        .agent_storage(agent_id)?
        .data_dir()
        .to_path_buf()
        .join(relative_path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(target, contents)?;
    Ok(())
}

fn pending_artifact_count(db: &crate::runtime_db::RuntimeDb, agent_id: &str) -> i64 {
    db.connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM pending_artifact_deletions WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn owned_deletion_test_agent(host: &RuntimeHost, agent_id: &str) -> Result<()> {
    let agent = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent)?;
    host.runtime_db().agent_identities().upsert(&agent)?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
fn seed_stale_dispatch_order(tx: &rusqlite::Transaction<'_>, agent_id: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO queue_dispatch_order (
            agent_id, message_id, created_at, task_rejoin, operator_barrier,
            operator_label, result_scanner
         ) VALUES (?1, 'stale-order', ?2, 0, 0, 0, 0)",
        rusqlite::params![agent_id, Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
fn seed_stale_injection_request(tx: &rusqlite::Transaction<'_>, agent_id: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO queue_injection_requests (
            agent_id, message_id, turn_id, requested_at
         ) VALUES (?1, 'stale-inject', 'turn-stale', ?2)",
        rusqlite::params![agent_id, Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
fn seed_queue_dispositions(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
    incarnation: u64,
) -> Result<()> {
    use holon_domain::{
        runtime_event::RuntimeEventKind, AuditEvent, QueueDisposition, QueueDispositionAuditEvent,
        QueueDispositionReason, QueueDispositionSeverity,
    };

    for (kind, disposition, message_id, activation_id) in [
        (
            RuntimeEventKind::QueueMessageDegraded,
            QueueDisposition::Degraded,
            "degraded-dispatch",
            Some("former-activation"),
        ),
        (
            RuntimeEventKind::QueueMessageDeadLettered,
            QueueDisposition::DeadLettered,
            "acknowledged-dispatch",
            None,
        ),
    ] {
        let decision = QueueDispositionAuditEvent {
            agent_id: agent_id.into(),
            identity_incarnation: incarnation,
            message_id: message_id.into(),
            original_kind: None,
            disposition,
            reason_code: QueueDispositionReason::SourceMissing,
            severity: QueueDispositionSeverity::Warning,
        };
        let (event, _) = crate::runtime_db::evidence::append_audit_event_tx(
            tx,
            Some(agent_id),
            &AuditEvent::typed(kind, &decision)?,
        )?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO queue_message_dispositions (
                agent_id, identity_incarnation, message_id, disposition, event_seq,
                audit_event_id, disposed_at, payload_json, activation_id, acknowledged_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                agent_id,
                incarnation,
                message_id,
                disposition.as_str(),
                event.event_seq,
                event.id,
                now,
                serde_json::to_string(&decision)?,
                activation_id,
                activation_id.is_none().then_some(&now)
            ],
        )?;
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_deletion_purges_queue_projections_without_inheriting_old_incarnation() -> Result<()> {
    use crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let owner = "delete-queue-projections";
    let empty = "delete-empty-queue-projections";
    let other = "keep-queue-projections";
    for agent_id in [owner, empty, other] {
        owned_deletion_test_agent(&host, agent_id)?;
    }
    let old_incarnation = host.active_agent_identity(owner)?.incarnation;
    let other_incarnation = host.active_agent_identity(other)?.incarnation;
    db.transaction(|tx| {
        // Simulate an already-removed queue entry with a stale projection. The
        // normal queue_entries DELETE trigger must not be needed to clean it.
        tx.execute_batch("DROP TRIGGER queue_dispatch_order_delete")?;
        seed_stale_dispatch_order(tx, owner)?;
        seed_stale_dispatch_order(tx, other)?;
        seed_stale_injection_request(tx, owner)?;
        seed_stale_injection_request(tx, other)?;
        seed_queue_dispositions(tx, owner, old_incarnation)?;
        seed_queue_dispositions(tx, other, other_incarnation)
    })?;
    let projections = [
        ("queue_dispatch_order", 1),
        ("queue_injection_requests", 1),
        ("queue_message_dispositions", 2),
    ];
    let count = |table, agent_id| -> Result<i64> {
        Ok(db.connection()?.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE agent_id = ?1"),
            [agent_id],
            |row| row.get(0),
        )?)
    };
    for agent_id in [owner, empty] {
        for (table, seeded) in projections {
            assert_eq!(count(table, agent_id)?, if agent_id == owner { seeded } else { 0 });
        }
        let (_, job, created) = host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await?;
        assert!(created);
        let outcome = host.execute_deletion_job(job).await;
        let completed = db.agent_deletions().latest_for_agent(agent_id)?.expect("job");
        let remaining = projections
            .iter()
            .map(|&(table, _)| Ok((table, count(table, agent_id)?)))
            .collect::<Result<Vec<_>>>()?;
        assert!(
            remaining.iter().all(|&(_, rows)| rows == 0),
            "queue projection residue for {agent_id}: {remaining:?}; job: {completed:?}; result: {outcome:?}"
        );
        for (table, seeded) in projections {
            assert_eq!(count(table, other)?, seeded, "{table} changed for {other}");
        }
        outcome?;
        assert_eq!(completed.status, AgentDeletionStatus::Completed);
        assert_private_history_cleared(db, agent_id)?;
        assert_eq!(count("audit_events", agent_id)?, 0);
    }

    // Test the same-ID gate for each table independently, then recreate after
    // removing both fault fixtures. No prior generation survives.
    for (table, _) in projections {
        db.transaction(|tx| match table {
            "queue_dispatch_order" => seed_stale_dispatch_order(tx, owner),
            "queue_injection_requests" => seed_stale_injection_request(tx, owner),
            _ => {
                tx.execute(
                    "INSERT INTO queue_message_dispositions (
                        agent_id, identity_incarnation, message_id, disposition, event_seq,
                        audit_event_id, disposed_at, payload_json
                     ) VALUES (?1, ?2, 'old', 'dead_lettered', 1, 'old-audit', ?3, '{}')",
                    rusqlite::params![owner, old_incarnation, Utc::now().to_rfc3339()],
                )?;
                Ok(())
            }
        })?;
        let error = assert_private_history_cleared(db, owner)
            .expect_err("old projection must fail the zero-residual check");
        assert!(format!("{error:#}").contains(table), "{error:#}");
        let recreate = host
            .create_public_named_agent_with_name(
                owner, None, None, None, None, AgentBootstrapExecution::Inline, false,
            )
            .await;
        assert!(recreate.is_err(), "{table} must block same-ID recreation");
        db.connection()?.execute(&format!("DELETE FROM {table} WHERE agent_id = ?1"), [owner])?;
    }
    host.create_public_named_agent_with_name(
        owner, None, None, None, None, AgentBootstrapExecution::Inline, false,
    )
    .await?;
    assert!(host.active_agent_identity(owner)?.incarnation > old_incarnation);
    for (table, seeded) in projections {
        assert_eq!(count(table, owner)?, 0, "{table} must not cross incarnations");
        assert_eq!(count(table, other)?, seeded);
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_deletion_purges_owned_provider_recovery_records() -> Result<()> {
    use rusqlite::params;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let other_id = host.config().default_agent_id.clone();
    let other_incarnation = host.active_agent_identity(&other_id)?.incarnation;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO provider_recovery_budget_baselines
               (agent_id, root_message_id, legacy_used)
             VALUES (?1, 'root-other', 2)",
            params![other_id],
        )?;
        tx.execute(
            "INSERT INTO provider_recovery_successors
               (agent_id, root_message_id, source_turn_id, successor_message_id)
             VALUES (?1, 'root-other', 'turn-other', 'successor-other')",
            params![other_id],
        )?;
        Ok(())
    })?;

    for (agent_id, with_rows) in [
        ("delete-provider-recovery", true),
        ("delete-provider-recovery-empty", false),
    ] {
        owned_deletion_test_agent(&host, agent_id)?;
        if with_rows {
            db.transaction(|tx| {
                tx.execute(
                    "INSERT INTO provider_recovery_budget_baselines
                       (agent_id, root_message_id, legacy_used)
                     VALUES (?1, 'root-a', 3)",
                    params![agent_id],
                )?;
                tx.execute(
                    "INSERT INTO provider_recovery_successors
                       (agent_id, root_message_id, source_turn_id, successor_message_id)
                     VALUES (?1, 'root-a', 'turn-a', 'successor-a')",
                    params![agent_id],
                )?;
                Ok(())
            })?;
        }

        let (_, job, created) = host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await?;
        assert!(created);
        host.execute_deletion_job(job).await?;
        let completed = db
            .agent_deletions()
            .latest_for_agent(agent_id)?
            .expect("deletion job");
        assert_eq!(completed.status, AgentDeletionStatus::Completed, "{agent_id}");
        crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(db, agent_id)?;

        let (budgets, successors): (i64, i64) = db.connection()?.query_row(
            "SELECT
               (SELECT COUNT(*) FROM provider_recovery_budget_baselines WHERE agent_id = ?1),
               (SELECT COUNT(*) FROM provider_recovery_successors WHERE agent_id = ?1)",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((budgets, successors), (0, 0), "{agent_id} rows must not survive");
    }

    // Same-ID reincarnation starts fresh: the purged generation's records
    // are not inherited.
    host.create_public_named_agent_with_name(
        "delete-provider-recovery",
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await?;
    let identity = db
        .agent_identities()
        .latest("delete-provider-recovery")?
        .expect("recreated identity");
    assert_eq!(identity.status, AgentRegistryStatus::Active);
    let (budgets, successors): (i64, i64) = db.connection()?.query_row(
        "SELECT
           (SELECT COUNT(*) FROM provider_recovery_budget_baselines
             WHERE agent_id = 'delete-provider-recovery'),
           (SELECT COUNT(*) FROM provider_recovery_successors
             WHERE agent_id = 'delete-provider-recovery')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!((budgets, successors), (0, 0));
    // Another agent's records survive every deletion above.
    let (budgets, successors): (i64, i64) = db.connection()?.query_row(
        "SELECT
           (SELECT COUNT(*) FROM provider_recovery_budget_baselines WHERE agent_id = ?1),
           (SELECT COUNT(*) FROM provider_recovery_successors WHERE agent_id = ?1)",
        [&other_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(
        (budgets, successors),
        (1, 1),
        "other agent records must survive; incarnation {other_incarnation}"
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_deletion_purges_owned_source_revision_repair_children() -> Result<()> {
    use rusqlite::params;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let other_id = host.config().default_agent_id.clone();
    let other_incarnation = host.active_agent_identity(&other_id)?.incarnation;
    let now = Utc::now().to_rfc3339();

    for (agent_id, with_rows) in [
        ("delete-repair-children", true),
        ("delete-repair-children-empty", false),
    ] {
        owned_deletion_test_agent(&host, agent_id)?;
        let incarnation = db
            .agent_identities()
            .latest(agent_id)?
            .expect("identity")
            .incarnation;
        if with_rows {
            db.transaction(|tx| {
                tx.execute(
                    "INSERT INTO source_revision_repair_blocks
                       (episode_id, agent_id, incarnation, signature, work_item_id,
                        generation, source_revision, durable_revision, first_message_id,
                        first_attempt_id, first_source_json, rejection, opened_at,
                        last_observed_at, resolved_at)
                     VALUES ('ep-a', ?1, ?2, 'sig-a', 'wi-a', 1, 1, 1, 'first-a',
                        NULL, NULL, 'rejected', ?3, ?3, NULL)",
                    params![agent_id, incarnation, now],
                )?;
                tx.execute(
                    "INSERT INTO source_revision_repair_block_sources
                       (agent_id, incarnation, message_id, episode_id)
                     VALUES (?1, ?2, 'msg-a', 'ep-a')",
                    params![agent_id, incarnation],
                )?;
                // Another agent's pair must survive this agent's deletion.
                tx.execute(
                    "INSERT INTO source_revision_repair_blocks
                       (episode_id, agent_id, incarnation, signature, work_item_id,
                        generation, source_revision, durable_revision, first_message_id,
                        first_attempt_id, first_source_json, rejection, opened_at,
                        last_observed_at, resolved_at)
                     VALUES ('ep-other', ?1, ?2, 'sig-other', 'wi-other', 1, 1, 1,
                        'first-other', NULL, NULL, 'rejected', ?3, ?3, NULL)",
                    params![other_id, other_incarnation, now],
                )?;
                tx.execute(
                    "INSERT INTO source_revision_repair_block_sources
                       (agent_id, incarnation, message_id, episode_id)
                     VALUES (?1, ?2, 'msg-other', 'ep-other')",
                    params![other_id, other_incarnation],
                )?;
                Ok(())
            })?;
        }

        let (_, job, created) = host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await?;
        assert!(created);
        host.execute_deletion_job(job).await?;
        let completed = db
            .agent_deletions()
            .latest_for_agent(agent_id)?
            .expect("deletion job");
        assert_eq!(completed.status, AgentDeletionStatus::Completed, "{agent_id}");
        crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(db, agent_id)?;

        let (blocks, sources): (i64, i64) = db.connection()?.query_row(
            "SELECT
               (SELECT COUNT(*) FROM source_revision_repair_blocks WHERE agent_id = ?1),
               (SELECT COUNT(*) FROM source_revision_repair_block_sources WHERE agent_id = ?1)",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((blocks, sources), (0, 0), "{agent_id} rows must not survive");
    }

    let (blocks, sources): (i64, i64) = db.connection()?.query_row(
        "SELECT
           (SELECT COUNT(*) FROM source_revision_repair_blocks WHERE agent_id = ?1),
           (SELECT COUNT(*) FROM source_revision_repair_block_sources WHERE agent_id = ?1)",
        [&other_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!((blocks, sources), (1, 1), "other agent rows must survive");
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn contradictory_repair_ownership_needs_attention_and_abandon_restores_worker() -> Result<()> {
    use rusqlite::params;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let other_id = host.config().default_agent_id.clone();
    let other_incarnation = host.active_agent_identity(&other_id)?.incarnation;
    let agent_id = "delete-repair-contradiction";
    owned_deletion_test_agent(&host, agent_id)?;
    let incarnation = db
        .agent_identities()
        .latest(agent_id)?
        .expect("identity")
        .incarnation;
    let now = Utc::now().to_rfc3339();
    let relative = "task-output/contradiction.log";
    write_agent_home_file(&host, agent_id, relative, "fenced")?;
    queue_pending_artifact(&host, agent_id, relative)?;
    db.transaction(|tx| {
        // The child row follows this agent's episode but is claimed by
        // another agent: the purge must fail closed instead of deleting it.
        tx.execute(
            "INSERT INTO source_revision_repair_blocks
               (episode_id, agent_id, incarnation, signature, work_item_id,
                generation, source_revision, durable_revision, first_message_id,
                first_attempt_id, first_source_json, rejection, opened_at,
                last_observed_at, resolved_at)
             VALUES ('ep-x', ?1, ?2, 'sig-x', 'wi-x', 1, 1, 1, 'first-x',
                NULL, NULL, 'rejected', ?3, ?3, NULL)",
            params![agent_id, incarnation, now],
        )?;
        tx.execute(
            "INSERT INTO source_revision_repair_block_sources
               (agent_id, incarnation, message_id, episode_id)
             VALUES (?1, ?2, 'msg-x', 'ep-x')",
            params![other_id, other_incarnation],
        )?;
        Ok(())
    })?;

    let (_, job, created) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await?;
    assert!(created);
    let error = host.execute_deletion_job(job).await.unwrap_err();
    assert!(
        error.to_string().contains("contradictory deletion ownership"),
        "{error}"
    );
    let parked = db
        .agent_deletions()
        .latest_for_agent(agent_id)?
        .expect("parked job");
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
    // Fail-closed means no partial commit: every row is still in place.
    assert_eq!(
        db.connection()?.query_row(
            "SELECT COUNT(*) FROM source_revision_repair_blocks WHERE agent_id = ?1",
            [agent_id],
            |row| row.get::<_, i64>(0),
        )?,
        1
    );
    assert_eq!(
        db.connection()?.query_row(
            "SELECT COUNT(*) FROM source_revision_repair_block_sources
             WHERE episode_id = 'ep-x'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        1
    );
    let identity = db.agent_identities().latest(agent_id)?.expect("identity");
    assert_eq!(identity.status, AgentRegistryStatus::Deleting);

    // The per-file worker yields while the whole deletion stays open.
    host.drain_pending_artifact_deletions().await;
    assert_eq!(
        pending_artifact_count(db, agent_id),
        1,
        "an open deletion job owns the queue"
    );
    assert!(host.agent_storage(agent_id)?.data_dir().join(relative).exists());

    // Abandonment is terminal: the identity returns to Active and the
    // per-file queue resumes with its existing semantics.
    let (_, abandoned, _) = db.agent_deletions().abandon(agent_id, "operator")?;
    assert_eq!(abandoned.status, AgentDeletionStatus::Abandoned);
    let identity = db.agent_identities().latest(agent_id)?.expect("identity");
    assert_eq!(identity.status, AgentRegistryStatus::Active);
    host.drain_pending_artifact_deletions().await;
    assert_eq!(pending_artifact_count(db, agent_id), 0);
    assert!(!host.agent_storage(agent_id)?.data_dir().join(relative).exists());
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn pending_artifact_rows_fence_reads_until_home_finalizes_and_clear() -> Result<()> {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let agent_id = "delete-pending-fence";
    owned_deletion_test_agent(&host, agent_id)?;
    let relative = "task-output/gone.log";
    write_agent_home_file(&host, agent_id, relative, "old generation")?;
    queue_pending_artifact(&host, agent_id, relative)?;
    let other_id = host.config().default_agent_id.clone();
    write_agent_home_file(&host, &other_id, relative, "other agent")?;

    let (_, job, created) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await?;
    assert!(created);
    // A non-directory trash path makes Home fail after Index, leaving the
    // home and its commit-time read fence in place while the job stays open.
    let trash = host
        .config()
        .data_dir
        .join("agents")
        .join(format!("{agent_id}.deleting_trash"));
    fs::write(&trash, "")?;
    let error = host.execute_deletion_job(job.clone()).await.unwrap_err();
    assert!(error.to_string().contains("refusing deletion"), "{error}");
    let mut open = db
        .agent_deletions()
        .latest_for_agent(agent_id)?
        .expect("open job");
    assert_eq!(open.status, AgentDeletionStatus::RetryableFailed);
    assert_eq!(open.phase, AgentDeletionPhase::Home);

    // Index must not clear the rows early: they stay the read fence for the
    // still-present home until Finalize clears them with the tombstone.
    assert_eq!(pending_artifact_count(db, agent_id), 1);
    assert!(crate::runtime_db::turn_content_deletion::pending_artifact_deletion_exists(
        db,
        Some(agent_id),
        relative,
    )?);
    assert!(!crate::runtime_db::turn_content_deletion::pending_artifact_deletion_exists(
        db,
        Some(&other_id),
        relative,
    )?);
    // Same-ID recreation is rejected while the generation is still fenced.
    assert!(
        host.create_public_named_agent_with_name(
            agent_id,
            None,
            None,
            None,
            None,
            AgentBootstrapExecution::Inline,
            false,
        )
        .await
        .is_err()
    );

    // Retry after the obstacle clears: Home reclaims the directories and
    // Finalize clears the queue in the same transaction as the tombstone.
    fs::remove_file(&trash)?;
    open.next_attempt_at = Some(Utc::now());
    db.agent_deletions().update(&open)?;
    host.execute_deletion_job(open).await?;
    let completed = db
        .agent_deletions()
        .latest_for_agent(agent_id)?
        .expect("deletion job");
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(
        pending_artifact_count(db, agent_id),
        0,
        "Finalize must clear the queue with the tombstone"
    );
    assert!(!crate::runtime_db::turn_content_deletion::pending_artifact_deletion_exists(
        db,
        Some(agent_id),
        relative,
    )?);
    assert!(!host.agent_storage(agent_id)?.data_dir().join(relative).exists());
    assert!(
        fs::read(host.agent_storage(&other_id)?.data_dir().join(relative)).is_ok(),
        "another agent's same-name file must be untouched"
    );

    // The rebuilt generation starts readable: no stale row fences it and
    // the per-file worker does not touch the new generation's file.
    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await?;
    write_agent_home_file(&host, agent_id, relative, "new generation")?;
    let rebuilt = host.agent_storage(agent_id)?.data_dir().join(relative);
    assert_eq!(fs::read_to_string(&rebuilt)?, "new generation");
    host.drain_pending_artifact_deletions().await;
    assert_eq!(fs::read_to_string(&rebuilt)?, "new generation");
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn per_file_worker_yields_to_open_whole_agent_deletion_only() -> Result<()> {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let agent_id = "worker-yield-agent";
    owned_deletion_test_agent(&host, agent_id)?;
    write_agent_home_file(&host, agent_id, "task-output/a.log", "a")?;
    queue_pending_artifact(&host, agent_id, "task-output/a.log")?;
    // An agent with no whole-deletion job keeps its queue serviced, whatever
    // its runtime state: the yield is scoped to deletion-job takeover.
    let plain_id = "worker-yield-plain";
    owned_deletion_test_agent(&host, plain_id)?;
    write_agent_home_file(&host, plain_id, "task-output/b.log", "b")?;
    queue_pending_artifact(&host, plain_id, "task-output/b.log")?;

    // The whole-agent deletion stays open (paused at Archive) so its rows
    // are durably owned by the deletion takeover.
    let (_, job, created) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await?;
    assert!(created);
    pause_deletion_before_private_purge(&host, job).await;

    host.drain_pending_artifact_deletions().await;
    assert_eq!(
        pending_artifact_count(db, agent_id),
        1,
        "an open whole deletion owns the row; the per-file worker must yield"
    );
    assert!(host.agent_storage(agent_id)?.data_dir().join("task-output/a.log").exists());
    assert_eq!(
        pending_artifact_count(db, plain_id),
        0,
        "without a deletion job the queue must keep draining"
    );
    assert!(!host.agent_storage(plain_id)?.data_dir().join("task-output/b.log").exists());

    // Completing the whole deletion leaves no stale row behind.
    resume_deletion_after_archive_failure(&host, agent_id).await;
    assert_eq!(pending_artifact_count(db, agent_id), 0);
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn stale_pending_artifact_item_cannot_touch_the_rebuilt_generation() -> Result<()> {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let agent_id = "stale-pending-item";
    owned_deletion_test_agent(&host, agent_id)?;
    let relative = "task-output/gone.log";
    write_agent_home_file(&host, agent_id, relative, "old generation")?;
    queue_pending_artifact(&host, agent_id, relative)?;
    // Simulate the worker listing the queue before the whole deletion runs.
    let listed = crate::runtime_db::turn_content_deletion::pending_artifact_deletions(db)?;
    let stale = listed.into_iter().next().expect("queued row");

    let (_, job, _) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await?;
    host.execute_deletion_job(job).await?;
    assert_eq!(
        pending_artifact_count(db, agent_id),
        0,
        "Finalize clears the queue with the tombstone"
    );

    host.create_public_named_agent_with_name(
        agent_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await?;
    write_agent_home_file(&host, agent_id, relative, "new generation")?;
    let rebuilt = host.agent_storage(agent_id)?.data_dir().join(relative);
    // The previously listed item is stale: processing it must not unlink or
    // re-fence the rebuilt generation's file.
    host.unlink_pending_artifact(&stale).await;
    assert_eq!(fs::read_to_string(&rebuilt)?, "new generation");
    assert_eq!(pending_artifact_count(db, agent_id), 0);
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn explicit_archive_omits_pending_artifacts_and_queue_rows() -> Result<()> {
    use flate2::read::GzDecoder;
    use std::io::Read;
    use tar::Archive as TarArchive;

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let agent_id = "archive-pending-agent";
    owned_deletion_test_agent(&host, agent_id)?;
    write_agent_home_file(&host, agent_id, "work/keep.txt", "kept")?;
    let relative = "task-output/gone.log";
    write_agent_home_file(&host, agent_id, relative, "logically deleted")?;
    queue_pending_artifact(&host, agent_id, relative)?;
    let other_id = host.config().default_agent_id.clone();
    write_agent_home_file(&host, &other_id, relative, "other agent")?;
    let incarnation = host.active_agent_identity(agent_id)?.incarnation;
    db.transaction(|tx| {
        seed_stale_dispatch_order(tx, agent_id)?;
        seed_queue_dispositions(tx, agent_id, incarnation)
    })?;

    let (_, job, created) = host
        .begin_public_agent_deletion_with_archive(agent_id, false, "operator", true)
        .await?;
    assert!(created);
    host.execute_deletion_job(job).await?;
    let completed = db
        .agent_deletions()
        .latest_for_agent(agent_id)?
        .expect("deletion job");
    assert_eq!(completed.status, AgentDeletionStatus::Completed);

    let archive_path = completed.archive_path.clone().expect("explicit archive path");
    let mut names = Vec::new();
    let mut history = String::new();
    let mut archive = TarArchive::new(GzDecoder::new(fs::File::open(&archive_path)?));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry.header().path()?.display().to_string();
        if name == "runtime-history.json" {
            entry.read_to_string(&mut history)?;
        }
        names.push(name);
    }
    assert!(
        names.iter().any(|name| name == "agent-home/work/keep.txt"),
        "surviving file must be archived: {names:?}"
    );
    assert!(
        !names.iter().any(|name| name.contains(relative)),
        "pending-marked path must be omitted from agent-home: {names:?}"
    );
    let history: serde_json::Value = serde_json::from_str(&history)?;
    let tables = history["tables"].as_object().expect("runtime history tables");
    for table in [
        "pending_artifact_deletions",
        "queue_dispatch_order",
        "queue_injection_requests",
        "queue_message_dispositions",
    ] {
        assert!(!tables.contains_key(table), "archive must not export {table}");
    }
    let audit = tables.get("audit_events").expect("audit stays exportable").to_string();
    assert!(audit.contains("queue.message_degraded"), "{audit}");
    assert!(audit.contains("queue.message_dead_lettered"), "{audit}");
    assert_eq!(
        pending_artifact_count(db, agent_id),
        0,
        "Finalize clears the queue with the tombstone"
    );
    assert!(
        fs::read(host.agent_storage(&other_id)?.data_dir().join(relative)).is_ok(),
        "another agent's same-name file must be untouched"
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn home_linked_checkout_and_failed_completed_cleanup_repair_park_for_attention() -> Result<()>
{
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config)?;
    host.default_runtime().await?;

    // 1. A `.git` file inside `tmp/` (possible linked checkout) must park in
    //    `NeedsAttention` on the first `Home` failure rather than retrying 50x.
    let home_blocked_id = "home-linked-checkout-parks";
    host.create_public_named_agent_with_name(
        home_blocked_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await?;
    let tmp_checkout = host.agent_data_dir(home_blocked_id).join("tmp/linked");
    fs::create_dir_all(&tmp_checkout)?;
    fs::write(tmp_checkout.join(".git"), "gitdir: /tmp/external-gitdir\n")?;

    let (_, job, _) = host
        .begin_public_agent_deletion(home_blocked_id, false, "test")
        .await?;
    let err = host.execute_deletion_job(job).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("possible linked checkout"),
        "{err:#}"
    );
    let parked_home = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(home_blocked_id)?
        .expect("parked home deletion job");
    assert_eq!(parked_home.phase, AgentDeletionPhase::Home);
    assert_eq!(parked_home.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(parked_home.attempts, 1);

    // 2. An unverified Completed `CleanupRepair` job whose private-history
    //    verification still fails must park in `NeedsAttention` instead of
    //    staying `Completed` without `residue_verified_at` and re-scanning forever.
    let repair_id = "completed-repair-residue-parks";
    host.create_public_named_agent_with_name(
        repair_id,
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await?;
    let (_, initial_job, _) = host
        .begin_public_agent_deletion(repair_id, false, "test")
        .await?;
    host.execute_deletion_job(initial_job).await?;
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(repair_id))?;
    let scan_created = host.scan_legacy_deletion_residue_batch().await?;
    assert_eq!(scan_created.created, 1);
    let repair_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(repair_id)?
        .expect("cleanup repair job");
    assert_eq!(repair_job.mode, AgentDeletionMode::CleanupRepair);
    host.execute_deletion_job(repair_job).await?;

    // Re-inject residue before the marker-less Completed `CleanupRepair` is
    // verified by the residue scanner.
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&AgentBootstrapRecord::legacy_ready(repair_id))?;
    while host
        .scan_legacy_deletion_residue_batch()
        .await?
        .cursor
        .is_some()
    {}
    let _ = host.scan_legacy_deletion_residue_batch().await?;
    let parked_repair = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(repair_id)?
        .expect("parked cleanup repair job");
    assert_eq!(parked_repair.status, AgentDeletionStatus::NeedsAttention);
    Ok(())
}
