//! Memory lookup observes only the original incarnation's existing State.
use super::*;
use crate::{runtime_db::dispatch_memory::DispatchMemoryBinding, types::AgentState};

/// This observes availability only. It neither prepares Task nor grants Ready.
pub(crate) fn load_task_stop_phase_memory_binding_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: Option<&AgentState>,
) -> Result<Option<DispatchMemoryBinding>> {
    if phase::observe_original_task_stop_state_tx(tx, scope)?.is_some() {
        return Ok(None);
    }
    // Cold metadata preparation is finite and does not install a runtime/root.
    let cold_state;
    let state = match published_state {
        Some(state) => state,
        None => {
            let payload: String = tx.query_row(
                "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                [&scope.agent_id],
                |r| r.get(0),
            )?;
            cold_state = serde_json::from_str::<AgentState>(&payload)?;
            ensure!(
                cold_state.id == scope.agent_id,
                "Stop Memory cold State scope differs"
            );
            &cold_state
        }
    };
    super::super::dispatch_memory::load_dispatch_memory_binding_tx(tx, scope, state)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        runtime_db::{
            evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
            RuntimeDb,
        },
        types::{
            AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        },
    };
    #[test]
    fn no_state_or_retired_memory_does_not_follow_the_old_published_turn() -> Result<()> {
        let home = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.lock"),
        )?;
        let scope = InputEvidenceScope {
            agent_id: "stop-memory-owner".into(),
            identity_incarnation: 1,
        };
        let mut identity = AgentIdentityRecord::new(
            &scope.agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        let mut old = AgentState::new(&scope.agent_id);
        old.current_turn_id = Some("old-turn-must-not-be-read".into());
        db.transaction(|tx| {
            upsert_agent_identity_tx(tx, &identity)?;
            // A stale published Turn must not make a missing original State an error.
            assert!(load_task_stop_phase_memory_binding_tx(tx, &scope, Some(&old))?.is_none());
            Ok(())
        })?;
        identity.incarnation = 2;
        db.transaction(|tx| {
            upsert_agent_identity_tx(tx, &identity)?;
            upsert_agent_state_tx(tx, &AgentState::new(&scope.agent_id))?;
            tx.execute(
                "UPDATE agent_states SET payload_json='{broken successor' WHERE agent_id=?1",
                [&scope.agent_id],
            )?;
            assert!(load_task_stop_phase_memory_binding_tx(tx, &scope, Some(&old))?.is_none());
            Ok(())
        })?;
        Ok(())
    }
    #[test]
    fn cold_original_state_memory_lookup_does_not_prepare_task_or_publish_a_runtime() -> Result<()>
    {
        let home = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.lock"),
        )?;
        let scope = InputEvidenceScope {
            agent_id: "stop-memory-cold".into(),
            identity_incarnation: 1,
        };
        db.transaction(|tx| {
            let identity = AgentIdentityRecord::new(
                &scope.agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            upsert_agent_identity_tx(tx, &identity)?;
            upsert_agent_state_tx(tx, &AgentState::new(&scope.agent_id))?;
            tx.execute(
                "ALTER TABLE task_domain_current RENAME TO forbidden_task_preparation",
                [],
            )?;
            assert!(load_task_stop_phase_memory_binding_tx(tx, &scope, None)?.is_none());
            Ok(())
        })?;
        Ok(())
    }
    #[test]
    fn mismatched_normalized_run_is_rejected_before_canonical_state_tuple_decode() -> Result<()> {
        let home = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.lock"),
        )?;
        let scope = InputEvidenceScope {
            agent_id: "stop-memory-normalized".into(),
            identity_incarnation: 1,
        };
        let mut state = AgentState::new(&scope.agent_id);
        state.current_turn_id = Some("original-turn".into());
        state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
            activation_id: None,
            admission_provenance: None,
            source_message_id: "original-message".into(),
            turn_id: "original-turn".into(),
            owner: None,
            work_item_id: None,
            claimed_work_revision: None,
        });
        db.transaction(|tx| {
            let identity = AgentIdentityRecord::new(
                &scope.agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            upsert_agent_identity_tx(tx, &identity)?;
            upsert_agent_state_tx(tx, &state)?;
            tx.execute(
                "UPDATE agent_states SET current_run_id=?1 WHERE agent_id=?2",
                params!["x".repeat(8192), scope.agent_id],
            )?;
            let error = load_task_stop_phase_memory_binding_tx(tx, &scope, Some(&state))
                .err()
                .context("mismatched normalized run accepted")?;
            ensure!(
                format!("{error:#}")
                    .contains("memory binding differs from canonical current State"),
                "{error:#}"
            );
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn corrupt_identity_is_rejected_before_memory_json_decode() -> Result<()> {
        let home = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.lock"),
        )?;
        let scope = InputEvidenceScope {
            agent_id: "stop-memory-budget".into(),
            identity_incarnation: 1,
        };
        db.transaction(|tx| {
            let identity = AgentIdentityRecord::new(
                &scope.agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            upsert_agent_identity_tx(tx, &identity)?;
            tx.execute(
                "UPDATE agent_identities SET payload_json=?1 WHERE agent_id=?2",
                params!["{".repeat(8192), scope.agent_id],
            )?;
            let error = load_task_stop_phase_memory_binding_tx(
                tx,
                &scope,
                Some(&AgentState::new(&scope.agent_id)),
            )
            .err()
            .context("corrupt identity accepted")?;
            ensure!(format!("{error:#}").contains("malformed JSON"), "{error:#}");
            Ok(())
        })?;
        Ok(())
    }
}
