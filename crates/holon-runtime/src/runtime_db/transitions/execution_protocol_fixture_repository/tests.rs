use super::*;
use crate::domain::execution_protocol::{
    AdmittedFences, ExecutionAttemptState, ExecutionOrigin, ExecutionPriority, ExecutionProvenance,
    ExecutionSource, ExecutionSourceIdentity, ExecutionTrust,
};

fn work_item_record(state: WorkItemExecutionState) -> WorkItemExecutionRecord {
    WorkItemExecutionRecord {
        source_revision: state.generation(),
        state,
    }
}

fn fixture_attempt(
    id: &str,
    source_revision: u64,
    work_item_generation: u64,
    recovery_of: Option<&str>,
) -> ExecutionAttempt {
    ExecutionAttempt {
        input_projection: None,
        attempt_id: id.into(),
        agent_id: "agent-a".into(),
        source_message_id: Some(format!("message:{id}")),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::WorkItemContinuation {
                work_item_id: "work-a".into(),
            },
            generation: source_revision,
        },
        binding: ExecutionBinding::WorkItem {
            work_item_id: "work-a".into(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::System,
            trust: ExecutionTrust::RuntimeInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision,
            work_item_source_revision: Some(source_revision),
            work_item_generation: Some(work_item_generation),
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Open,
        run_id: None,
        turn_id: None,
        recovery_of_attempt_id: recovery_of.map(str::to_owned),
        terminal_outcome_id: None,
        admitted_at: format!("2026-08-01T00:0{work_item_generation}:00Z"),
        terminal_at: None,
    }
}

fn fixture_state() -> ExecutionProtocolState {
    let mut state = ExecutionProtocolState::empty("agent-a");
    state.work_items.insert(
        "work-a".into(),
        work_item_record(WorkItemExecutionState::Runnable {
            generation: 1,
            recovery_ref: None,
        }),
    );
    state
}

#[test]
fn fixture_restart_interrupts_attempt_and_allows_second_attempt() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("execution-fixture.sqlite");
    {
        let mut repository = ExecutionProtocolFixtureRepository::open(&path)?;
        repository.initialize(&fixture_state())?;
        repository.admit(
            "agent-a",
            &AdmitExecution {
                attempt: fixture_attempt("attempt-1", 1, 1, None),
            },
            None,
        )?;
        repository.interrupt(
            "agent-a",
            &InterruptExecution {
                attempt_id: "attempt-1".into(),
                outcome_id: "outcome-1".into(),
                reason: "runtime_restart".into(),
                interrupted_at: "2026-08-01T00:02:00Z".into(),
            },
            None,
        )?;
    }

    let mut reopened = ExecutionProtocolFixtureRepository::open(&path)?;
    let recovered = reopened.load("agent-a")?;
    assert!(recovered.open_attempt().is_none());
    let admitted = reopened.admit(
        "agent-a",
        &AdmitExecution {
            attempt: fixture_attempt("attempt-2", 1, 2, Some("attempt-1")),
        },
        None,
    )?;
    assert_eq!(
        admitted
            .transition
            .state
            .open_attempt()
            .map(|attempt| attempt.attempt_id.as_str()),
        Some("attempt-2")
    );
    Ok(())
}

#[test]
fn fixture_command_is_idempotent_and_conflicting_payload_is_rejected() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("execution-fixture.sqlite");
    let mut repository = ExecutionProtocolFixtureRepository::open(&path)?;
    repository.initialize(&fixture_state())?;
    let command = AdmitExecution {
        attempt: fixture_attempt("attempt-1", 1, 1, None),
    };
    assert!(repository.admit("agent-a", &command, None)?.applied);
    assert!(repository.admit("agent-a", &command, None)?.replayed);

    let mut conflicting = command;
    conflicting.attempt.provenance.priority = ExecutionPriority::Interject;
    assert!(repository
        .admit("agent-a", &conflicting, None)
        .unwrap_err()
        .to_string()
        .contains("identity conflict"));
    Ok(())
}

#[test]
fn fixture_fault_rolls_back_state_and_command_result() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("execution-fixture.sqlite");
    let mut repository = ExecutionProtocolFixtureRepository::open(&path)?;
    let initial = fixture_state();
    repository.initialize(&initial)?;
    let command = AdmitExecution {
        attempt: fixture_attempt("attempt-1", 1, 1, None),
    };
    assert!(repository
        .admit("agent-a", &command, Some(FixtureFaultPoint::BeforeCommit),)
        .is_err());
    assert_eq!(repository.load("agent-a")?, initial);
    assert!(repository.admit("agent-a", &command, None)?.applied);
    Ok(())
}

#[test]
fn fixture_settlement_persists_terminal_outcome() -> Result<()> {
    use crate::domain::execution_protocol::{ExecutionOutcome, WorkItemOutcome};

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("execution-fixture.sqlite");
    let mut repository = ExecutionProtocolFixtureRepository::open(&path)?;
    repository.initialize(&fixture_state())?;
    repository.admit(
        "agent-a",
        &AdmitExecution {
            attempt: fixture_attempt("attempt-1", 1, 1, None),
        },
        None,
    )?;
    let commit = repository.settle(
        "agent-a",
        &SettleExecution {
            outcome: ExecutionOutcomeRecord {
                outcome_id: "outcome-1".into(),
                attempt_id: "attempt-1".into(),
                outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Complete {
                    completion: "brief-1".into(),
                }),
                created_at: "2026-08-01T00:02:00Z".into(),
            },
        },
        None,
    )?;
    assert!(matches!(
        commit.transition.state.work_items["work-a"].state,
        WorkItemExecutionState::Terminal { .. }
    ));
    Ok(())
}

#[test]
fn fixture_full_crash_recovery_lifecycle_through_persistence() -> Result<()> {
    use crate::domain::execution_protocol::{
        AdmittedFences, CommandResult, ExecutionBinding, ExecutionOutcome, ExecutionProvenance,
        ExecutionSource, ExecutionSourceIdentity, WorkItemOutcome,
    };

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("execution-fixture-lifecycle.sqlite");

    // Phase 1: admit a WorkItem attempt, then crash (interrupt)
    {
        let mut repository = ExecutionProtocolFixtureRepository::open(&path)?;
        repository.initialize(&fixture_state())?;
        repository.admit(
            "agent-a",
            &AdmitExecution {
                attempt: fixture_attempt("attempt-1", 1, 1, None),
            },
            None,
        )?;
        repository.interrupt(
            "agent-a",
            &InterruptExecution {
                attempt_id: "attempt-1".into(),
                outcome_id: "outcome-1".into(),
                reason: "process_crash".into(),
                interrupted_at: "2026-08-01T00:01:00Z".into(),
            },
            None,
        )?;
    }

    // Phase 2: reopen, verify state, run recovery command, then resume WorkItem
    let mut reopened = ExecutionProtocolFixtureRepository::open(&path)?;
    let recovered = reopened.load("agent-a")?;
    assert!(recovered.open_attempt().is_none());
    assert!(matches!(
        recovered.attempts["attempt-1"].state,
        crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
    ));

    // Recovery command: RuntimeRecovery → Command
    let recovery_attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: "recovery-1".into(),
        agent_id: "agent-a".into(),
        source_message_id: None,
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::RuntimeRecovery {
                recovery_id: "bootstrap-recovery".into(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::Command,
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::RuntimeRecovery,
            trust: ExecutionTrust::RuntimeInstruction,
            priority: ExecutionPriority::Background,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: crate::domain::execution_protocol::ExecutionAttemptState::Open,
        run_id: None,
        turn_id: None,
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: "2026-08-01T00:02:00Z".into(),
        terminal_at: None,
    };
    reopened.admit(
        "agent-a",
        &AdmitExecution {
            attempt: recovery_attempt,
        },
        None,
    )?;
    let recovery_settled = reopened.settle(
        "agent-a",
        &SettleExecution {
            outcome: ExecutionOutcomeRecord {
                outcome_id: "recovery-outcome-1".into(),
                attempt_id: "recovery-1".into(),
                outcome: ExecutionOutcome::Command(CommandResult::Applied {
                    references: vec!["recovered:attempt-1".into()],
                }),
                created_at: "2026-08-01T00:03:00Z".into(),
            },
        },
        None,
    )?;
    assert!(recovery_settled.transition.state.open_attempt().is_none());

    // Phase 3: resume WorkItem from interrupted state
    let resumed = reopened.admit(
        "agent-a",
        &AdmitExecution {
            attempt: fixture_attempt("attempt-2", 1, 2, Some("attempt-1")),
        },
        None,
    )?;
    assert_eq!(
        resumed
            .transition
            .state
            .open_attempt()
            .map(|a| a.attempt_id.as_str()),
        Some("attempt-2")
    );

    // Phase 4: settle the resumed WorkItem attempt
    let final_settled = reopened.settle(
        "agent-a",
        &SettleExecution {
            outcome: ExecutionOutcomeRecord {
                outcome_id: "outcome-2".into(),
                attempt_id: "attempt-2".into(),
                outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Complete {
                    completion: "brief-done".into(),
                }),
                created_at: "2026-08-01T00:04:00Z".into(),
            },
        },
        None,
    )?;
    assert!(matches!(
        final_settled.transition.state.work_items["work-a"].state,
        WorkItemExecutionState::Terminal { .. }
    ));
    assert!(final_settled.transition.state.open_attempt().is_none());
    Ok(())
}
