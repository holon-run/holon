use anyhow::{Context, Result};
use rusqlite::{params, OptionalExtension};

use super::RuntimeHandle;
use crate::{
    runtime_db::RuntimeDb,
    types::{AgentExecutionDriver, AgentIdentityRecord, AgentRegistryStatus, AgentState},
};
use holon_domain::{AcpModelAttempt, AcpModelChoice, AcpModelSource, AcpModelView};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelRequest {
    revision: i64,
    model: Option<String>,
}

pub(crate) fn read_request(
    db: &rusqlite::Connection,
    agent_id: &str,
    incarnation: u64,
) -> Result<ModelRequest> {
    Ok(db.query_row(
        "SELECT revision, model_id FROM acp_model_requests WHERE agent_id = ?1 AND incarnation = ?2",
        params![agent_id, incarnation],
        |row| Ok(ModelRequest { revision: row.get(0)?, model: row.get(1)? }),
    ).optional()?.unwrap_or_default())
}

impl RuntimeDb {
    pub(crate) fn acp_model_request_scoped(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<ModelRequest> {
        self.with_read(|db| read_request(db, agent_id, incarnation))
    }

    pub(crate) async fn acp_model_request(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<ModelRequest> {
        let agent_id = agent_id.to_owned();
        self.with_read_async(move |db| read_request(db, &agent_id, incarnation))
            .await
    }

    /// Does not load or notify an agent. The identity check and the write are
    /// serialized with deletion, recreation, and execution driver changes.
    pub async fn set_acp_model_request(
        &self,
        identity: AgentIdentityRecord,
        model_id: Option<String>,
    ) -> Result<bool> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || {
            let agent_id = &identity.agent_id;
            db.transaction(|tx| {
                let current: String = tx.query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                    [agent_id], |row| row.get(0),
                )?;
                let current: AgentIdentityRecord = serde_json::from_str(&current)?;
                anyhow::ensure!(
                    current.status == AgentRegistryStatus::Active
                        && current.incarnation == identity.incarnation,
                    "agent identity changed while saving ACP model request"
                );
                let driver: Option<String> = tx.query_row(
                    "SELECT json_extract(payload_json, '$.execution_driver') FROM agent_states WHERE agent_id = ?1",
                    [agent_id], |row| row.get(0),
                ).optional()?.flatten();
                let driver = driver.map(|json| serde_json::from_str::<AgentExecutionDriver>(&json)).transpose()?;
                if driver.is_none_or(|driver| driver.is_native()) {
                    return Ok(false);
                }
                tx.execute(
                    "INSERT INTO acp_model_requests (agent_id, incarnation, revision, model_id)
                     VALUES (?1, ?2, 1, ?3)
                     ON CONFLICT(agent_id) DO UPDATE SET incarnation = excluded.incarnation,
                       revision = CASE WHEN incarnation = excluded.incarnation THEN revision + 1 ELSE 1 END,
                       model_id = excluded.model_id
                     WHERE incarnation <> excluded.incarnation OR model_id IS NOT excluded.model_id",
                    params![agent_id, identity.incarnation, model_id],
                )?;
                Ok(true)
            })
        })
        .await
        .context("join ACP model request write")?
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EffectiveModelRequest {
    revision: i64,
    pub(crate) model: Option<String>,
    source: AcpModelSource,
}

impl ModelRequest {
    pub(crate) fn resolve(self, profile: Option<String>) -> EffectiveModelRequest {
        let source = if self.model.is_some() {
            AcpModelSource::Agent
        } else if profile.is_some() {
            AcpModelSource::Profile
        } else {
            AcpModelSource::Harness
        };
        EffectiveModelRequest {
            revision: self.revision,
            model: self.model.or(profile),
            source,
        }
    }
}

pub(crate) struct LiveAcpModel {
    pub(crate) choices: Vec<AcpModelChoice>,
    pub(crate) current_model: Option<String>,
    pub(crate) attempt: Option<ModelAttempt>,
}

pub(crate) type ModelAttempt = (EffectiveModelRequest, AcpModelAttempt, Option<String>);

pub(crate) fn build_model_view(
    driver: &AgentExecutionDriver,
    last_confirmed_model: Option<String>,
    config: &crate::config::AcpConfigFile,
    request: ModelRequest,
    live: Option<&LiveAcpModel>,
) -> AcpModelView {
    let profile = driver
        .harness_profile
        .as_ref()
        .or(config.default_harness_profile.as_ref())
        .and_then(|name| config.profile(name))
        .and_then(|profile| profile.model.clone());
    let request = request.resolve(profile);
    let matching_attempt = live
        .and_then(|live| live.attempt.as_ref())
        .filter(|(attempted, _, _)| attempted == &request);
    AcpModelView {
        attempt: request
            .model
            .as_ref()
            .map(|_| matching_attempt.map_or(AcpModelAttempt::Pending, |(_, attempt, _)| *attempt)),
        failure: matching_attempt.and_then(|(_, _, failure)| failure.clone()),
        requested_model: request.model,
        source: request.source,
        choices: live.map(|live| live.choices.clone()).unwrap_or_default(),
        current_model: live.and_then(|live| live.current_model.clone()),
        last_confirmed_model,
    }
}

pub(crate) fn project_model(
    state: &mut AgentState,
    config: &crate::config::AcpConfigFile,
    request: ModelRequest,
    live: Option<&LiveAcpModel>,
) {
    let last_confirmed_model = state
        .acp_session_state
        .as_ref()
        .and_then(|session| session.current_model.clone());
    state.acp_model = Some(Box::new(build_model_view(
        &state.execution_driver,
        last_confirmed_model,
        config,
        request,
        live,
    )));
}

impl RuntimeHandle {
    pub(crate) fn live_acp_model_view(
        &self,
        driver: &AgentExecutionDriver,
        last_confirmed_model: Option<String>,
        request: ModelRequest,
    ) -> AcpModelView {
        let live = self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        build_model_view(
            driver,
            last_confirmed_model,
            &self.inner.config_snapshot.load().acp,
            request,
            live.as_ref(),
        )
    }

    pub(crate) async fn project_acp_model(&self, state: &mut AgentState) -> Result<()> {
        if !state.execution_driver.is_native() {
            let request = self
                .runtime_db()
                .acp_model_request(&state.id, self.instance_incarnation())
                .await?;
            self.project_acp_model_with_request(state, request);
        }
        Ok(())
    }

    pub(crate) fn project_acp_model_with_request(
        &self,
        state: &mut AgentState,
        request: ModelRequest,
    ) {
        let live = self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        project_model(
            state,
            &self.inner.config_snapshot.load().acp,
            request,
            live.as_ref(),
        );
    }
}
