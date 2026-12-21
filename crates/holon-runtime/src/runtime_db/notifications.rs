//! The operator inbox projects committed facts, not agent-authored text.

use anyhow::Result;
use chrono::{DateTime, Utc};
use holon_storage::notifications::{self as storage, record_cause};
use rusqlite::Connection;
use schemars::JsonSchema;
use serde::Serialize;

use crate::types::{BriefRecord, MessageEnvelope, MessageOrigin};

pub(super) use storage::record_work_owner;
pub(crate) use storage::{InboxNotification, NotificationKind, NotificationTarget};

/// Only called inside the transaction publishing the canonical brief. Claim
/// each cause even when a higher-priority cause wins the display entry.
pub(super) fn project_brief(
    conn: &Connection,
    brief: &BriefRecord,
    wait_ids: &[&str],
) -> Result<()> {
    if !brief.kind.is_terminal() {
        return Ok(());
    }
    if let Some(input_id) = brief.related_message_id.as_deref() {
        if let Some(input) = storage::related_input(conn, input_id, &brief.agent_id)? {
            if let Some(principal) = trusted_operator_principal(&input) {
                record_cause(
                    conn,
                    brief,
                    principal,
                    NotificationKind::OperatorFirstBrief,
                    input_id,
                    brief.work_item_id.as_deref(),
                )?;
            }
        }
    }
    if let Some(work_id) = brief.work_item_id.as_deref() {
        let principal = storage::completed_work_owner(conn, work_id, &brief.agent_id, &brief.id)?;
        if let Some(principal) = principal {
            record_cause(
                conn,
                brief,
                &principal,
                NotificationKind::WorkItemCompleted,
                work_id,
                Some(work_id),
            )?;
        }
    }
    for wait_id in wait_ids {
        let Some(turn_id) = brief.turn_id.as_deref() else {
            continue;
        };
        if let Some((principal, work_id)) = wait_recipient(conn, wait_id, &brief.agent_id, turn_id)?
        {
            record_cause(
                conn,
                brief,
                &principal,
                NotificationKind::OperatorInputRequired,
                wait_id,
                work_id.as_deref(),
            )?;
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct InboxNotificationList {
    pub(crate) items: Vec<InboxNotification>,
}

impl super::RuntimeDb {
    pub async fn notification_snapshot(
        &self,
        recipient: NotificationRecipient,
    ) -> Result<(InboxNotificationList, InboxNotificationList)> {
        self.with_read_async_labeled("notifications.snapshot", move |conn| {
            let now = Utc::now();
            let view = conn.transaction()?;
            let pending = InboxNotificationList {
                items: pending(&view, &recipient, now)?,
            };
            let recent = InboxNotificationList {
                items: recent(&view, &recipient, now)?,
            };
            view.commit()?;
            Ok((pending, recent))
        })
        .await
    }

    pub async fn pending_notifications(
        &self,
        recipient: NotificationRecipient,
    ) -> Result<InboxNotificationList> {
        self.with_read_async_labeled("notifications.pending", move |conn| {
            Ok(InboxNotificationList {
                items: pending(conn, &recipient, Utc::now())?,
            })
        })
        .await
    }

    pub async fn recent_notifications(
        &self,
        recipient: NotificationRecipient,
    ) -> Result<InboxNotificationList> {
        self.with_read_async_labeled("notifications.recent", move |conn| {
            Ok(InboxNotificationList {
                items: recent(conn, &recipient, Utc::now())?,
            })
        })
        .await
    }
}

/// Return the persisted principal only for the runtime's own trusted
/// interaction classes. Do not use actor-shaped data on arbitrary inputs.
fn trusted_operator_principal(message: &MessageEnvelope) -> Option<&str> {
    message.trusted_interaction_id()?;
    match &message.origin {
        MessageOrigin::Operator {
            actor_id: Some(actor_id),
            ..
        } if !actor_id.is_empty() => Some(actor_id),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct NotificationRecipient {
    pub principal_id: String,
    pub local_control: bool,
}

impl NotificationRecipient {
    fn can_handle_operator_wait(&self, assigned_principal: Option<&str>) -> bool {
        // An unassigned background wait is actionable in the shared local
        // control plane, but is not implicitly assigned to every OIDC user.
        assigned_principal.map_or(self.local_control, |principal| {
            self.principal_id == principal
        })
    }
}

fn wait_recipient(
    conn: &Connection,
    wait_id: &str,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<(String, Option<String>)>> {
    let Some(storage::WaitOrigin {
        work_item_id,
        input,
        owner,
    }) = storage::load_wait_origin(conn, wait_id, agent_id, turn_id)?
    else {
        return Ok(None);
    };
    let principal = input
        .as_ref()
        .and_then(trusted_operator_principal)
        .or(owner.as_deref())
        .unwrap_or("control");
    Ok(Some((principal.to_owned(), work_item_id)))
}

pub(crate) fn pending(
    conn: &Connection,
    recipient: &NotificationRecipient,
    now: DateTime<Utc>,
) -> Result<Vec<InboxNotification>> {
    storage::pending(conn, recipient.local_control, now, |input, owner| {
        let assigned_principal = input.and_then(trusted_operator_principal).or(owner);
        recipient.can_handle_operator_wait(assigned_principal)
    })
}

pub(crate) fn recent(
    conn: &Connection,
    recipient: &NotificationRecipient,
    now: DateTime<Utc>,
) -> Result<Vec<InboxNotification>> {
    storage::recent(conn, &recipient.principal_id, recipient.local_control, now)
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests;
