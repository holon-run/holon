use super::*;
use crate::runtime::mutation_owner::tests::DiagnosticEvents;
use tracing_subscriber::prelude::*;

fn sample(epoch: u64) -> Bucket {
    Bucket {
        key: Key {
            agent_id: "alpha".into(),
            incarnation: 1,
            checkpoint: "reserve",
            expected_epoch: epoch,
            actual_epoch: epoch + 1,
            same_slot: true,
            site: "reserve",
        },
        operation: "task_read",
        phase: "task_read",
        same_identity: true,
        count: 1,
        overflow: false,
    }
}

#[test]
fn concurrent_rejections_settle_without_new_input_and_reset_at_boundary() {
    let events = DiagnosticEvents::default();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(events.clone()));
    let _subscriber = tracing::dispatcher::set_default(&dispatch);
    let log = Rejections::default();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let _subscriber = tracing::dispatcher::set_default(&dispatch);
                for _ in 0..50 {
                    log.update(|| Duration::from_millis(59_999), Some(sample(1)));
                }
            });
        }
    });
    assert_eq!(events.0.lock().unwrap().len(), 1);
    log.update(|| WINDOW, None);
    log.update(|| WINDOW, Some(sample(1)));
    log.update(|| WINDOW * 2, None);
    let events = events.0.lock().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[1]["event"], "owner_rejected_summary");
    assert_eq!(events[1]["count"], "400");
    assert_eq!(events[1]["suppressed"], "399");
    assert_eq!(events[1]["window"], "0");
    assert_eq!(events[2]["window"], "1");
    assert_eq!(events[2]["rejected_total"], "401");
}

#[test]
fn overflow_preserves_counts_within_514_lines() {
    let events = DiagnosticEvents::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let log = Rejections::default();
    for _ in 0..2 {
        for epoch in 0..300 {
            log.update(|| Duration::ZERO, Some(sample(epoch)));
        }
    }
    // A writer may beat the settlement worker across the boundary.
    log.update(|| WINDOW, Some(sample(0)));
    log.update(|| WINDOW, None);
    let events = events.0.lock().unwrap();
    assert_eq!(events.len(), 515);
    assert_eq!(events[514]["window"], "1");
    assert_eq!(events[514]["rejected_total"], "601");
    let settled = &events[257..514];
    assert_eq!(
        settled
            .iter()
            .map(|e| e["count"].parse::<u64>().unwrap())
            .sum::<u64>(),
        600
    );
    assert_eq!(
        settled.iter().filter(|e| e["overflow"] == "true").count(),
        1
    );
    assert_eq!(settled.last().unwrap()["suppressed"], "87");
}
