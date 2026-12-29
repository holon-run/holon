use super::{latest, terminal_reply_tests::dropped_reply, LifecycleHarness};
use crate::runtime::{PrepareWaitForOutcome, WaitForRegistrationOutcome, WaitForWakeKind};
use crate::runtime_db::task_result_settlement::{
    TaskResultSettlementDisposition, TaskResultSettlementState,
};
use anyhow::Context;

#[tokio::test(start_paused = true)]
async fn dropped_reply_entrypoints_do_not_access_audit_events() -> anyhow::Result<()> {
    for history in [1_000_i64, 10_000] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let (owner, task, reply_id) = dropped_reply(&harness, true).await;
        let db = runtime.runtime_db();
        let record = latest(runtime, task.parent_message_id.as_deref().unwrap());
        let due = record.next_recheck_at.unwrap();
        db.transaction(|tx| {
            let inserted = tx.execute(
                "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < ?1)
                 INSERT INTO audit_events (audit_event_id, agent_id, kind, created_at, data_json)
                 SELECT 'audit-noise-' || n, 'default',
                     CASE WHEN n % 2 = 0 THEN 'scheduler_authority_input_rejected'
                          ELSE 'unrelated' END,
                     ?2,
                     json_object('data', json_object(
                         'message_id', ?3 || '-unrelated-' || n,
                         'agent_id', 'default',
                         'reason', 'canonical_internal_followup_work_item_not_runnable',
                         'queue_disposition', 'dropped'))
                 FROM seq",
                rusqlite::params![history, due.to_rfc3339(), reply_id],
            )?;
            assert_eq!(inserted, history as usize);
            // Install a database-wide access trap so the real pooled preparation
            // and asynchronous writer connections are all covered. Keep the
            // populated history; resolving the old name to read it fails at
            // SQLite statement preparation, before any scan can run.
            tx.execute_batch(
                "ALTER TABLE audit_events RENAME TO audit_history_fixture;
                 CREATE VIEW audit_events AS SELECT * FROM audit_history_fixture
                 WHERE audit_events_access_is_forbidden();",
            )?;
            Ok(())
        })
        .context("install audit access trap")?;
        let conn = db
            .connection()
            .context("open positive-control connection")?;
        let error = conn
            .prepare("SELECT data_json FROM audit_events WHERE kind = 'scheduler_authority_input_rejected'")
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("audit_events_access_is_forbidden"),
            "{error}"
        );
        drop(conn);

        assert!(db
            .task_result_settlements()
            .recovery_can_converge(&record, due)
            .context("recovery_can_converge")?);
        assert!(!db
            .task_result_settlements()
            .exact_source_is_available_for_test(&record)
            .context("exact_source_is_available_tx")?);
        assert!(matches!(
            runtime
                .prepare_wait_for_outcome(
                    "default",
                    Some(owner.id),
                    WaitForWakeKind::TaskResult,
                    Some(task.id),
                    "late exact wait".into(),
                    None,
                )
                .await
                .context("PrepareWaitFor")?,
            PrepareWaitForOutcome::Immediate(
                WaitForRegistrationOutcome::TaskResultUnavailable {
                    reason,
                    ..
                }
            ) if reason == "terminal_reply_source_unavailable"
        ));
        assert!(runtime
            .converge_task_result(&record, due, false)
            .await
            .context("ConvergeRecovery")?);
        let settled = latest(runtime, &record.message_id);
        assert_eq!(settled.state, TaskResultSettlementState::Settled);
        assert_eq!(
            settled.disposition,
            Some(TaskResultSettlementDisposition::InvalidOrStale)
        );
        assert_eq!(settled.next_recheck_at, None);
    }
    Ok(())
}
