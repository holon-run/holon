//! Stream bodies retain qualified facts independently of a live Root or SQLite.
use super::*;
use crate::{
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        resident_input_evidence::InputEvidenceScope,
    },
    runtime_db::current_read_writes::CommittedEventRead,
};
use std::io::Write;

pub struct EventStreamScope {
    scope: InputEvidenceScope,
    ledger: InputEvidenceBudgetLedger,
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
#[path = "event_stream_read_tests.rs"]
mod tests;

#[derive(Clone)]
enum EventFrameSource {
    History(OwnedEventPageRead, usize),
    Live(CommittedEventRead),
}

#[derive(Clone)]
pub struct EventFrameRead {
    source: EventFrameSource,
}

struct EventFrameWire {
    bytes: Vec<u8>,
    _read: EventFrameRead,
}

impl AsRef<[u8]> for EventFrameWire {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl RuntimeHost {
    pub fn event_stream_scope(&self, page: &OwnedEventPageRead) -> Result<EventStreamScope> {
        anyhow::ensure!(
            page.0.ledger.same_ledger(&self.inner.input_evidence_budget),
            "Event stream page belongs to another Host ledger"
        );
        Ok(EventStreamScope {
            scope: page.0.scope.clone(),
            ledger: self.inner.input_evidence_budget.clone(),
        })
    }
}

impl EventStreamScope {
    pub fn history_frame(&self, page: &OwnedEventPageRead, index: usize) -> Result<EventFrameRead> {
        anyhow::ensure!(
            page.0.scope == self.scope,
            "Event replay crossed stream scope"
        );
        anyhow::ensure!(
            page.0.ledger.same_ledger(&self.ledger),
            "Event replay page belongs to another Host ledger"
        );
        anyhow::ensure!(index < page.events().len(), "Event replay index is absent");
        Ok(EventFrameRead {
            source: EventFrameSource::History(page.clone(), index),
        })
    }

    pub fn live_frame(&self, published: &PublishedAuditEvent) -> Result<EventFrameRead> {
        anyhow::ensure!(
            published.agent_id.as_deref() == Some(self.scope.agent_id.as_str()),
            "Event notification crossed stream Agent"
        );
        let original = published.qualified.as_ref().ok_or_else(|| {
            anyhow::anyhow!("Event notification needs original Current qualification")
        })?;
        original.validate(&self.scope, &self.ledger)?;
        anyhow::ensure!(
            original.event() == &*published.event,
            "Event notification differs from qualified body"
        );
        Ok(EventFrameRead {
            source: EventFrameSource::Live(original.clone()),
        })
    }
}

impl EventFrameRead {
    pub fn event(&self) -> &AuditEvent {
        match &self.source {
            EventFrameSource::History(page, index) => {
                page.events().nth(*index).expect("checked Event index")
            }
            EventFrameSource::Live(original) => original.event(),
        }
    }

    /// JSON and SSE framing are both written once into the final buffer.
    pub fn sse_bytes(&self, value: &impl serde::Serialize) -> Result<tokio_util::bytes::Bytes> {
        let event = self.event();
        anyhow::ensure!(
            !event.kind.contains(['\r', '\n']),
            "invalid SSE event field"
        );
        let mut bytes = Vec::with_capacity(128 + event.kind.len());
        write!(
            &mut bytes,
            "id: {}\nevent: {}\ndata: ",
            event.event_seq, event.kind
        )?;
        serde_json::to_writer(&mut bytes, value)?;
        bytes.write_all(b"\n\n")?;
        Ok(tokio_util::bytes::Bytes::from_owner(EventFrameWire {
            bytes,
            _read: self.clone(),
        }))
    }
}
