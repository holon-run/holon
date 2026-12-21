use super::*;
use crate::runtime_db::tests::test_support::TempRuntimeDb;
use crate::types::WakeSource;
use crate::types::{
    AdmissionContext, AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset,
    AgentVisibility, AuthorityClass, MessageBody, MessageDeliverySurface, MessageKind, Priority,
    TurnRecord, TurnTriggerSummary, WaitConditionKind, WaitConditionRecord, WaitConditionStatus,
};
use rusqlite::params;

#[test]
fn first_formal_brief_is_atomic_and_deduplicated_by_input_and_recipient() -> Result<()> {
    use crate::runtime_db::evidence::append_brief_with_created_event_tx;
    use crate::types::{brief_created_event_for, BriefKind};

    let fixture = TempRuntimeDb::new()?;
    let db = &fixture.db;
    let agent = "inbox-agent";
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        agent,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    let message = |principal: &str| {
        MessageEnvelope::new(
            agent,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some(principal.into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Interject,
            MessageBody::Text {
                text: "question".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        )
    };
    let alice = message("user-alice");
    let bob = message("user-bob");
    db.messages().upsert(&alice)?;
    db.messages().upsert(&bob)?;
    let publish = |brief: &BriefRecord, rollback: bool| -> Result<()> {
        let event = brief_created_event_for(brief)?;
        db.transaction(|tx| {
            append_brief_with_created_event_tx(tx, Some(agent), brief, &event, &[])?;
            anyhow::ensure!(!rollback, "abort publication");
            Ok(())
        })
    };
    let read = |principal: &str| {
        db.with_read(|conn| {
            recent(
                conn,
                &NotificationRecipient {
                    principal_id: principal.into(),
                    local_control: false,
                },
                Utc::now(),
            )
        })
    };
    let ack = BriefRecord::new(
        agent,
        BriefKind::Ack,
        "queued",
        Some(alice.id.clone()),
        None,
    );
    publish(&ack, false)?;
    let first = BriefRecord::new(
        agent,
        BriefKind::Result,
        "first",
        Some(alice.id.clone()),
        None,
    );
    assert!(publish(&first, true).is_err());
    assert!(read("user-alice")?.is_empty());
    publish(&first, false)?;
    publish(&first, false)?;
    publish(
        &BriefRecord::new(agent, BriefKind::Result, "second", Some(alice.id), None),
        false,
    )?;
    let b = BriefRecord::new(
        agent,
        BriefKind::Result,
        "reply for Bob",
        Some(bob.id),
        None,
    );
    publish(&b, false)?;
    assert_eq!(
        read("user-alice")?
            .iter()
            .map(|item| (&item.id, item.kind))
            .collect::<Vec<_>>(),
        vec![(&first.id, NotificationKind::OperatorFirstBrief)]
    );
    assert_eq!(read("user-bob")?[0].id, b.id);
    assert!(read("user-other")?.is_empty());
    Ok(())
}

#[test]
fn work_completion_requires_its_canonical_brief_and_a_persisted_owner() -> Result<()> {
    use crate::runtime_db::{
        evidence::append_brief_with_created_event_tx,
        transitions::{apply_work_item_mutation_tx, WorkItemMutation},
    };
    use crate::types::{brief_created_event_for, BriefKind, WorkItemRecord, WorkItemState};

    let fixture = TempRuntimeDb::new()?;
    let db = &fixture.db;
    let agent = "inbox-work-agent";
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        agent,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    let read = |principal: &str| {
        db.with_read(|conn| {
            recent(
                conn,
                &NotificationRecipient {
                    principal_id: principal.into(),
                    local_control: false,
                },
                Utc::now(),
            )
        })
    };
    for principal in [None, Some("user-alice")] {
        let mut record = WorkItemRecord::new(agent, "make a report", WorkItemState::Open);
        let create = match principal {
            Some(principal) => WorkItemMutation::InsertForOperator {
                record: record.clone(),
                principal_id: principal.into(),
            },
            None => WorkItemMutation::Insert {
                record: record.clone(),
            },
        };
        db.transaction(|tx| {
            assert!(apply_work_item_mutation_tx(tx, &create)?);
            Ok(())
        })?;
        let mut progress = BriefRecord::new(agent, BriefKind::Result, "not complete", None, None);
        progress.work_item_id = Some(record.id.clone());
        let progress_event = brief_created_event_for(&progress)?;
        db.transaction(|tx| {
            append_brief_with_created_event_tx(tx, Some(agent), &progress, &progress_event, &[])?;
            Ok(())
        })?;
        assert!(read("user-alice")?.is_empty());
        let mut result = BriefRecord::new(agent, BriefKind::Result, "complete", None, None);
        result.work_item_id = Some(record.id.clone());
        record.state = WorkItemState::Completed;
        record.updated_at = result.created_at;
        record.revision += 1;
        record.result_brief_id = Some(result.id.clone());
        let complete = WorkItemMutation::Update {
            record,
            expected_revision: 1,
        };
        let result_event = brief_created_event_for(&result)?;
        db.transaction(|tx| {
            assert!(apply_work_item_mutation_tx(tx, &complete)?);
            append_brief_with_created_event_tx(tx, Some(agent), &result, &result_event, &[])?;
            Ok(())
        })?;
        let items = read("user-alice")?;
        if principal.is_some() {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].kind, NotificationKind::WorkItemCompleted);
            assert_eq!(items[0].id, result.id);
        } else {
            assert!(items.is_empty());
        }
        assert!(read("user-bob")?.is_empty());
    }
    Ok(())
}

#[test]
fn pending_wait_uses_committed_wake_and_operator_principal() -> Result<()> {
    let fixture = TempRuntimeDb::new()?;
    let db = &fixture.db;
    let agent = "inbox-agent";
    let now = Utc::now();
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        agent,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    let message = |actor: &str| {
        MessageEnvelope::new(
            agent,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some(actor.to_owned()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Interject,
            MessageBody::Text {
                text: "review after the run".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        )
    };
    let recipient = |principal_id: &str, local_control| NotificationRecipient {
        principal_id: principal_id.to_owned(),
        local_control,
    };
    let alice = message("user-alice");
    db.messages().upsert(&alice)?;
    let mut turn = TurnRecord::new(agent, "inbox-turn", 1);
    turn.trigger = Some(TurnTriggerSummary::from_message(&alice));
    turn.input_message_ids.push(alice.id);
    db.turn_records().upsert(&turn)?;

    let mut wait = WaitConditionRecord {
        id: "inbox-wait".into(),
        agent_id: agent.into(),
        work_item_id: None,
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::Operator,
        source: Some("WaitFor".into()),
        subject_ref: None,
        waiting_for: "internal text, not inbox metadata".into(),
        wake_sources: vec![WakeSource::OperatorInput],
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: Some(turn.turn_id.clone()),
        trigger_message_id: None,
        triggered_at: None,
    };
    db.wait_conditions().upsert(&wait)?;

    let alice_recipient = recipient("user-alice", false);
    let bob_recipient = recipient("user-bob", false);
    let local = recipient("control", true);
    let read =
        |recipient: &NotificationRecipient| db.with_read(|conn| pending(conn, recipient, now));
    let items = read(&alice_recipient)?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, wait.id);
    assert!(read(&bob_recipient)?.is_empty());
    assert!(read(&local)?.is_empty());
    assert_eq!(
        read(&alice_recipient)?,
        items,
        "reading cannot resolve a wait"
    );
    assert!(db
        .with_read(|conn| recent(conn, &alice_recipient, now))?
        .is_empty());

    let mut report = BriefRecord::new(
        agent,
        crate::types::BriefKind::Result,
        "please confirm",
        turn.trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.clone()),
        None,
    );
    report.created_at = now;
    report.turn_id = Some(turn.turn_id.clone());
    db.transaction(|tx| {
        use crate::runtime_db::evidence::{
            append_audit_event_ack_tx, insert_brief_evidence_tx,
            link_transition_brief_created_events_tx,
        };
        let registered = crate::types::AuditEvent::legacy(
            "wait_condition_registered",
            serde_json::json!({ "wait_condition_id": wait.id }),
        );
        let created = crate::types::brief_created_event_for(&report)?;
        insert_brief_evidence_tx(tx, &report)?;
        let (registered, _) = append_audit_event_ack_tx(tx, Some(agent), &registered)?;
        let (created, _) = append_audit_event_ack_tx(tx, Some(agent), &created)?;
        link_transition_brief_created_events_tx(
            tx,
            std::slice::from_ref(&report),
            &[registered, created],
        )
    })?;
    let reports = db.with_read(|conn| recent(conn, &alice_recipient, now))?;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].id, report.id);
    assert_eq!(reports[0].kind, NotificationKind::OperatorInputRequired);
    assert!(db
        .with_read(|conn| recent(conn, &bob_recipient, now))?
        .is_empty());

    for extra_principal in ["user-bob", "user-alice"] {
        turn.input_message_ids.truncate(1);
        let extra = message(extra_principal);
        db.messages().upsert(&extra)?;
        turn.input_message_ids.push(extra.id);
        db.turn_records().upsert(&turn)?;
        assert_eq!(read(&alice_recipient)?, items);
        assert!(read(&bob_recipient)?.is_empty());
        assert!(read(&local)?.is_empty());
        assert_eq!(
            db.with_read(|conn| wait_recipient(conn, &wait.id, agent, &turn.turn_id))?,
            Some(("user-alice".to_owned(), None))
        );
    }

    // An unassigned background wait is still actionable in local control.
    wait.id = "background-wait".into();
    wait.turn_id = None;
    db.wait_conditions().upsert(&wait)?;
    assert_eq!(read(&local)?[0].id, wait.id);
    assert!(read(&bob_recipient)?.is_empty());
    wait.status = WaitConditionStatus::Cancelled;
    wait.cancelled_at = Some(now);
    db.wait_conditions().upsert(&wait)?;
    assert!(read(&local)?.is_empty());

    use crate::runtime_db::transitions::{apply_work_item_mutation_tx, WorkItemMutation};
    use crate::types::{WorkItemRecord, WorkItemState};
    let work = WorkItemRecord::new(agent, "operator-owned work", WorkItemState::Open);
    db.transaction(|tx| {
        apply_work_item_mutation_tx(
            tx,
            &WorkItemMutation::InsertForOperator {
                record: work.clone(),
                principal_id: "user-alice".into(),
            },
        )?;
        Ok(())
    })?;
    wait.id = "owned-background-wait".into();
    wait.work_item_id = Some(work.id.clone());
    wait.status = WaitConditionStatus::Active;
    wait.cancelled_at = None;
    db.wait_conditions().upsert(&wait)?;
    assert_eq!(
        read(&alice_recipient)?[0].target.work_item_id,
        Some(work.id)
    );
    assert!(read(&bob_recipient)?.is_empty());
    assert!(read(&local)?.is_empty());
    Ok(())
}
