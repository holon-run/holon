use serde::{Deserialize, Serialize};

use crate::observability::TraceContext;
use crate::types::{
    AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
    MessageKind, MessageOrigin, Priority,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InboundRequest {
    pub agent_id: String,
    pub kind: MessageKind,
    pub priority: Priority,
    pub origin: MessageOrigin,
    pub authority_class: AuthorityClass,
    pub body: MessageBody,
    pub delivery_surface: MessageDeliverySurface,
    pub admission_context: AdmissionContext,
    pub work_item_id: Option<String>,
    pub metadata: Option<serde_json::Value>,
    pub correlation_id: Option<String>,
    pub causation_id: Option<String>,
    pub trace_context: Option<TraceContext>,
}

impl InboundRequest {
    pub fn into_message(self) -> MessageEnvelope {
        let mut message = MessageEnvelope::new(
            self.agent_id,
            self.kind,
            self.origin,
            self.authority_class,
            self.priority,
            self.body,
        )
        .with_admission(self.delivery_surface, self.admission_context);
        message.work_item_id = self.work_item_id;
        message.metadata = self.metadata;
        message.correlation_id = self.correlation_id;
        message.causation_id = self.causation_id;
        message.trace_context = self.trace_context;
        message
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WakeDisposition {
    Triggered,
    Coalesced,
    Ignored,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WakeHint {
    pub agent_id: String,
    pub reason: String,
    pub description: Option<String>,
    pub source: Option<String>,
    pub scope: Option<crate::types::ExternalTriggerScope>,
    pub external_trigger_id: Option<String>,
    pub resource: Option<String>,
    pub body: Option<MessageBody>,
    pub content_type: Option<String>,
    pub correlation_id: Option<String>,
    pub causation_id: Option<String>,
}

#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[cfg(test)]
mod tests;
