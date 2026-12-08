//! Finite committed historical Event reads under the active incarnation owner.
use super::*;
use crate::{
    runtime_db::current_query::{prepare_event_page_with_scan, EventPageScan, PreparedEventPage},
    storage::EventLogPageOrder,
    types::AuditEvent,
};

#[cfg(any(test, feature = "http-test-support"))]
use crate::runtime_db::current_query::prepare_event_page;

struct EventPageMaterial {
    page: PreparedEventPage,
    ledger: crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    scope: crate::runtime::resident_input_evidence::InputEvidenceScope,
}

#[derive(Clone)]
pub struct OwnedEventPageRead(Arc<EventPageMaterial>);

#[path = "event_stream_read.rs"]
mod stream;

struct EventPageWire {
    bytes: Vec<u8>,
    _read: Arc<EventPageMaterial>,
}

impl AsRef<[u8]> for EventPageWire {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl std::ops::Deref for OwnedEventPageRead {
    type Target = PreparedEventPage;

    fn deref(&self) -> &Self::Target {
        &self.0.page
    }
}

impl OwnedEventPageRead {
    pub fn json_bytes(&self, value: &impl serde::Serialize) -> Result<tokio_util::bytes::Bytes> {
        let bytes = serde_json::to_vec(value)?;
        Ok(tokio_util::bytes::Bytes::from_owner(EventPageWire {
            bytes,
            _read: self.0.clone(),
        }))
    }
}

impl RuntimeHost {
    /// Runs on the caller's blocking worker with its exact read scope.
    pub fn operator_event_page_scoped<F>(
        &self,
        agent_id: &str,
        before_seq: Option<u64>,
        after_seq: Option<u64>,
        limit: usize,
        order: EventLogPageOrder,
        scan: Option<EventPageScan<'_>>,
        db: &RuntimeDb,
        handle: &tokio::runtime::Handle,
        prepare_filter: impl FnOnce(&AppStorage) -> Result<F>,
    ) -> std::result::Result<OwnedEventPageRead, PublicAgentError>
    where
        F: FnMut(&AuditEvent) -> bool,
    {
        db.check_read_scope().map_err(PublicAgentError::Runtime)?;
        let identity = self.active_agent_identity(agent_id)?;
        let requested = [(identity.agent_id.clone(), identity.incarnation)];
        let reservations = handle
            .block_on(self.reserve_mutation_scopes_in(&requested, db))
            .map_err(PublicAgentError::Runtime)?;
        let result = (|| {
            db.check_read_scope()?;
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: identity.agent_id,
                identity_incarnation: identity.incarnation,
            };
            let storage = AppStorage::open_read_only_for_agent(
                self.agent_data_dir(agent_id),
                agent_id.to_owned(),
                db.clone(),
            )?;
            let mut filter = prepare_filter(&storage)?;
            let page = db.with_read(|connection| {
                let tx = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
                let page = prepare_event_page_with_scan(
                    &tx,
                    &scope,
                    &self.inner.input_evidence_budget,
                    before_seq,
                    after_seq,
                    limit,
                    order,
                    scan,
                    &mut filter,
                )?;
                tx.commit()?;
                Ok(page)
            })?;
            db.check_read_scope()?;
            Ok(OwnedEventPageRead(Arc::new(EventPageMaterial {
                page,
                ledger: self.inner.input_evidence_budget.clone(),
                scope,
            })))
        })();
        drop(reservations);
        result.map_err(PublicAgentError::Runtime)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub async fn operator_event_page<F>(
        &self,
        agent_id: &str,
        before_seq: Option<u64>,
        after_seq: Option<u64>,
        limit: usize,
        order: EventLogPageOrder,
        prepare_filter: impl FnOnce(&AppStorage) -> Result<F>,
    ) -> std::result::Result<OwnedEventPageRead, PublicAgentError>
    where
        F: FnMut(&AuditEvent) -> bool,
    {
        let identity = self.active_agent_identity(agent_id)?;
        let reservations = self
            .reserve_mutation_scopes(&[(identity.agent_id.clone(), identity.incarnation)])
            .await
            .map_err(PublicAgentError::Runtime)?;
        let result = (|| {
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: identity.agent_id,
                identity_incarnation: identity.incarnation,
            };
            let storage = self.agent_storage_read_only(agent_id)?;
            let mut filter = prepare_filter(&storage)?;
            let page = self.runtime_db().transaction(|tx| {
                prepare_event_page(
                    tx,
                    &scope,
                    &self.inner.input_evidence_budget,
                    before_seq,
                    after_seq,
                    limit,
                    order,
                    &mut filter,
                )
            })?;
            Ok(OwnedEventPageRead(Arc::new(EventPageMaterial {
                page,
                ledger: self.inner.input_evidence_budget.clone(),
                scope,
            })))
        })();
        drop(reservations);
        result.map_err(PublicAgentError::Runtime)
    }
}

#[cfg(test)]
#[path = "event_read_tests.rs"]
mod tests;
