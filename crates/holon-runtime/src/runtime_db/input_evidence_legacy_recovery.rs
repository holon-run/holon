//! Shared startup seed identity for Task and Scheduling maintenance, plus
//! historical InputEvidence overlay verification for migrations.
use super::*;
use crate::domain::execution_protocol::ExecutionAttempt;
use crate::runtime_db::{RuntimeDb, RuntimeDbLock};
use std::path::{Path, PathBuf};
use tokio::sync::MutexGuard;

/// Host checks never-activated/no active, temporary or draining runtimes before
/// minting. Both borrows keep this capability inside the protected handoff.
pub(crate) struct ExclusiveStartupInputRecovery<'a> {
    database: PathBuf,
    _lease: &'a RuntimeDbLock,
    _handoff: &'a MutexGuard<'a, ()>,
}
impl<'a> ExclusiveStartupInputRecovery<'a> {
    pub(crate) fn for_pre_activation_host(
        db: &RuntimeDb,
        lease: &'a RuntimeDbLock,
        expected_maintenance_path: &Path,
        handoff: &'a MutexGuard<'a, ()>,
    ) -> Result<Self> {
        ensure!(
            lease.path() == expected_maintenance_path,
            "input startup maintenance lease mismatch"
        );
        Ok(Self {
            database: db.path().to_owned(),
            _lease: lease,
            _handoff: handoff,
        })
    }
    /// Borrowed lease/handoff plus the actual main database, never an agent ID.
    pub(crate) fn validate_transaction(&self, tx: &Transaction<'_>) -> Result<()> {
        let file: String = tx.query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            !file.is_empty()
                && std::fs::canonicalize(file)? == std::fs::canonicalize(&self.database)?,
            "input startup capability transaction database mismatch"
        );
        Ok(())
    }
    pub(crate) fn validate_database(&self, db: &RuntimeDb) -> Result<()> {
        ensure!(
            self.database == db.path(),
            "input startup capability database mismatch"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub(crate) struct LegacySeedRecoveryScope {
    pub agent_id: String,
    pub seed_id: String,
    pub boundary_id: String,
    pub source_kind: String,
}
#[derive(Debug, thiserror::Error)]
#[error("startup recovery has no explicit fixed seed for {0}")]
pub(crate) struct NeedsLegacyRecoveryPreparation(pub String);

/// Durable namespace facts only. Task and Scheduling check their own fixed
/// evidence under the exclusive capability; this is not InputEvidence authority.
pub(crate) fn legacy_seed_recovery_scope_tx(
    tx: &Transaction<'_>,
    agent: &str,
) -> Result<LegacySeedRecoveryScope> {
    let row:Option<(String,String,String,Option<i64>)>=tx.query_row(
        "SELECT seed_id,boundary_id,source_kind,identity_incarnation FROM episode_continuity_seeds WHERE agent_id=?1 AND policy_version=1",
        [agent],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let (seed, boundary, source, inc) =
        row.ok_or_else(|| NeedsLegacyRecoveryPreparation(agent.into()))?;
    ensure!(
        inc.is_none() && matches!(source.as_str(), "upgrade_unbound" | "legacy_state_import"),
        "legacy startup seed is not an explicit unbound source"
    );
    let current:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id=?1) OR EXISTS(SELECT 1 FROM agent_episode_continuity WHERE agent_id=?1)",[agent],|r|r.get(0))?;
    ensure!(
        !current,
        "legacy startup seed already has an identity or binding"
    );
    let actual_boundary: String = tx.query_row(
        "SELECT value FROM runtime_metadata WHERE key='episode_continuity/v1/upgrade_boundary'",
        [],
        |r| r.get(0),
    )?;
    ensure!(
        boundary == actual_boundary,
        "legacy startup fixed boundary mismatch"
    );
    Ok(LegacySeedRecoveryScope {
        agent_id: agent.into(),
        seed_id: seed,
        boundary_id: boundary,
        source_kind: source,
    })
}
/// Verify persisted pre-cutover proof while translating historical schemas.
/// Neither a live reader nor a startup writer may consult this overlay.
pub(in crate::runtime_db) fn validate_seed_overlay_on(
    tx: &Transaction<'_>,
    seed: &str,
    key: &Key,
) -> Result<()> {
    let row:Option<(String,Option<String>,Option<String>,Option<String>,Option<String>)>=tx.query_row("SELECT origin_kind,origin_attempt_id,command_kind,command_identity,command_hash FROM input_evidence_seed_recovery_current WHERE seed_id=?1 AND family=?2 AND record_id=?3",params![seed,key.family.as_str(),key.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
    let Some((origin, attempt, kind, identity, hash)) = row else {
        return Ok(());
    };
    let fixed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM input_evidence_eligibility WHERE seed_id=?1 AND family=?2 AND record_id=?3)",params![seed,key.family.as_str(),key.id],|r|r.get(0))?;
    if origin == "fixed_member" {
        ensure!(fixed, "legacy overlay has no immutable membership");
        return Ok(());
    }
    if origin == "maintenance_created" {
        ensure!(!fixed, "fallback created origin overwrote fixed membership");
        return validate_legacy_origin_on(tx, seed, key);
    }
    ensure!(
        origin == "recovery_created" && key.family == Family::Outcome && !fixed,
        "invalid legacy recovery-created origin"
    );
    let attempt = attempt.context("legacy recovery predecessor missing")?;
    let eligible:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM input_evidence_eligibility WHERE seed_id=?1 AND family='attempt' AND record_id=?2)",params![seed,attempt],|r|r.get(0))?;
    ensure!(
        eligible,
        "legacy recovery predecessor is not fixed eligible"
    );
    let actual:Option<String>=tx.query_row("SELECT c.payload_hash FROM execution_protocol_command_results c JOIN episode_continuity_seeds s ON s.agent_id=c.agent_id WHERE s.seed_id=?1 AND c.command_kind=?2 AND c.command_identity=?3",params![seed,kind.context("legacy recovery command kind missing")?,identity.context("legacy recovery command id missing")?],|r|r.get(0)).optional()?;
    ensure!(
        actual == hash && actual.is_some(),
        "legacy recovery origin witness no longer matches"
    );
    Ok(())
}

/// Historical schema only: decoded by the upgrade verifier, never persisted
/// by the live fallback.
#[derive(Deserialize)]
struct FallbackOrigin {
    seed_id: String,
    boundary_id: String,
    source_kind: String,
    fixed_roots: BTreeSet<Key>,
    key: Key,
    recovery_message_id: String,
    predecessor: Option<ExecutionAttempt>,
}

/// Validate persisted pre-cutover origin evidence for historical migrations.
fn validate_legacy_origin_on(tx: &Transaction<'_>, seed: &str, key: &Key) -> Result<()> {
    let json:String=tx.query_row("SELECT maintenance_proof_json FROM input_evidence_seed_recovery_current WHERE seed_id=?1 AND family=?2 AND record_id=?3",params![seed,key.family.as_str(),key.id],|r|r.get(0))?;

    let origin: FallbackOrigin = serde_json::from_str(&json)?;
    ensure!(
        origin.seed_id == seed && origin.key == *key && !origin.fixed_roots.is_empty(),
        "fallback origin namespace differs"
    );
    let (agent, boundary, source): (String, String, String) = tx.query_row(
        "SELECT agent_id,boundary_id,source_kind FROM episode_continuity_seeds WHERE seed_id=?1",
        [seed],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        boundary == origin.boundary_id && source == origin.source_kind,
        "fallback fixed seed changed"
    );
    let mut bounded = BTreeSet::new();
    let mut bytes = 0;
    extend_metadata_selection(&mut bounded, &mut bytes, origin.fixed_roots.iter().cloned())?;
    for root in &origin.fixed_roots {
        let fixed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM input_evidence_eligibility WHERE seed_id=?1 AND family=?2 AND record_id=?3)",params![seed,root.family.as_str(),root.id],|r|r.get(0))?;
        ensure!(
            fixed,
            "fallback provenance is not immutable fixed membership"
        );
    }
    match key.family {
        Family::Outcome => {
            let before = origin
                .predecessor
                .context("fallback Outcome predecessor missing")?;
            ensure!(
                origin
                    .fixed_roots
                    .contains(&Key::new(Family::Attempt, &before.attempt_id))
                    && before.source_message_id.as_ref().is_some_and(|id| origin
                        .fixed_roots
                        .contains(&Key::new(Family::Message, id))),
                "fallback Outcome lacks fixed admission/source"
            );
            maintenance::fallback::validate_created_outcome_tx(tx, &agent, key, &before)?;
        }
        Family::Message => {
            ensure!(
                origin.predecessor.is_none() && key.id == origin.recovery_message_id,
                "fallback recovery Message origin differs"
            );
        }
        _ => anyhow::bail!("unsupported fallback derived family"),
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "input_evidence_legacy_recovery_tests.rs"]
mod tests;
