use std::{collections::BTreeMap, path::Path};

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::domain::execution_protocol::{
    self, AdmitExecution, ExecutionAttempt, ExecutionBinding, ExecutionOutcomeRecord,
    ExecutionProtocolState, ExecutionTransition, InterruptExecution, SettleExecution,
    WorkItemExecutionRecord, WorkItemExecutionState,
};

const FIXTURE_SCHEMA: &str = r#"
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS execution_fixture_partitions (
  agent_id TEXT PRIMARY KEY,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS execution_fixture_work_items (
  agent_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  source_revision INTEGER NOT NULL CHECK (source_revision > 0),
  generation INTEGER NOT NULL CHECK (generation >= 0),
  lifecycle_state TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, work_item_id)
);

CREATE TABLE IF NOT EXISTS execution_fixture_attempts (
  agent_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL,
  lifecycle_state TEXT NOT NULL,
  source_identity TEXT NOT NULL,
  source_generation INTEGER NOT NULL CHECK (source_generation >= 0),
  recovery_of_attempt_id TEXT,
  terminal_outcome_id TEXT,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, attempt_id),
  UNIQUE (agent_id, terminal_outcome_id)
);

CREATE UNIQUE INDEX IF NOT EXISTS execution_fixture_one_open_attempt
  ON execution_fixture_attempts(agent_id)
  WHERE lifecycle_state = 'open';

CREATE TABLE IF NOT EXISTS execution_fixture_outcomes (
  agent_id TEXT NOT NULL,
  outcome_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, outcome_id),
  UNIQUE (agent_id, attempt_id),
  FOREIGN KEY (agent_id, attempt_id)
    REFERENCES execution_fixture_attempts(agent_id, attempt_id)
);

CREATE TABLE IF NOT EXISTS execution_fixture_command_results (
  agent_id TEXT NOT NULL,
  command_kind TEXT NOT NULL,
  command_identity TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  result_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, command_kind, command_identity)
);
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FixtureFaultPoint {
    AfterStateWrites,
    BeforeCommit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FixtureCommandResult {
    references: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FixtureCommit {
    applied: bool,
    replayed: bool,
    transition: ExecutionTransition,
}

struct ExecutionProtocolFixtureRepository {
    connection: Connection,
}

impl ExecutionProtocolFixtureRepository {
    fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.execute_batch(FIXTURE_SCHEMA)?;
        Ok(Self { connection })
    }

    fn initialize(&mut self, state: &ExecutionProtocolState) -> Result<()> {
        execution_protocol::assert_invariants(state)
            .map_err(|error| anyhow!("invalid execution fixture state: {error}"))?;
        let transaction = self.connection.transaction()?;
        let exists: bool = transaction.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM execution_fixture_partitions WHERE agent_id = ?1
             )",
            [&state.agent_id],
            |row| row.get(0),
        )?;
        if exists {
            bail!(
                "execution fixture partition for agent {} already exists",
                state.agent_id
            );
        }
        persist_state(&transaction, state)?;
        transaction.commit()?;
        Ok(())
    }

    fn load(&mut self, agent_id: &str) -> Result<ExecutionProtocolState> {
        let transaction = self.connection.transaction()?;
        let state = load_state(&transaction, agent_id)?;
        transaction.commit()?;
        Ok(state)
    }

    fn admit(
        &mut self,
        agent_id: &str,
        command: &AdmitExecution,
        fault: Option<FixtureFaultPoint>,
    ) -> Result<FixtureCommit> {
        self.commit(
            agent_id,
            "admit_execution",
            &command.attempt.attempt_id,
            command,
            fault,
            |state| execution_protocol::admit_execution(state, command),
        )
    }

    fn settle(
        &mut self,
        agent_id: &str,
        command: &SettleExecution,
        fault: Option<FixtureFaultPoint>,
    ) -> Result<FixtureCommit> {
        self.commit(
            agent_id,
            "settle_execution",
            &command.outcome.outcome_id,
            command,
            fault,
            |state| execution_protocol::settle_execution(state, command),
        )
    }

    fn interrupt(
        &mut self,
        agent_id: &str,
        command: &InterruptExecution,
        fault: Option<FixtureFaultPoint>,
    ) -> Result<FixtureCommit> {
        self.commit(
            agent_id,
            "interrupt_execution",
            &command.outcome_id,
            command,
            fault,
            |state| execution_protocol::interrupt_execution(state, command),
        )
    }

    fn commit<T: Serialize>(
        &mut self,
        agent_id: &str,
        command_kind: &str,
        command_identity: &str,
        command: &T,
        fault: Option<FixtureFaultPoint>,
        reduce: impl FnOnce(&ExecutionProtocolState) -> Result<ExecutionTransition, String>,
    ) -> Result<FixtureCommit> {
        let payload_hash = format!("{:x}", Sha256::digest(serde_json::to_vec(command)?));
        let transaction = self.connection.transaction()?;
        if let Some((stored_hash, result_json)) = transaction
            .query_row(
                "SELECT payload_hash, result_json
                 FROM execution_fixture_command_results
                 WHERE agent_id = ?1
                   AND command_kind = ?2
                   AND command_identity = ?3",
                params![agent_id, command_kind, command_identity],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        {
            if stored_hash != payload_hash {
                bail!(
                    "execution fixture command identity conflict for {command_kind} {command_identity}"
                );
            }
            let result: FixtureCommandResult = serde_json::from_str(&result_json)?;
            let state = load_state(&transaction, agent_id)?;
            transaction.commit()?;
            return Ok(FixtureCommit {
                applied: false,
                replayed: true,
                transition: ExecutionTransition {
                    state,
                    references: result.references,
                },
            });
        }

        let state = load_state(&transaction, agent_id)?;
        let transition = reduce(&state)
            .map_err(|error| anyhow!("execution fixture command rejected: {error}"))?;
        persist_state(&transaction, &transition.state)?;
        inject_fixture_fault(fault, FixtureFaultPoint::AfterStateWrites)?;
        let result = FixtureCommandResult {
            references: transition.references.clone(),
        };
        transaction.execute(
            "INSERT INTO execution_fixture_command_results (
               agent_id, command_kind, command_identity,
               payload_hash, result_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                agent_id,
                command_kind,
                command_identity,
                payload_hash,
                serde_json::to_string(&result)?,
                Utc::now().to_rfc3339(),
            ],
        )?;
        inject_fixture_fault(fault, FixtureFaultPoint::BeforeCommit)?;
        transaction.commit()?;
        Ok(FixtureCommit {
            applied: true,
            replayed: false,
            transition,
        })
    }
}

fn inject_fixture_fault(
    configured: Option<FixtureFaultPoint>,
    current: FixtureFaultPoint,
) -> Result<()> {
    if configured == Some(current) {
        bail!("injected execution fixture fault at {current:?}");
    }
    Ok(())
}

fn persist_state(tx: &Transaction<'_>, state: &ExecutionProtocolState) -> Result<()> {
    execution_protocol::assert_invariants(state)
        .map_err(|error| anyhow!("invalid execution fixture state: {error}"))?;
    tx.execute(
        "INSERT INTO execution_fixture_partitions (agent_id, updated_at)
         VALUES (?1, ?2)
         ON CONFLICT(agent_id) DO UPDATE SET updated_at = excluded.updated_at",
        params![state.agent_id, Utc::now().to_rfc3339()],
    )?;
    tx.execute(
        "DELETE FROM execution_fixture_outcomes WHERE agent_id = ?1",
        [&state.agent_id],
    )?;
    tx.execute(
        "DELETE FROM execution_fixture_attempts WHERE agent_id = ?1",
        [&state.agent_id],
    )?;
    tx.execute(
        "DELETE FROM execution_fixture_work_items WHERE agent_id = ?1",
        [&state.agent_id],
    )?;

    for (work_item_id, work_record) in &state.work_items {
        tx.execute(
            "INSERT INTO execution_fixture_work_items (
               agent_id, work_item_id, source_revision, generation,
               lifecycle_state, payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                state.agent_id,
                work_item_id,
                to_i64(work_record.source_revision)?,
                to_i64(work_record.generation())?,
                work_item_state_token(&work_record.state),
                serde_json::to_string(work_record)?,
            ],
        )?;
    }
    for attempt in state.attempts.values() {
        tx.execute(
            "INSERT INTO execution_fixture_attempts (
               agent_id, attempt_id, lifecycle_state,
               source_identity, source_generation, recovery_of_attempt_id,
               terminal_outcome_id, payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                state.agent_id,
                attempt.attempt_id,
                enum_token(&attempt.state)?,
                serde_json::to_string(&attempt.source.identity)?,
                to_i64(attempt.source.generation)?,
                attempt.recovery_of_attempt_id,
                attempt.terminal_outcome_id,
                serde_json::to_string(attempt)?,
            ],
        )?;
    }
    for outcome in state.outcomes.values() {
        tx.execute(
            "INSERT INTO execution_fixture_outcomes (
               agent_id, outcome_id, attempt_id, payload_json
             ) VALUES (?1, ?2, ?3, ?4)",
            params![
                state.agent_id,
                outcome.outcome_id,
                outcome.attempt_id,
                serde_json::to_string(outcome)?,
            ],
        )?;
    }
    Ok(())
}

fn load_state(tx: &Transaction<'_>, agent_id: &str) -> Result<ExecutionProtocolState> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM execution_fixture_partitions WHERE agent_id = ?1
         )",
        [agent_id],
        |row| row.get(0),
    )?;
    if !exists {
        bail!("execution fixture partition for agent {agent_id} is not initialized");
    }
    let state = ExecutionProtocolState {
        agent_id: agent_id.to_owned(),
        attempts: load_payload_map(
            tx,
            "SELECT attempt_id, payload_json
             FROM execution_fixture_attempts
             WHERE agent_id = ?1",
            agent_id,
        )?,
        work_items: load_payload_map(
            tx,
            "SELECT work_item_id, payload_json
             FROM execution_fixture_work_items
             WHERE agent_id = ?1",
            agent_id,
        )?,
        outcomes: load_payload_map(
            tx,
            "SELECT outcome_id, payload_json
             FROM execution_fixture_outcomes
             WHERE agent_id = ?1",
            agent_id,
        )?,
    };
    execution_protocol::assert_invariants(&state)
        .map_err(|error| anyhow!("stored execution fixture state is invalid: {error}"))?;
    Ok(state)
}

fn load_payload_map<T: DeserializeOwned>(
    tx: &Transaction<'_>,
    sql: &str,
    agent_id: &str,
) -> Result<BTreeMap<String, T>> {
    let mut statement = tx.prepare(sql)?;
    let result: Result<BTreeMap<String, T>> = statement
        .query_map([agent_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .map(|row| {
            let (id, payload) = row?;
            let value = serde_json::from_str(&payload)
                .with_context(|| format!("decoding execution fixture record {id}"))?;
            Ok((id, value))
        })
        .collect();
    result
}

fn enum_token<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_value(value)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("execution fixture enum did not serialize to a string"))
}

fn work_item_state_token(state: &WorkItemExecutionState) -> &'static str {
    match state {
        WorkItemExecutionState::Runnable { .. } => "runnable",
        WorkItemExecutionState::Waiting { .. } => "waiting",
        WorkItemExecutionState::Paused { .. } => "paused",
        WorkItemExecutionState::Terminal { .. } => "terminal",
    }
}

fn to_i64(value: u64) -> Result<i64> {
    i64::try_from(value).context("execution fixture generation exceeds SQLite INTEGER")
}

#[cfg(test)]
mod tests;
