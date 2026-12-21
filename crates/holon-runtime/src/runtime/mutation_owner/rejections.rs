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
mod tests;
