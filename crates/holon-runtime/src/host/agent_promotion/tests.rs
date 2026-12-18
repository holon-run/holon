use std::sync::Arc;

use chrono::Utc;
use tempfile::tempdir;

use super::*;
use crate::{
    config::AppConfig,
    provider::StubProvider,
    runtime_db::agent_relations::supervised_creation_records,
    types::{
        execution_protocol::TaskRejoinSource,
        task_result_settlement::{
            TaskResultSettlementDisposition, TaskResultSettlementRecord, TaskResultSettlementState,
        },
        AdmissionContext, AgentCanonicalDurability, AgentCanonicalResolution,
        AgentCapabilityFamily, AgentIdentityRecord, AgentKind, AgentLifecycleAttachment,
        AgentMessageCallerContext, AgentMessageDeliveryOutcome, AgentMessagePolicyRule,
        AgentMessagePrincipalKind, AgentMessageSendRequest, AgentOwnership, AgentPolicyEffect,
        AgentProfilePreset, AgentRegistryStatus, AgentState, AgentStatus,
        AgentSupervisionCloseReason, AgentSupervisionState, AgentVisibility, AuthorityClass,
        ControlAction, MessageBody, MessageDeliverySurface, MessageEnvelope, MessageKind,
        MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus, TaskKind, TaskRecord,
        TaskStatus, WorkItemRecord, WorkItemState, WorkspaceEntry,
    },
};

fn test_host_at(home: &std::path::Path) -> RuntimeHost {
    let config_path = home.join("config.json");
    if !config_path.exists() {
        std::fs::write(&config_path, r#"{"model":{"default":"openai/gpt-5.4"}}"#).unwrap();
    }
    let config = AppConfig::load_with_home(Some(home.to_path_buf())).unwrap();
    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("promoted-ok"))).unwrap()
}

fn test_host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    let host = test_host_at(home.path());
    (home, host)
}

fn make_child_task(
    task_id: &str,
    owner_agent_id: &str,
    child_agent_id: &str,
    work_item_id: Option<&str>,
    status: TaskStatus,
) -> TaskRecord {
    let now = Utc::now();
    TaskRecord {
        id: task_id.to_owned(),
        agent_id: owner_agent_id.to_owned(),
        kind: TaskKind::ActorInvocation,
        status,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: work_item_id.map(str::to_owned),
        summary: Some(format!("delegate to {child_agent_id}")),
        detail: Some(serde_json::json!({
            "child_agent_id": child_agent_id,
            "target_agent_id": child_agent_id,
            "created_new_subagent": true,
        })),
        recovery: None,
    }
}

fn create_supervised_child_fixture(
    host: &RuntimeHost,
    parent_id: &str,
    child_id: &str,
    display_name: Option<&str>,
    task_id: &str,
    work_item_id: Option<&str>,
) -> AgentIdentityRecord {
    let mut child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_owned()),
        Some(task_id.to_owned()),
    )
    .with_lineage_parent_agent_id(Some(parent_id.to_owned()));
    child.name = display_name.map(str::to_owned);
    child.durability = Some(AgentDurability::Ephemeral);
    let relations = supervised_creation_records(&child, parent_id, task_id, work_item_id);
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&child, &relations)
        .unwrap();
    host.cache_agent_identity(&child).unwrap();
    let mut state = AgentState::new(child_id.to_owned());
    state.status = AgentStatus::AwakeIdle;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    let task = make_child_task(
        task_id,
        parent_id,
        child_id,
        work_item_id,
        TaskStatus::Completed,
    );
    host.runtime_db().tasks().upsert(&task).unwrap();
    child
}

fn add_explicit_peer_message_rule(host: &RuntimeHost, agent_id: &str, peer_id: &str) {
    let mut policy = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(agent_id)
        .unwrap()
        .unwrap()
        .message_policy
        .unwrap();
    policy.revision = policy.revision.saturating_add(1);
    policy.rules.push(AgentMessagePolicyRule {
        principal_kind: AgentMessagePrincipalKind::PeerAgent,
        principal_id: Some(peer_id.to_owned()),
        route: Some("custom_peer_route".into()),
        effect: AgentPolicyEffect::Allow,
    });
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_message_policy(&policy)
        .unwrap();
}

#[tokio::test]
async fn promote_retained_subagent_with_and_without_name_preserves_state_and_survives_restart() {
    let (home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    host.ensure_default_agent_identity().unwrap();
    let _parent_rt = host.default_runtime().await.unwrap();
    let parent_incarnation = host
        .agent_identity_record(&parent_id)
        .unwrap()
        .unwrap()
        .incarnation;

    // Create supervised subagent B with initial display name, AgentHome file, memory,
    // conversation message, open WorkItem, workspace entry, and custom message rule.
    let child_b = create_supervised_child_fixture(
        &host,
        &parent_id,
        "subagent_keep_name",
        Some("Original Worker"),
        "task-parent-b",
        Some("wi-parent-1"),
    );
    add_explicit_peer_message_rule(&host, &child_b.agent_id, "trusted-peer");

    let agent_home = host.agent_data_dir(&child_b.agent_id);
    std::fs::create_dir_all(agent_home.join("memory")).unwrap();
    std::fs::write(agent_home.join("memory/notes.md"), "retained memory note").unwrap();
    std::fs::write(agent_home.join("custom.txt"), "retained home artifact").unwrap();

    let message = MessageEnvelope::new(
        &child_b.agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator-1".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "prior subagent conversation".into(),
        },
    );
    host.runtime_db()
        .messages()
        .append_with_index_changes(&message, &[])
        .unwrap();

    let work_item = WorkItemRecord::new(
        &child_b.agent_id,
        "Long-lived context item",
        WorkItemState::Open,
    );
    let work_item_id = work_item.id.clone();
    host.runtime_db()
        .work_items()
        .insert_new(&work_item)
        .unwrap();

    let ws_dir = home.path().join("workspace-b");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let ws = WorkspaceEntry::new("b-workspace", ws_dir.clone(), None);
    host.runtime_db().workspace_entries().upsert(&ws).unwrap();
    let mut b_state = host
        .runtime_db()
        .agent_states()
        .latest(&child_b.agent_id)
        .unwrap()
        .unwrap();
    b_state.attached_workspaces.push(ws.workspace_id.clone());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&b_state)
        .unwrap();

    // Promote B WITHOUT --name: display name must be retained.
    let res = host
        .promote_agent(
            &child_b.agent_id,
            None,
            None,
            None,
            "authenticated_operator_control",
            None,
        )
        .await
        .unwrap();
    assert!(res.promoted);
    assert!(!res.already_promoted);
    assert_eq!(res.supervision_id, "supervision:task-parent-b");
    assert_eq!(res.supervisor_agent_id, parent_id);
    assert_eq!(res.supervisor_incarnation, Some(parent_incarnation));
    assert_eq!(res.detail.identity.agent_id, child_b.agent_id);
    assert_eq!(res.detail.identity.incarnation, child_b.incarnation);
    assert_eq!(res.detail.identity.name.as_deref(), Some("Original Worker"));
    assert_eq!(res.detail.identity.ownership, AgentOwnership::SelfOwned);
    assert_eq!(
        res.detail.identity.lineage_parent_agent_id.as_deref(),
        Some(parent_id.as_str())
    );
    assert_eq!(res.detail.identity.parent_agent_id, None);
    assert_eq!(res.detail.identity.delegated_from_task_id, None);

    let relations = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(&child_b.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(relations.resolution, AgentCanonicalResolution::Resolved);
    assert_eq!(
        relations.durability.as_ref().unwrap().durability,
        AgentCanonicalDurability::Persistent
    );
    assert_eq!(
        relations.lifecycle_attachment.as_ref().unwrap().attachment,
        AgentLifecycleAttachment::Independent
    );
    assert_eq!(
        relations.lineage.as_ref().unwrap().parent_agent_id,
        parent_id
    );
    let closed_sup = relations.supervision.as_ref().unwrap();
    assert_eq!(closed_sup.state, AgentSupervisionState::Closed);
    assert_eq!(
        closed_sup.close_reason,
        Some(AgentSupervisionCloseReason::Promoted)
    );
    assert_eq!(closed_sup.closed_at, Some(res.closed_at));
    assert_eq!(closed_sup.supervisor_agent_id, parent_id);
    assert_eq!(closed_sup.supervisor_incarnation, Some(parent_incarnation));
    assert_eq!(closed_sup.child_incarnation, Some(child_b.incarnation));

    // Tool capability permissions did NOT expand.
    let cap = relations.capability_policy.as_ref().unwrap();
    assert!(!cap.allows(AgentCapabilityFamily::AgentCreation));
    assert!(!cap.allows(AgentCapabilityFamily::AuthorityExpanding));

    // Derived SupervisingParent grant removed; explicit custom peer rule preserved.
    let msg_policy = relations.message_policy.as_ref().unwrap();
    assert!(!msg_policy
        .rules
        .iter()
        .any(|r| r.principal_kind == AgentMessagePrincipalKind::SupervisingParent));
    assert!(msg_policy.rules.iter().any(|r| {
        r.principal_kind == AgentMessagePrincipalKind::PeerAgent
            && r.principal_id.as_deref() == Some("trusted-peer")
            && r.route.as_deref() == Some("custom_peer_route")
    }));

    // Former supervisor can no longer send via SupervisingParent / supervision_follow_up.
    let stale_sup_send = crate::runtime::AgentMessageDeliveryService::prepare(
        AgentMessageSendRequest {
            target_agent_id: child_b.agent_id.clone(),
            content: MessageBody::Text {
                text: "stale supervision follow-up".into(),
            },
            client_idempotency_key: "stale-sup-key".into(),
            correlation_id: None,
            causation_id: None,
            requested_priority: Some(Priority::Normal),
            forward: false,
            reply_context_id: None,
        },
        AgentMessageCallerContext {
            caller_principal: format!("agent:{parent_id}"),
            caller_agent_id: Some(parent_id.clone()),
            principal_kind: AgentMessagePrincipalKind::SupervisingParent,
            route: "supervision_follow_up".into(),
            origin: MessageOrigin::System {
                subsystem: "agent_message".into(),
            },
            authority_class: AuthorityClass::RuntimeInstruction,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: None,
            current_task_id: None,
            current_work_item_id: None,
            inherited_routing_context: None,
            routing_activation_id: None,
        },
    )
    .unwrap();
    let delivery_result = host.deliver_agent_message(&stale_sup_send, None).await;
    assert!(
        match &delivery_result {
            Err(_) => true,
            Ok(admitted) => admitted.receipt.outcome == AgentMessageDeliveryOutcome::Rejected,
        },
        "stale SupervisingParent send must be rejected, got {delivery_result:?}"
    );

    // Historical task ownership, AgentHome, memory, WorkItem, conversation, and workspace preserved.
    let orig_task = host
        .runtime_db()
        .tasks()
        .latest("task-parent-b")
        .unwrap()
        .unwrap();
    assert_eq!(orig_task.agent_id, parent_id);
    assert_eq!(
        orig_task
            .detail
            .as_ref()
            .and_then(|d| d.get("child_agent_id"))
            .and_then(|v| v.as_str()),
        Some(child_b.agent_id.as_str())
    );
    assert_eq!(
        std::fs::read_to_string(agent_home.join("memory/notes.md")).unwrap(),
        "retained memory note"
    );
    assert_eq!(
        std::fs::read_to_string(agent_home.join("custom.txt")).unwrap(),
        "retained home artifact"
    );
    assert!(host
        .runtime_db()
        .work_items()
        .latest(&work_item_id)
        .unwrap()
        .is_some());
    assert!(host
        .runtime_db()
        .agent_states()
        .latest(&child_b.agent_id)
        .unwrap()
        .unwrap()
        .attached_workspaces
        .contains(&ws.workspace_id));
    assert!(host
        .runtime_db()
        .messages()
        .all(Some(&child_b.agent_id))
        .unwrap()
        .iter()
        .any(|m| m.id == message.id));

    // Continue conversation on promoted B using its original ID.
    let promoted_rt = host
        .get_agent_for_operator_prompt(&child_b.agent_id)
        .await
        .unwrap();
    promoted_rt
        .enqueue(MessageEnvelope::new(
            &child_b.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator-1".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "hello promoted agent".into(),
            },
        ))
        .await
        .unwrap();

    // Promote a second subagent B2 WITH --name: updates display name only, keeps ID & incarnation.
    let child_b2 = create_supervised_child_fixture(
        &host,
        &parent_id,
        "subagent_rename_on_promote",
        Some("Old Name"),
        "task-parent-b2",
        None,
    );
    let res2 = host
        .promote_agent(
            &child_b2.agent_id,
            Some("New Standalone Name"),
            None,
            None,
            "authenticated_operator_control",
            None,
        )
        .await
        .unwrap();
    assert!(res2.promoted);
    assert_eq!(res2.detail.identity.agent_id, child_b2.agent_id);
    assert_eq!(res2.detail.identity.incarnation, child_b2.incarnation);
    assert_eq!(
        res2.detail.identity.name.as_deref(),
        Some("New Standalone Name")
    );

    // Stop former supervisor A: promoted B remains active and unaffected.
    host.control_public_agent(&parent_id, ControlAction::Stop)
        .await
        .unwrap();
    let b_after_stop = host
        .agent_identity_record(&child_b.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(b_after_stop.status, AgentRegistryStatus::Active);
    assert_eq!(b_after_stop.ownership(), AgentOwnership::SelfOwned);

    // Restart (shutdown + reopen RuntimeHost on same home dir): promoted B stays independent!
    host.shutdown().await.unwrap();
    let reopened = test_host_at(home.path());
    let detail_after_restart = reopened.operator_agent_detail(&child_b.agent_id).unwrap();
    assert_eq!(detail_after_restart.identity.agent_id, child_b.agent_id);
    assert_eq!(
        detail_after_restart.identity.incarnation,
        child_b.incarnation
    );
    assert_eq!(
        detail_after_restart.identity.ownership,
        AgentOwnership::SelfOwned
    );
    assert_eq!(
        detail_after_restart
            .canonical_relations
            .lifecycle_attachment
            .as_ref()
            .unwrap()
            .attachment,
        AgentLifecycleAttachment::Independent
    );
    assert_eq!(
        detail_after_restart
            .canonical_relations
            .durability
            .as_ref()
            .unwrap()
            .durability,
        AgentCanonicalDurability::Persistent
    );
    assert_eq!(
        detail_after_restart
            .canonical_relations
            .supervision
            .as_ref()
            .unwrap()
            .close_reason,
        Some(AgentSupervisionCloseReason::Promoted)
    );
    assert!(reopened
        .runtime_db()
        .work_items()
        .latest(&work_item_id)
        .unwrap()
        .is_some());
    assert!(reopened
        .runtime_db()
        .messages()
        .all(Some(&child_b.agent_id))
        .unwrap()
        .iter()
        .any(|m| m.id == message.id));
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn promote_rejects_executing_inflight_and_unsettled_then_succeeds_after_clear() {
    let (_home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    host.ensure_default_agent_identity().unwrap();

    let child = create_supervised_child_fixture(
        &host,
        &parent_id,
        "subagent_busy_matrix",
        Some("Busy Subagent"),
        "task-busy-orig",
        None,
    );

    let assert_unchanged = || {
        let id = host
            .runtime_db()
            .agent_identities()
            .latest(&child.agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(id.ownership(), AgentOwnership::ParentSupervised);
        assert_eq!(id.name.as_deref(), Some("Busy Subagent"));
        assert_eq!(id.incarnation, child.incarnation);
        let rel = host
            .runtime_db()
            .agent_canonical_relations()
            .latest(&child.agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            rel.supervision.as_ref().unwrap().state,
            AgentSupervisionState::Active
        );
        assert_eq!(
            rel.lifecycle_attachment.as_ref().unwrap().attachment,
            AgentLifecycleAttachment::SupervisionAttached
        );
        let task = host
            .runtime_db()
            .tasks()
            .latest("task-busy-orig")
            .unwrap()
            .unwrap();
        assert_eq!(task.agent_id, parent_id);
        assert_eq!(
            task.detail
                .as_ref()
                .and_then(|d| d.get("child_agent_id"))
                .and_then(|v| v.as_str()),
            Some(child.agent_id.as_str())
        );
    };

    // 1. Executing state: AwakeRunning + current_run_id
    let mut running_state = host
        .runtime_db()
        .agent_states()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap();
    running_state.status = AgentStatus::AwakeRunning;
    running_state.current_run_id = Some("run-active-1".into());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&running_state)
        .unwrap();

    let err = host
        .promote_agent(
            &child.agent_id,
            Some("Should Not Apply"),
            None,
            None,
            "operator",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PublicAgentError::PromoteBlocked { blocker, .. } if blocker == "runtime_execution_or_wake"),
        "expected runtime_execution_or_wake blocker, got {err:?}"
    );
    assert_unchanged();
    let still_running = host
        .runtime_db()
        .agent_states()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(still_running.status, AgentStatus::AwakeRunning);
    assert_eq!(
        still_running.current_run_id.as_deref(),
        Some("run-active-1")
    );

    // Clear running state -> back to AwakeIdle
    running_state.status = AgentStatus::AwakeIdle;
    running_state.current_run_id = None;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&running_state)
        .unwrap();

    // 2a. Accepted invocation still in flight: inbound task running
    let mut inflight_task = make_child_task(
        "task-inflight-1",
        &parent_id,
        &child.agent_id,
        None,
        TaskStatus::Running,
    );
    host.runtime_db().tasks().upsert(&inflight_task).unwrap();

    let err = host
        .promote_agent(
            &child.agent_id,
            Some("Should Not Apply"),
            None,
            None,
            "operator",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PublicAgentError::PromoteBlocked { blocker, .. } if blocker == "inbound_invocation"),
        "expected inbound_invocation blocker, got {err:?}"
    );
    assert_unchanged();
    assert_eq!(
        host.runtime_db()
            .tasks()
            .latest("task-inflight-1")
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Running
    );

    // 2b. Queued input on B (invocation accepted & queued before execution finishes)
    inflight_task.status = TaskStatus::Completed;
    host.runtime_db().tasks().upsert(&inflight_task).unwrap();
    let queued_entry = QueueEntryRecord {
        message_id: "msg-queued-1".into(),
        agent_id: child.agent_id.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    host.runtime_db()
        .queue_entries()
        .upsert(&queued_entry)
        .unwrap();

    let err = host
        .promote_agent(
            &child.agent_id,
            Some("Should Not Apply"),
            None,
            None,
            "operator",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PublicAgentError::PromoteBlocked { blocker, .. } if blocker == "queued_or_claimed_input"),
        "expected queued_or_claimed_input blocker, got {err:?}"
    );
    assert_unchanged();

    let mut processed_entry = queued_entry;
    processed_entry.status = QueueEntryStatus::Processed;
    host.runtime_db()
        .queue_entries()
        .upsert(&processed_entry)
        .unwrap();

    // 3. Execution finished, task completed, but result NOT YET SETTLED (owned by parent A, task targeting B).
    let now = Utc::now();
    let pending_settlement = TaskResultSettlementRecord {
        result_identity: "res-pending-1".into(),
        agent_id: parent_id.clone(),
        task_id: "task-inflight-1".into(),
        message_id: "msg-result-1".into(),
        work_item_id: None,
        rejoin_generation: 1,
        source: TaskRejoinSource::ParentTurn {
            parent_turn_id: "turn-parent-1".into(),
        },
        task_status: "completed".into(),
        state: TaskResultSettlementState::PersistedPending,
        activation_id: None,
        disposition: None,
        created_at: now,
        updated_at: now,
        admitted_at: None,
        settled_at: None,
        deferred_reason: None,
        deferred_at: None,
        next_recheck_at: None,
        recovery_epoch: 0,
        recovery_attempts: 0,
        last_recovery_root_attempt_id: None,
        last_recovery_admitted_at: None,
        recovery_paused_at: None,
        recovery_diagnostic_at: None,
        source_projection: None,
        reply_projection: None,
    };
    host.runtime_db()
        .transaction(|tx| {
            holon_storage::task_result_settlement::insert_pending_tx(tx, &pending_settlement)?;
            Ok(())
        })
        .unwrap();

    let err = host
        .promote_agent(
            &child.agent_id,
            Some("Should Not Apply"),
            None,
            None,
            "operator",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PublicAgentError::PromoteBlocked { blocker, .. } if blocker == "pending_result_settlement"),
        "expected pending_result_settlement blocker, got {err:?}"
    );
    assert_unchanged();

    let settlement_still_pending = host
        .runtime_db()
        .with_read(|conn| {
            holon_storage::task_result_settlement::latest_for_message_on(conn, "msg-result-1")
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        settlement_still_pending.state,
        TaskResultSettlementState::PersistedPending
    );

    // Settle the result normally (once!) via task_result_settlements.
    let settled_at = Utc::now();
    host.runtime_db()
        .transaction(|tx| {
            let mut settled = pending_settlement.clone();
            settled.state = TaskResultSettlementState::Settled;
            settled.disposition = Some(TaskResultSettlementDisposition::ModelDelivered);
            settled.settled_at = Some(settled_at);
            settled.updated_at = settled_at;
            let payload = serde_json::to_string(&settled)?;
            tx.execute(
                "UPDATE task_result_settlements
                 SET state = 'settled', disposition = 'model_delivered', settled_at = ?2, updated_at = ?2, payload_json = ?3
                 WHERE result_identity = ?1",
                rusqlite::params![
                    settled.result_identity,
                    holon_storage::codec::timestamp(settled_at),
                    payload
                ],
            )?;
            Ok(())
        })
        .unwrap();

    // Still not auto-promoted: must remain ParentSupervised until explicit retry!
    assert_unchanged();

    // Also attach a supervised grandchild C under B (settled) to prove child C does NOT block!
    let grandchild_c = create_supervised_child_fixture(
        &host,
        &child.agent_id,
        "subagent_grandchild_c",
        Some("Grandchild C"),
        "task-b-to-c",
        None,
    );

    // Explicit retry now SUCCEEDS!
    let promoted = host
        .promote_agent(
            &child.agent_id,
            Some("Cleared And Promoted"),
            None,
            None,
            "operator",
            None,
        )
        .await
        .unwrap();
    assert!(promoted.promoted);
    assert_eq!(
        promoted.detail.identity.name.as_deref(),
        Some("Cleared And Promoted")
    );
    let settlement_count: i64 = host
        .runtime_db()
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM task_result_settlements WHERE task_id = 'task-inflight-1' AND state = 'settled'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(settlement_count, 1);
    let b_children = host
        .runtime_db()
        .list_subagents(&child.agent_id, 20, None, false)
        .unwrap();
    assert_eq!(b_children.subagents.len(), 1);
    assert_eq!(b_children.subagents[0].agent_id, grandchild_c.agent_id);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn promote_projection_roster_and_subagent_hierarchy_a_b_c_immediate_and_after_restart() {
    let (home, host) = test_host();
    let parent_a = host.config().default_agent_id.clone();
    host.ensure_default_agent_identity().unwrap();
    let mut a_state = AgentState::new(parent_a.clone());
    a_state.status = AgentStatus::AwakeIdle;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&a_state)
        .unwrap();

    // A supervises B (silent/idle), B supervises C (active with open work item) and D (idle/folded).
    let child_b = create_supervised_child_fixture(
        &host,
        &parent_a,
        "subagent_mid_b",
        Some("Mid B"),
        "task-a-b",
        None,
    );
    let child_c = {
        let mut child = AgentIdentityRecord::new(
            "subagent_leaf_c",
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(child_b.agent_id.clone()),
            Some("task-b-c".into()),
        )
        .with_lineage_parent_agent_id(Some(child_b.agent_id.clone()));
        child.name = Some("Active C".into());
        child.durability = Some(AgentDurability::Ephemeral);
        let relations = supervised_creation_records(&child, &child_b.agent_id, "task-b-c", None);
        host.runtime_db()
            .agent_identities()
            .create_with_relations(&child, &relations)
            .unwrap();
        let mut state = AgentState::new(child.agent_id.clone());
        state.status = AgentStatus::AwakeIdle;
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)
            .unwrap();
        host.runtime_db()
            .tasks()
            .upsert(&make_child_task(
                "task-b-c",
                &child_b.agent_id,
                &child.agent_id,
                None,
                TaskStatus::Completed,
            ))
            .unwrap();
        host.runtime_db()
            .work_items()
            .insert_new(&WorkItemRecord::new(
                &child.agent_id,
                "Active child work",
                WorkItemState::Open,
            ))
            .unwrap();
        host.cache_agent_identity(&child).unwrap();
        child
    };
    let child_d = create_supervised_child_fixture(
        &host,
        &child_b.agent_id,
        "subagent_leaf_d",
        Some("Folded D"),
        "task-b-d",
        None,
    );

    // Before promotion: A lists B, B lists C & D; silent B is NOT top-level hot independent.
    let a_subs_before = host
        .runtime_db()
        .list_subagents(&parent_a, 20, None, false)
        .unwrap();
    assert_eq!(a_subs_before.subagents.len(), 1);
    assert_eq!(a_subs_before.subagents[0].agent_id, child_b.agent_id);

    let before_snapshot = host.agent_roster_snapshot().unwrap();
    assert!(
        !before_snapshot
            .agents
            .iter()
            .any(|entry| entry.agent.identity.agent_id == child_b.agent_id),
        "silent supervised B must be folded before promotion"
    );
    let c_before = before_snapshot
        .agents
        .iter()
        .find(|entry| entry.agent.identity.agent_id == child_c.agent_id)
        .expect("active C is in hot roster");
    assert_eq!(
        c_before.agent.roster.direct_supervisor_agent_id.as_deref(),
        Some(child_b.agent_id.as_str())
    );
    assert_eq!(
        c_before.agent.roster.root_supervisor_agent_id.as_deref(),
        Some(parent_a.as_str())
    );

    // Promote B without restart!
    let res = host
        .promote_agent(&child_b.agent_id, None, None, None, "operator", None)
        .await
        .unwrap();
    assert!(res.promoted);

    let assert_post_promote_projections = |h: &RuntimeHost| {
        let snapshot = h.agent_roster_snapshot().unwrap();
        let b_entries: Vec<_> = snapshot
            .agents
            .iter()
            .filter(|entry| entry.agent.identity.agent_id == child_b.agent_id)
            .collect();
        assert_eq!(b_entries.len(), 1, "B must appear exactly once in roster");
        let b_roster = &b_entries[0].agent.roster;
        assert_eq!(
            b_roster.lifecycle_attachment,
            AgentLifecycleAttachment::Independent
        );
        assert_eq!(b_roster.direct_supervisor_agent_id, None);
        assert_eq!(b_roster.root_supervisor_agent_id, None);
        assert_eq!(b_roster.folded_subagent_count, 1);

        let a_entry = snapshot
            .agents
            .iter()
            .find(|entry| entry.agent.identity.agent_id == parent_a)
            .unwrap();
        assert_eq!(a_entry.agent.roster.folded_subagent_count, 0);

        let c_entry = snapshot
            .agents
            .iter()
            .find(|entry| entry.agent.identity.agent_id == child_c.agent_id)
            .unwrap();
        assert_eq!(
            c_entry.agent.roster.lifecycle_attachment,
            AgentLifecycleAttachment::SupervisionAttached
        );
        assert_eq!(
            c_entry.agent.roster.direct_supervisor_agent_id.as_deref(),
            Some(child_b.agent_id.as_str())
        );
        assert_eq!(
            c_entry.agent.roster.root_supervisor_agent_id.as_deref(),
            Some(child_b.agent_id.as_str())
        );

        let b_proj = h
            .agent_projection_snapshot(&child_b.agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            b_proj.agent.roster.lifecycle_attachment,
            AgentLifecycleAttachment::Independent
        );
        assert_eq!(b_proj.agent.roster.direct_supervisor_agent_id, None);

        let a_subs = h
            .runtime_db()
            .list_subagents(&parent_a, 20, None, false)
            .unwrap();
        assert!(a_subs.subagents.is_empty());
        let b_subs = h
            .runtime_db()
            .list_subagents(&child_b.agent_id, 20, None, false)
            .unwrap();
        let b_sub_ids: Vec<_> = b_subs
            .subagents
            .iter()
            .map(|s| s.agent_id.as_str())
            .collect();
        assert_eq!(
            b_sub_ids,
            vec![child_c.agent_id.as_str(), child_d.agent_id.as_str()]
        );

        let rel = h
            .runtime_db()
            .agent_canonical_relations()
            .latest(&child_b.agent_id)
            .unwrap()
            .unwrap();
        assert!(!rel
            .capability_policy
            .as_ref()
            .unwrap()
            .allows(AgentCapabilityFamily::AgentCreation));
        assert!(!rel
            .capability_policy
            .as_ref()
            .unwrap()
            .allows(AgentCapabilityFamily::AuthorityExpanding));
    };

    // Immediate first read (no restart!).
    assert_post_promote_projections(&host);

    let list_entries = host.list_agent_entries().await.unwrap();
    let b_list: Vec<_> = list_entries
        .iter()
        .filter(|e| e.identity.agent_id == child_b.agent_id)
        .collect();
    assert_eq!(b_list.len(), 1);
    assert_eq!(
        b_list[0].roster.lifecycle_attachment,
        AgentLifecycleAttachment::Independent
    );
    assert_eq!(b_list[0].roster.direct_supervisor_agent_id, None);
    assert_eq!(b_list[0].roster.root_supervisor_agent_id, None);
    assert_eq!(b_list[0].roster.folded_subagent_count, 1);

    // Historical creation tree still traces A -> B -> {C, D}!
    let tree = host.operator_agent_tree().await.unwrap();
    let a_node = tree
        .roots
        .iter()
        .find(|n| n.agent.identity.agent_id == parent_a)
        .expect("A is root in lineage tree");
    let b_node = a_node
        .children
        .iter()
        .find(|n| n.agent.identity.agent_id == child_b.agent_id)
        .expect("B remains under A in historical lineage tree");
    assert_eq!(b_node.children.len(), 2);

    // Restart and verify identical results.
    host.shutdown().await.unwrap();
    let reopened = test_host_at(home.path());
    assert_post_promote_projections(&reopened);
    let tree_after = reopened.operator_agent_tree().await.unwrap();
    let a_node_after = tree_after
        .roots
        .iter()
        .find(|n| n.agent.identity.agent_id == parent_a)
        .unwrap();
    assert!(a_node_after
        .children
        .iter()
        .any(|n| n.agent.identity.agent_id == child_b.agent_id));
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn promote_atomicity_rollback_idempotent_replay_and_mismatch_rejections() {
    let (_home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    host.ensure_default_agent_identity().unwrap();

    let child = create_supervised_child_fixture(
        &host,
        &parent_id,
        "subagent_atomic_test",
        Some("Before Promote"),
        "task-atomic-1",
        None,
    );

    // 1. Inject pre-commit failure -> complete rollback, zero partial state!
    host.fail_next_agent_promote_before_commit();
    let err = host
        .promote_agent(
            &child.agent_id,
            Some("Rolled Back Name"),
            None,
            None,
            "operator",
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, PublicAgentError::Runtime(_)));

    let after_rollback_id = host
        .runtime_db()
        .agent_identities()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        after_rollback_id.ownership(),
        AgentOwnership::ParentSupervised
    );
    assert_eq!(after_rollback_id.name.as_deref(), Some("Before Promote"));
    assert_eq!(after_rollback_id.revision, child.revision);
    let after_rollback_rel = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        after_rollback_rel.supervision.as_ref().unwrap().state,
        AgentSupervisionState::Active
    );
    assert_eq!(
        after_rollback_rel.durability.as_ref().unwrap().durability,
        AgentCanonicalDurability::Ephemeral
    );
    assert_eq!(
        after_rollback_rel
            .lifecycle_attachment
            .as_ref()
            .unwrap()
            .attachment,
        AgentLifecycleAttachment::SupervisionAttached
    );

    // 2. Normal promote succeeds.
    let first = host
        .promote_agent(
            &child.agent_id,
            Some("Promoted Name"),
            Some(child.incarnation),
            Some("supervision:task-atomic-1"),
            "operator",
            None,
        )
        .await
        .unwrap();
    assert!(first.promoted);
    assert!(!first.already_promoted);
    let promoted_sup_rev = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap()
        .supervision
        .unwrap()
        .revision;

    // 3. Subsequent rename must NOT be overwritten by retrying the completed promotion!
    let renamed = host
        .rename_agent(&child.agent_id, "Renamed Later", "operator", None)
        .await
        .unwrap();
    assert_eq!(renamed.identity.name.as_deref(), Some("Renamed Later"));
    let rev_after_rename = host
        .runtime_db()
        .agent_identities()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap()
        .revision;

    for (exp_inc, exp_sup) in [
        (Some(child.incarnation), Some("supervision:task-atomic-1")),
        (None, None),
    ] {
        let replay = host
            .promote_agent(
                &child.agent_id,
                Some("Promoted Name"),
                exp_inc,
                exp_sup,
                "operator",
                None,
            )
            .await
            .unwrap();
        assert!(!replay.promoted);
        assert!(replay.already_promoted);
        assert_eq!(replay.closed_at, first.closed_at);
        assert_eq!(
            replay.detail.identity.name.as_deref(),
            Some("Renamed Later")
        );
        assert_eq!(
            host.runtime_db()
                .agent_identities()
                .latest(&child.agent_id)
                .unwrap()
                .unwrap()
                .revision,
            rev_after_rename
        );
        assert_eq!(
            host.runtime_db()
                .agent_canonical_relations()
                .latest(&child.agent_id)
                .unwrap()
                .unwrap()
                .supervision
                .unwrap()
                .revision,
            promoted_sup_rev
        );
    }

    // 4. Reject ordinary independent agent, wrong incarnation, wrong supervision ID!
    let ordinary = host.create_named_agent("ordinary-ind", None).await.unwrap();
    let err = host
        .promote_agent(&ordinary.agent_id, None, None, None, "operator", None)
        .await
        .unwrap_err();
    assert!(matches!(err, PublicAgentError::PromoteForbidden { .. }));

    let err = host
        .promote_agent(
            &child.agent_id,
            None,
            Some(child.incarnation + 1),
            Some("supervision:task-atomic-1"),
            "operator",
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, PublicAgentError::PromoteForbidden { .. }));

    let err = host
        .promote_agent(
            &child.agent_id,
            None,
            Some(child.incarnation),
            Some("supervision:different-edge"),
            "operator",
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, PublicAgentError::PromoteForbidden { .. }));

    // 5. Recreated identity (incarnation = 2) with stale binding must NEVER be treated as replay!
    let mut recreated = AgentIdentityRecord::new(
        "recreated-agent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    recreated.incarnation = 2;
    recreated.durability = Some(AgentDurability::Persistent);
    let ind_rel = crate::runtime_db::agent_relations::independent_creation_records(
        &recreated,
        None,
        AgentCanonicalDurability::Persistent,
    );
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&recreated, &ind_rel)
        .unwrap();
    host.cache_agent_identity(&recreated).unwrap();
    let err = host
        .promote_agent(
            &recreated.agent_id,
            None,
            Some(1),
            Some("supervision:old"),
            "operator",
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, PublicAgentError::PromoteForbidden { .. }));

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn promote_invalidates_stale_candidates_reminders_and_races_cleanly_with_deletion() {
    let (_home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    host.ensure_default_agent_identity().unwrap();
    let parent_rt = host.default_runtime().await.unwrap();

    // 1. Stale cleanup candidate, observation, pending reminder, and stale deletion request.
    let child = create_supervised_child_fixture(
        &host,
        &parent_id,
        "subagent_stale_cleanup",
        Some("Stale Target"),
        "task-stale-1",
        None,
    );

    let t0 = Utc::now() - chrono::Duration::days(8);
    host.runtime_db()
        .scan_subagent_reminder_round(32, t0, true)
        .unwrap();
    let t_due = t0 + chrono::Duration::days(7) + chrono::Duration::minutes(1);
    host.runtime_db()
        .scan_subagent_reminder_round(32, t_due, true)
        .unwrap();
    let pending_before = host
        .runtime_db()
        .pending_subagent_reminders(None, 16)
        .unwrap();
    assert_eq!(pending_before.len(), 1);
    let captured_reminder = pending_before[0].clone();

    let candidates_before = host
        .runtime_db()
        .list_subagents(&parent_id, 20, None, true)
        .unwrap();
    assert_eq!(candidates_before.subagents.len(), 1);
    let stale_incarnation = candidates_before.subagents[0].incarnation;

    // Promote B!
    let res = host
        .promote_agent(&child.agent_id, None, None, None, "operator", None)
        .await
        .unwrap();
    assert!(res.promoted);

    // Stale reminder is invalidated before delivery (both outbox check and runtime enqueue check!).
    assert!(!host
        .runtime_db()
        .subagent_reminder_is_current(&captured_reminder, Utc::now())
        .unwrap());
    let enqueue_err = parent_rt.enqueue(captured_reminder).await.unwrap_err();
    assert!(
        format!("{enqueue_err:#}").contains("subagent_reminder_stale"),
        "expected stale reminder rejection on enqueue, got {enqueue_err:#}"
    );
    let obs_count: i64 = host
        .runtime_db()
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM subagent_cleanup_observations WHERE child_agent_id = ?1",
                [&child.agent_id],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(obs_count, 0);

    // Stale parent deletion and shared safe cleanup (#5534) both reject promoted B.
    assert!(host
        .begin_parent_agent_deletion(&parent_rt, &child.agent_id, stale_incarnation)
        .await
        .is_err());
    let preflight = host
        .preflight_control_plane_agent_cleanup(&child.agent_id, stale_incarnation)
        .await
        .unwrap();
    assert_eq!(
        preflight.verdict,
        crate::types::AgentCleanupPreflightVerdict::NotApplicable
    );
    assert!(!preflight.safe_to_submit);
    let cleanup_err = host
        .begin_control_plane_agent_cleanup(
            &child.agent_id,
            stale_incarnation,
            "operator",
            Some(&parent_id),
        )
        .await
        .expect_err("shared safe cleanup must reject promoted independent agent");
    assert!(
        matches!(cleanup_err, PublicAgentError::DeleteForbidden { .. }),
        "expected DeleteForbidden from shared safe cleanup, got {cleanup_err:?}"
    );

    // Independent operator delete contract STILL works on promoted B.
    let (del_id, _del_job, created) = host
        .begin_public_agent_deletion(&child.agent_id, false, "operator")
        .await
        .unwrap();
    assert!(created);
    assert_eq!(del_id.status, AgentRegistryStatus::Deleting);

    // 2. Concurrent promote vs parent deletion race: at most one succeeds!
    for round in 0..5 {
        let race_id = format!("subagent_race_{round}");
        let race_task = format!("task-race-{round}");
        let race_child = create_supervised_child_fixture(
            &host,
            &parent_id,
            &race_id,
            Some("Race Child"),
            &race_task,
            None,
        );
        let (promote_res, delete_res) = tokio::join!(
            host.promote_agent(&race_child.agent_id, None, None, None, "operator", None),
            host.begin_parent_agent_deletion(
                &parent_rt,
                &race_child.agent_id,
                race_child.incarnation
            ),
        );
        assert!(
            !(promote_res.is_ok() && delete_res.is_ok()),
            "round {round}: promote and parent deletion must never both succeed"
        );
        assert!(
            promote_res.is_ok() || delete_res.is_ok(),
            "round {round}: one of promote ({promote_res:?}) or delete ({delete_res:?}) should succeed"
        );
        let final_id = host
            .runtime_db()
            .agent_identities()
            .latest(&race_child.agent_id)
            .unwrap()
            .unwrap();
        if promote_res.is_ok() {
            assert_eq!(final_id.status, AgentRegistryStatus::Active);
            assert_eq!(final_id.ownership(), AgentOwnership::SelfOwned);
        } else {
            assert!(matches!(
                final_id.status,
                AgentRegistryStatus::Deleting | AgentRegistryStatus::Deleted
            ));
        }
    }

    host.shutdown().await.unwrap();
}
