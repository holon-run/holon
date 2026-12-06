use super::tests::{at, legacy, request, scope, task};
use super::*;
use crate::{
    config::StateMemoryLimits,
    runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    runtime_db::evidence,
    types::{
        AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
        MessageKind, MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus, TaskKind,
        TaskStatus,
    },
};
const TASK: &str = "fixed-original-running-task";
const SOURCE: &str = "fixed-original-running-source";
fn original(tx: &Transaction<'_>) -> Result<()> {
    let mut value = task(TASK, TaskStatus::Queued);
    value.kind = TaskKind::ActorInvocation;
    value.detail = Some(serde_json::json!({"rejoin_obligation_id":TASK,"rejoin_generation":1}));
    repositories::upsert_task_tx(tx, &value)?;
    let mut source = MessageEnvelope::new(
        &scope().agent_id,
        MessageKind::TaskStatus,
        MessageOrigin::Task {
            task_id: TASK.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original pending Running".into(),
        },
    );
    source.id = SOURCE.into();
    source.turn_id = Some("original-running-preallocated-turn".into());
    source.created_at = at() + chrono::Duration::seconds(1);
    source.task_id = Some(TASK.into());
    source.admission_context = Some(AdmissionContext::RuntimeOwned);
    source.delivery_surface = Some(MessageDeliverySurface::TaskRejoin);
    source.metadata = Some(
        serde_json::json!({"task_id":TASK,"task_kind":"actor_invocation","task_status":"running","task_detail":value.detail}),
    );
    source.normalize_admission_fields();
    let (source, _) = evidence::append_message_tx(tx, &source)?;
    repositories::upsert_queue_entry_tx(
        tx,
        &QueueEntryRecord {
            message_id: source.id,
            agent_id: scope().agent_id,
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: source.created_at,
            updated_at: source.created_at,
        },
    )?;
    let state = AgentState::new(&scope().agent_id);
    evidence::upsert_agent_state_tx(tx, &state)?;
    Ok(())
}
#[test]
fn receipt_running_frontier_fences_canonical_changes_without_body_reads() -> Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let (_home, db) = legacy(true, original)?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let scope = scope();
    let request = request();
    db.transaction(|tx| {
        let mut material = read_preparation::TaskReadMaterial::new(&scope, &request, Some(&ledger));
        let frontier = running_sources::prepare_frontier_tx(tx, &scope, &mut material)?;
        assert_eq!(frontier.len(), 1);
        tx.authorizer(Some(|context: AuthContext<'_>| match context.action {
            AuthAction::Read {
                table_name: "tasks" | "messages",
                column_name: "payload_json",
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }));
        let result = (|| -> Result<()> {
            assert!(running_sources::frontier_matches_tx(tx, &scope, &frontier)?);
            tx.execute(
                "UPDATE tasks SET task_publication_revision=task_publication_revision+1
                 WHERE task_id=?1",
                [TASK],
            )?;
            assert!(!running_sources::frontier_matches_tx(
                tx, &scope, &frontier
            )?);
            Ok(())
        })();
        tx.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        result
    })?;
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn running_selector_does_not_revisit_inactive_canonical_history() -> Result<()> {
    use rusqlite::StatementStatus;
    let (_home, db) = legacy(true, original)?;
    db.transaction(|tx| {
        let mut steps = Vec::new();
        for (start, end) in [(1, 100), (101, 10_000)] {
            tx.execute(
                "WITH RECURSIVE seq(n) AS (SELECT ?1 UNION ALL SELECT n+1 FROM seq WHERE n<?2)
                 INSERT INTO messages(evidence_id,agent_id,message_id,task_id,created_at,
                   kind,payload_json,identity_incarnation,input_evidence_revision)
                 SELECT 'inactive-history-'||n,agent_id,'inactive-history-'||n,task_id,
                   created_at,kind,json_set(payload_json,'$.id','inactive-history-'||n),
                   identity_incarnation,input_evidence_revision
                 FROM seq CROSS JOIN messages WHERE evidence_id=?3",
                params![start, end, SOURCE],
            )?;
            let mut statement = tx.prepare(&running_sources::frontier_select())?;
            let ids = statement
                .query_map(
                    params![scope().agent_id, scope().identity_incarnation],
                    |row| row.get::<_, String>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(ids, [SOURCE]);
            steps.push(statement.get_status(StatementStatus::VmStep));
        }
        assert_eq!(
            steps[0], steps[1],
            "Running selector revisited inactive history"
        );
        Ok(())
    })
}
