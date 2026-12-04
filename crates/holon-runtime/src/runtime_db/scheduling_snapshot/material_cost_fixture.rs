//! Independent scalar accounting for the fixed budget-test fixtures.
//! Never runs the loader or Material::charge to discover sufficient headroom.
use super::*;
use crate::diagnostics::resource_io::charge_owned_metadata;
use crate::runtime_db::RuntimeDb;

pub(in crate::runtime_db) struct ExpectedSqlMaterial<'a> {
    db: &'a RuntimeDb,
    scope: &'a InputEvidenceScope,
}

impl<'a> ExpectedSqlMaterial<'a> {
    pub(in crate::runtime_db) fn new(db: &'a RuntimeDb, scope: &'a InputEvidenceScope) -> Self {
        Self { db, scope }
    }

    pub(in crate::runtime_db) fn charge(&self, bytes: usize, records: usize) -> Result<()> {
        charge_owned_metadata((bytes + self.scope.agent_id.len() + 128) as u64, records)?;
        Ok(())
    }

    pub(in crate::runtime_db) fn before_selection(
        &self,
        load: &SchedulingDomainLoadRequest,
        coverage: &SchedulingCoverage,
    ) -> Result<()> {
        let conn = self.db.connection()?;
        let agent = &self.scope.agent_id;
        self.charge(serde_json::to_vec(self.scope)?.len(), 1)?;
        let identity: usize = conn.query_row(
        "SELECT length(CAST(agent_id AS BLOB))+length(CAST(status AS BLOB))+length(CAST(payload_json AS BLOB)) FROM agent_identities WHERE agent_id=?1",
        [&agent], |r| r.get(0),
    )?;
        self.charge(identity, 1)?;
        let (state, nodes): (usize, usize) = conn.query_row(
        "SELECT length(CAST(payload_json AS BLOB)),(SELECT COUNT(*) FROM json_tree(payload_json)) FROM agent_states WHERE agent_id=?1",
        [&agent], |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
        self.charge(state + 256, 1)?;
        self.charge(nodes * std::mem::size_of::<serde_json::Value>(), nodes)?;
        let binding: usize = conn.query_row(
        "SELECT length(CAST(mode AS BLOB))+length(CAST(seed_id AS BLOB)) FROM agent_episode_continuity WHERE agent_id=?1",
        [&agent], |r| r.get(0),
    )?;
        self.charge(binding, 1)?;
        let saved: usize = conn.query_row(
        "SELECT length(CAST(coverage_json AS BLOB)) FROM scheduling_domain_current WHERE agent_id=?1",
        [&agent], |r| r.get(0),
    )?;
        self.charge(saved + 32, 1)?;
        let entries = coverage.active_timers.len()
            + coverage.pending_wakes.len()
            + coverage.active_triggers.len()
            + coverage.required_keys.len()
            + coverage.observations.len()
            + coverage.history.len()
            + coverage
                .history
                .values()
                .map(|h| h.keys.len() + h.loaded_keys.len())
                .sum::<usize>();
        self.charge(entries * 128, entries)?;
        self.charge(
            serde_json::to_vec(&load.capture.required_keys)?.len(),
            load.capture.required_keys.len(),
        )?;
        // The caller checkpoints each owning selector copy independently.
        Ok(())
    }
}
