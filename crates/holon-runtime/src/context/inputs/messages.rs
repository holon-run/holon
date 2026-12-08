use std::{borrow::Borrow, ops::Deref, sync::Arc};

use anyhow::{ensure, Result};
use serde::{Serialize, Serializer};

use super::{MessageEnvelope, PreparedInputEvidence, QualifiedInputEvidence};

/// Read-only history body retaining its original qualification.
#[derive(Debug, Clone)]
pub(crate) struct ContextHistoryMessage(HistoryMessage);

#[derive(Debug, Clone)]
enum HistoryMessage {
    Qualified {
        evidence: Arc<QualifiedInputEvidence>,
    },
    Owned(Arc<MessageEnvelope>),
}

impl ContextHistoryMessage {
    pub(super) fn qualified(evidence: Arc<QualifiedInputEvidence>) -> Result<Self> {
        ensure!(
            matches!(evidence.record, PreparedInputEvidence::Message(_)),
            "resident history Message family mismatch"
        );
        Ok(Self(HistoryMessage::Qualified { evidence }))
    }

    pub(crate) fn owned(record: MessageEnvelope) -> Result<Self> {
        Ok(Self(HistoryMessage::Owned(Arc::new(record))))
    }
}

impl Deref for ContextHistoryMessage {
    type Target = MessageEnvelope;

    fn deref(&self) -> &Self::Target {
        match &self.0 {
            HistoryMessage::Qualified { evidence, .. } => match &evidence.record {
                PreparedInputEvidence::Message(record) => record,
                _ => unreachable!("qualified history Message has another family"),
            },
            HistoryMessage::Owned(record) => record,
        }
    }
}

impl Borrow<MessageEnvelope> for ContextHistoryMessage {
    fn borrow(&self) -> &MessageEnvelope {
        self
    }
}

impl PartialEq<MessageEnvelope> for ContextHistoryMessage {
    fn eq(&self, other: &MessageEnvelope) -> bool {
        self.deref() == other
    }
}

impl Serialize for ContextHistoryMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        MessageEnvelope::serialize(self, serializer)
    }
}
