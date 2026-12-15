//! One process clock and one settlement worker, independent of agent runtimes.
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock, Mutex,
    },
    time::{Duration, Instant},
};

use super::{MutationOwner, OwnerCheckpoint, OWNER_DIAGNOSTIC_PHASE};

const WINDOW: Duration = Duration::from_secs(60);
const MAX_KEYS: usize = 256;

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    agent_id: String,
    incarnation: u64,
    checkpoint: &'static str,
    expected_epoch: u64,
    actual_epoch: u64,
    same_slot: bool,
    site: &'static str,
}

#[derive(Clone)]
struct Bucket {
    key: Key,
    operation: &'static str,
    phase: &'static str,
    same_identity: bool,
    count: u64,
    overflow: bool,
}

impl Bucket {
    fn emit(&self, window: u64, total: u64) {
        // For mixed buckets the labels describe the first rejection only.
        let key = &self.key;
        tracing::warn!(
            target: "holon::mutation_owner",
            event = if self.count == 1 { "owner_rejected" } else { "owner_rejected_summary" },
            operation = self.operation,
            phase = self.phase,
            site = key.site,
            checkpoint = key.checkpoint,
            agent_id = key.agent_id.as_str(),
            incarnation = key.incarnation,
            expected_epoch = key.expected_epoch,
            actual_epoch = key.actual_epoch,
            same_slot = key.same_slot,
            same_identity = self.same_identity,
            window,
            overflow = self.overflow,
            count = self.count,
            suppressed = self.count - 1,
            rejected_total = total,
        );
    }
}

#[derive(Default)]
struct Window {
    index: u64,
    details: HashMap<Key, Bucket>,
    overflow: Option<Bucket>,
}

impl Window {
    fn rotate(&mut self, elapsed: Duration) -> Option<Self> {
        let index = elapsed.as_secs() / WINDOW.as_secs();
        if index <= self.index {
            return None;
        }
        Some(std::mem::replace(
            self,
            Self {
                index,
                ..Self::default()
            },
        ))
    }

    fn record(&mut self, mut sample: Bucket) -> Option<Bucket> {
        if let Some(bucket) = self.details.get_mut(&sample.key) {
            bucket.count += 1;
        } else if self.details.len() < MAX_KEYS {
            self.details.insert(sample.key.clone(), sample.clone());
            return Some(sample);
        } else if let Some(bucket) = &mut self.overflow {
            bucket.count += 1;
        } else {
            sample.overflow = true;
            self.overflow = Some(sample.clone());
            return Some(sample);
        }
        None
    }

    fn summaries(self) -> impl Iterator<Item = Bucket> {
        self.details
            .into_values()
            .chain(self.overflow)
            .filter(|b| b.count > 1)
    }
}

#[derive(Default)]
struct Rejections {
    total: AtomicU64,
    window: Mutex<Window>,
}

impl Rejections {
    fn update(&self, elapsed: impl FnOnce() -> Duration, sample: Option<Bucket>) {
        if sample.is_some() {
            self.total.fetch_add(1, Ordering::Relaxed);
        }
        let (expired, index, first) = {
            let mut window = self.window.lock().expect("rejection window poisoned");
            let expired = window.rotate(elapsed());
            (expired, window.index, sample.and_then(|s| window.record(s)))
        };
        let total = self.total.load(Ordering::Relaxed);
        if let Some(expired) = expired {
            let previous = expired.index;
            for bucket in expired.summaries() {
                bucket.emit(previous, total);
            }
        }
        if let Some(first) = first {
            first.emit(index, total);
        }
    }
}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static REJECTIONS: LazyLock<Rejections> = LazyLock::new(|| {
    let start = *START;
    std::thread::Builder::new()
        .name("owner-rejection-summary".into())
        .spawn(move || loop {
            let next = start.elapsed().as_secs() / WINDOW.as_secs() + 1;
            std::thread::sleep(
                Duration::from_secs(next * WINDOW.as_secs()).saturating_sub(start.elapsed()),
            );
            REJECTIONS.update(|| start.elapsed(), None);
        })
        .expect("start owner rejection settlement");
    Rejections::default()
});

#[cfg(all(test, holon_lib_test_shard = "a"))]
tokio::task_local! {
    static TEST_LIMITER: Rejections;
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
pub(super) async fn isolated(future: impl std::future::Future<Output = ()>) {
    TEST_LIMITER.scope(Rejections::default(), future).await;
}

pub(super) fn record(
    owner: &MutationOwner,
    checkpoint: OwnerCheckpoint,
    site: &'static str,
    actual_epoch: u64,
    same_slot: bool,
    same_identity: bool,
) {
    let (operation, phase) = OWNER_DIAGNOSTIC_PHASE
        .try_with(|phase| phase.labels())
        .unwrap_or((site, checkpoint.as_str()));
    let sample = Bucket {
        key: Key {
            agent_id: owner.agent_id.clone(),
            incarnation: owner.incarnation,
            checkpoint: checkpoint.as_str(),
            expected_epoch: owner.epoch,
            actual_epoch,
            same_slot,
            site,
        },
        operation,
        phase,
        same_identity,
        count: 1,
        overflow: false,
    };
    #[cfg(all(test, holon_lib_test_shard = "a"))]
    if TEST_LIMITER
        .try_with(|limiter| limiter.update(|| Duration::ZERO, Some(sample.clone())))
        .is_ok()
    {
        return;
    }
    REJECTIONS.update(|| START.elapsed(), Some(sample));
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod tests {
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
}
