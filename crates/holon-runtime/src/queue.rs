use std::{collections::VecDeque, sync::Arc};

use crate::types::{
    AuthorityClass, MessageDeliverySurface, MessageEnvelope, MessageOrigin, Priority,
};

/// Pending membership and status presence in one confirmed Queue cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueuePostureFacts {
    pub pending: usize,
    pub has_queued: bool,
    pub has_interrupted: bool,
}

#[derive(Debug, Default, Clone)]
pub struct RuntimeQueue {
    interject: VecDeque<Arc<QueuedInput>>,
    next: VecDeque<Arc<QueuedInput>>,
    normal: VecDeque<Arc<QueuedInput>>,
    background: VecDeque<Arc<QueuedInput>>,
}

/// Scheduling hints, not authority to execute the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueueSelection {
    pub id: String,
    pub priority: Priority,
    pub task_rejoin: bool,
    pub operator_barrier: bool,
    pub operator_label: bool,
    pub recovery_owner: Option<String>,
    pub result_scanner: bool,
    pub lineage_root: Option<String>,
}

impl QueueSelection {
    /// A discovery hint only. The selected envelope must authorize interjection.
    pub(crate) fn may_interject(&self) -> bool {
        self.priority == Priority::Interject && self.operator_label
    }
}

#[derive(Debug)]
pub(crate) struct QueuedInput {
    pub selection: QueueSelection,
    envelope: Option<Arc<MessageEnvelope>>,
}

pub(crate) fn provider_recovery_replay_root(message: &MessageEnvelope) -> Option<&str> {
    message
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("provider_recovery"))
        .and_then(|directive| directive.get("root_message_id"))
        .and_then(serde_json::Value::as_str)
}

impl QueuedInput {
    fn new(message: MessageEnvelope) -> Arc<Self> {
        let system_recovery = match &message.origin {
            MessageOrigin::System { subsystem } if message.is_runtime_owned_internal_followup() => {
                Some(subsystem.as_str())
            }
            _ => None,
        };
        let result_scanner = system_recovery == Some("task_result_recovery");
        let lineage_root = (system_recovery == Some("model_lineage_recovery"))
            .then(|| provider_recovery_replay_root(&message).map(str::to_owned))
            .flatten();
        Arc::new(Self {
            selection: QueueSelection {
                id: message.id.clone(),
                priority: message.priority.clone(),
                task_rejoin: message.delivery_surface == Some(MessageDeliverySurface::TaskRejoin),
                operator_barrier: crate::wake_contract::has_operator_queue_authority(&message),
                operator_label: message.authority_class == AuthorityClass::OperatorInstruction,
                recovery_owner: if result_scanner || lineage_root.is_some() {
                    message.work_item_id.clone()
                } else {
                    None
                },
                result_scanner,
                lineage_root,
            },
            envelope: Some(Arc::new(message)),
        })
    }

    pub(crate) fn envelope(&self) -> Option<&MessageEnvelope> {
        self.envelope.as_deref()
    }
}

impl RuntimeQueue {
    fn items(&self) -> impl Iterator<Item = &Arc<QueuedInput>> {
        self.interject
            .iter()
            .chain(&self.next)
            .chain(&self.normal)
            .chain(&self.background)
    }

    pub(crate) fn shared_messages(&self) -> impl Iterator<Item = &Arc<MessageEnvelope>> {
        self.items().filter_map(|item| item.envelope.as_ref())
    }

    pub(crate) fn selections(&self) -> impl Iterator<Item = &QueueSelection> {
        self.items().map(|item| &item.selection)
    }

    pub(crate) fn select(
        &self,
        mut predicate: impl FnMut(&QueueSelection) -> bool,
    ) -> Option<&QueuedInput> {
        self.items()
            .find(|item| predicate(&item.selection))
            .map(Arc::as_ref)
    }

    pub fn push(&mut self, message: MessageEnvelope) {
        let item = QueuedInput::new(message);
        self.bucket_mut(&item.selection.priority).push_back(item);
    }

    pub(crate) fn push_selection(&mut self, selection: QueueSelection) {
        let bucket = self.bucket_mut(&selection.priority);
        bucket.push_back(Arc::new(QueuedInput {
            selection,
            envelope: None,
        }));
    }

    /// Keep resident envelopes from this owner without changing durable order.
    /// This does not read or qualify any missing source.
    pub(crate) fn retain_resident_envelopes(&mut self, previous: &Self) {
        let cached: std::collections::BTreeMap<_, _> = previous
            .items()
            .filter(|item| item.envelope.is_some())
            .map(|item| (item.selection.id.as_str(), item))
            .collect();
        for item in self
            .interject
            .iter_mut()
            .chain(&mut self.next)
            .chain(&mut self.normal)
            .chain(&mut self.background)
        {
            if let Some(old) = cached.get(item.selection.id.as_str()) {
                if old.selection == item.selection {
                    *item = Arc::clone(old);
                }
            }
        }
    }

    pub fn push_front(&mut self, message: MessageEnvelope) {
        let item = QueuedInput::new(message);
        self.bucket_mut(&item.selection.priority).push_front(item);
    }

    fn bucket_mut(&mut self, priority: &Priority) -> &mut VecDeque<Arc<QueuedInput>> {
        match priority {
            Priority::Interject => &mut self.interject,
            Priority::Next => &mut self.next,
            Priority::Normal => &mut self.normal,
            Priority::Background => &mut self.background,
        }
    }

    pub fn pop(&mut self) -> Option<MessageEnvelope> {
        // A metadata-only head cannot be popped through the body API.
        // The scheduler removes it by ID only after the durable transition.
        self.peek()?;
        self.interject
            .pop_front()
            .or_else(|| self.next.pop_front())
            .or_else(|| self.normal.pop_front())
            .or_else(|| self.background.pop_front())
            .and_then(into_owned_message)
    }

    pub fn peek(&self) -> Option<&MessageEnvelope> {
        self.select(|_| true).and_then(QueuedInput::envelope)
    }

    pub fn pop_if_next(&mut self, message_id: &str) -> Option<MessageEnvelope> {
        if self
            .selections()
            .next()
            .is_some_and(|item| item.id == message_id)
        {
            self.pop()
        } else {
            None
        }
    }

    pub fn pop_next_matching(
        &mut self,
        mut predicate: impl FnMut(&MessageEnvelope) -> bool,
    ) -> Option<MessageEnvelope> {
        pop_matching_from(&mut self.interject, &mut predicate)
            .or_else(|| pop_matching_from(&mut self.next, &mut predicate))
            .or_else(|| pop_matching_from(&mut self.normal, &mut predicate))
            .or_else(|| pop_matching_from(&mut self.background, &mut predicate))
    }

    pub fn peek_next_matching(
        &self,
        mut predicate: impl FnMut(&MessageEnvelope) -> bool,
    ) -> Option<&MessageEnvelope> {
        self.shared_messages()
            .map(Arc::as_ref)
            .find(|message| predicate(message))
    }

    fn remove(&mut self, message_id: &str) -> Option<Arc<QueuedInput>> {
        for bucket in [
            &mut self.interject,
            &mut self.next,
            &mut self.normal,
            &mut self.background,
        ] {
            if let Some(position) = bucket
                .iter()
                .position(|item| item.selection.id == message_id)
            {
                return bucket.remove(position);
            }
        }
        None
    }

    pub(crate) fn remove_by_id(&mut self, message_id: &str) -> bool {
        self.remove(message_id).is_some()
    }

    pub fn pop_selected(
        &mut self,
        message_id: &str,
        allow_non_head: bool,
    ) -> Option<MessageEnvelope> {
        if !allow_non_head {
            return self.pop_if_next(message_id);
        }
        self.select(|entry| entry.id == message_id)?.envelope()?;
        self.remove(message_id).and_then(into_owned_message)
    }

    pub fn len(&self) -> usize {
        self.interject.len() + self.next.len() + self.normal.len() + self.background.len()
    }

    /// One bounded priority/FIFO snapshot; callers must not repeatedly drain it.
    #[cfg(test)]
    pub(crate) fn input_snapshot(&self, limit: usize) -> Vec<MessageEnvelope> {
        self.shared_messages()
            .take(limit)
            .map(|message| message.as_ref().clone())
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&mut self) {
        self.interject.clear();
        self.next.clear();
        self.normal.clear();
        self.background.clear();
    }
}

fn pop_matching_from(
    queue: &mut VecDeque<Arc<QueuedInput>>,
    predicate: &mut impl FnMut(&MessageEnvelope) -> bool,
) -> Option<MessageEnvelope> {
    let position = queue
        .iter()
        .position(|item| item.envelope().is_some_and(&mut *predicate))?;
    queue.remove(position).and_then(into_owned_message)
}

fn into_owned_message(item: Arc<QueuedInput>) -> Option<MessageEnvelope> {
    let envelope = match Arc::try_unwrap(item) {
        Ok(item) => item.envelope?,
        Err(item) => return item.envelope().cloned(),
    };
    Some(Arc::try_unwrap(envelope).unwrap_or_else(|message| message.as_ref().clone()))
}

#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[cfg(test)]
mod tests {
    use crate::types::{AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin};

    use super::*;

    fn msg(priority: Priority, text: &str) -> MessageEnvelope {
        MessageEnvelope::new(
            "default",
            MessageKind::WebhookEvent,
            MessageOrigin::Webhook {
                source: "test".into(),
                event_type: None,
            },
            AuthorityClass::IntegrationSignal,
            priority,
            MessageBody::Text { text: text.into() },
        )
    }

    fn operator_msg(priority: Priority, text: &str) -> MessageEnvelope {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("test".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            priority,
            MessageBody::Text { text: text.into() },
        )
    }

    #[test]
    fn candidate_queue_shares_pending_bodies_and_keeps_private_membership() {
        let mut current = RuntimeQueue::default();
        let message = msg(Priority::Normal, &"x".repeat(16 * 1024));
        let id = message.id.clone();
        current.push(message);
        let mut candidate = current.clone();
        assert!(Arc::ptr_eq(
            current.normal.front().unwrap(),
            candidate.normal.front().unwrap()
        ));
        let old = Arc::downgrade(current.normal.front().unwrap());
        assert_eq!(candidate.pop().unwrap().id, id);
        assert!(candidate.is_empty());
        assert_eq!(current.len(), 1);
        drop(candidate);
        assert!(old.upgrade().is_some());
        drop(current);
        assert!(old.upgrade().is_none());
    }

    #[test]
    fn queue_respects_priority_and_fifo() {
        let mut queue = RuntimeQueue::default();
        queue.push(msg(Priority::Normal, "n1"));
        queue.push(msg(Priority::Interject, "i1"));
        queue.push(msg(Priority::Normal, "n2"));
        queue.push(msg(Priority::Next, "x1"));

        assert_eq!(
            queue.pop().unwrap().body,
            MessageBody::Text { text: "i1".into() }
        );
        assert_eq!(
            queue.pop().unwrap().body,
            MessageBody::Text { text: "x1".into() }
        );
        assert_eq!(
            queue.pop().unwrap().body,
            MessageBody::Text { text: "n1".into() }
        );
        assert_eq!(
            queue.pop().unwrap().body,
            MessageBody::Text { text: "n2".into() }
        );
    }

    #[test]
    fn peek_and_pop_if_next_use_priority_head() {
        let mut queue = RuntimeQueue::default();
        let normal = msg(Priority::Normal, "normal");
        let interject = msg(Priority::Interject, "interject");
        let normal_id = normal.id.clone();
        let interject_id = interject.id.clone();
        queue.push(normal);
        queue.push(interject);

        assert_eq!(queue.peek().unwrap().id, interject_id);
        assert!(queue.pop_if_next(&normal_id).is_none());
        assert_eq!(queue.pop_if_next(&interject_id).unwrap().id, interject_id);
        assert_eq!(queue.pop_if_next(&normal_id).unwrap().id, normal_id);
    }

    #[test]
    fn pop_next_matching_uses_priority_order() {
        let mut queue = RuntimeQueue::default();
        queue.push(msg(Priority::Interject, "webhook"));
        queue.push(operator_msg(Priority::Normal, "normal-operator"));
        queue.push(operator_msg(Priority::Interject, "interject-operator"));

        assert_eq!(
            queue
                .pop_next_matching(|message| {
                    matches!(
                        (&message.kind, &message.origin, &message.authority_class),
                        (
                            MessageKind::OperatorPrompt,
                            MessageOrigin::Operator { .. },
                            AuthorityClass::OperatorInstruction,
                        )
                    )
                })
                .unwrap()
                .body,
            MessageBody::Text {
                text: "interject-operator".into()
            }
        );
        assert_eq!(
            queue.pop().unwrap().body,
            MessageBody::Text {
                text: "webhook".into()
            }
        );
        assert_eq!(
            queue.pop().unwrap().body,
            MessageBody::Text {
                text: "normal-operator".into()
            }
        );
    }
}
