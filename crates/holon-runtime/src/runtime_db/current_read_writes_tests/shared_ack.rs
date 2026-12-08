use super::*;
use crate::runtime_db::{
    current_read_writes::CurrentRecord, evidence::append_audit_event_ack_tx,
    transitions::AuditEventAck,
};

fn acknowledge(
    f: &Fixture,
    ledger: &InputEvidenceBudgetLedger,
    event: &AuditEvent,
    original_writer: bool,
    tamper: Option<bool>,
) -> Result<(CommittedCurrentWrites, AuditEventAck)> {
    f.db.transaction(|tx| {
        let native = NativeInputWriteProof::prepare_tx(tx, &f.scope, |_| Ok(()))?
            .context("original Native source")?;
        let current = OriginalCurrentWrites::prepare(tx, &f.scope, ledger, |visit| {
            visit(CurrentFamily::Event, &event.id)
        })?
        .context("Current schema")?;
        let source = if original_writer {
            append_audit_event_ack_tx(tx, Some(&f.scope.agent_id), event)?.0
        } else {
            AuditEventAck::new(append_audit_event_tx(tx, Some(&f.scope.agent_id), event)?.0)?
        };
        if let Some(foreign_owner) = tamper {
            if foreign_owner {
                tx.execute(
                    "UPDATE audit_events SET agent_id='foreign' WHERE audit_event_id=?1",
                    [&event.id],
                )?;
            } else {
                tx.execute(
                    "UPDATE audit_events SET data_json=json_set(data_json,'$.data.body','tampered') WHERE audit_event_id=?1",
                    [&event.id],
                )?;
            }
        }
        let writes = current.finish_with_audit_acks(std::slice::from_ref(&source), |visit| {
            visit(CurrentFamily::Event, &event.id)
        })?;
        native.finish_delta_tx(tx, &mut Default::default())?;
        Ok((writes, source))
    })
}

#[test]
fn current_shared_audit_ack_keeps_wire_and_last_original_holder_without_body_clone() -> Result<()> {
    let f = Fixture::new()?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let event = AuditEvent::legacy(
        "shared-audit",
        serde_json::json!({
            "nested": vec!["原始正文 \\\"{}[]:,"; 40],
        }),
    );
    let (writes, mut source) = acknowledge(&f, &ledger, &event, true, None)?;
    let body = writes
        .record(&(CurrentFamily::Event, event.id.clone()))
        .context("shared body")?
        .clone();
    let CurrentRecord::Event(selected) = body.record() else {
        panic!("expected Event")
    };
    writes.qualify_notification(&mut source)?;
    assert!(source.current_record().is_some());
    assert!(
        selected.current_record().is_none(),
        "Current body cannot point back to itself"
    );
    let current_record = Arc::downgrade(&body);
    assert!(
        std::ptr::eq::<AuditEvent>(&*source, &**selected),
        "holders must reference the same body"
    );
    assert_eq!(
        serde_json::to_value(&source)?,
        serde_json::to_value(&*source)?
    );
    let replay: AuditEventAck = serde_json::from_value(serde_json::to_value(&source)?)?;
    assert_eq!(replay, source);
    assert!(
        replay.current_record().is_none(),
        "wire replay is not Current qualification"
    );
    let last = source.clone();
    drop((source, writes, replay, body));
    assert!(current_record.upgrade().is_some());
    drop(last);
    assert!(
        current_record.upgrade().is_none(),
        "qualified ACK must not form a record cycle"
    );
    Ok(())
}

#[test]
fn current_shared_audit_ack_still_checks_sql_before_using_original_material() -> Result<()> {
    for foreign_owner in [false, true] {
        let f = Fixture::new()?;
        let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
        let event = AuditEvent::legacy(
            "shared-audit-tamper",
            serde_json::json!({"body": "original"}),
        );
        let result = acknowledge(&f, &ledger, &event, true, Some(foreign_owner));
        let error = format!("{:#}", result.unwrap_err());
        assert!(
            error.contains(if foreign_owner {
                "Current actual owner differs"
            } else {
                "Current canonical ACK differs from SQL payload"
            }),
            "{error}"
        );
        assert_eq!(
            f.db.connection()?
                .query_row("SELECT COUNT(*) FROM audit_events", [], |r| r
                    .get::<_, usize>(0))?,
            0
        );
    }
    Ok(())
}
