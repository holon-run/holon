use std::{ops::Deref, sync::Arc};

use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::types::AuditEvent;

/// One immutable original writer ACK shared by notifications and Current.
#[derive(Debug, Clone)]
pub struct AuditEventAck(
    Arc<AuditEventMaterial>,
    Option<crate::runtime_db::current_read_writes::CommittedEventRead>,
);

#[derive(Debug)]
struct AuditEventMaterial {
    event: AuditEvent,
}

impl PartialEq<AuditEventAck> for AuditEvent {
    fn eq(&self, other: &AuditEventAck) -> bool {
        self == other.deref()
    }
}

impl AuditEventAck {
    /// Current records hold the body only, never a notification back-reference.
    pub(in crate::runtime_db) fn body_ack(&self) -> Self {
        Self(self.0.clone(), None)
    }

    pub(crate) fn current_record(
        &self,
    ) -> Option<&crate::runtime_db::current_read_writes::CommittedEventRead> {
        self.1.as_ref()
    }

    pub(in crate::runtime_db) fn set_current_record(
        &mut self,
        record: Option<crate::runtime_db::current_read_writes::CommittedEventRead>,
    ) {
        self.1 = record;
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) fn clear_current_record_for_test(&mut self) {
        self.1 = None;
    }

    pub(crate) fn new(event: AuditEvent) -> Result<Self> {
        Ok(Self(Arc::new(AuditEventMaterial { event }), None))
    }

    pub(in crate::runtime_db) fn from_events(events: Vec<AuditEvent>) -> Result<Vec<Self>> {
        events.into_iter().map(Self::new).collect()
    }

    pub(in crate::runtime_db) fn clone_batch(events: &[Self]) -> Result<Vec<Self>> {
        Ok(events.to_vec())
    }
}

impl Deref for AuditEventAck {
    type Target = AuditEvent;

    fn deref(&self) -> &Self::Target {
        &self.0.event
    }
}

impl PartialEq for AuditEventAck {
    fn eq(&self, other: &Self) -> bool {
        self.deref() == other.deref()
    }
}

impl PartialEq<AuditEvent> for AuditEventAck {
    fn eq(&self, other: &AuditEvent) -> bool {
        self.deref() == other
    }
}

impl Serialize for AuditEventAck {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.deref().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AuditEventAck {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(AuditEvent::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}
