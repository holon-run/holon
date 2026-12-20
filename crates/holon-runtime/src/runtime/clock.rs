use chrono::{DateTime, Utc};
use std::{future::Future, pin::Pin, time::Duration};

const WALL_CLOCK_RECHECK_MAX: Duration = Duration::from_secs(30);

pub(crate) type SleepFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;

    fn sleep_until(&self, deadline: DateTime<Utc>) -> SleepFuture<'_> {
        Box::pin(async move {
            loop {
                let now = self.now();
                if now >= deadline {
                    return;
                }
                let remaining = (deadline - now)
                    .to_std()
                    .expect("future UTC deadline must have a positive duration");
                tokio::time::sleep(remaining.min(WALL_CLOCK_RECHECK_MAX)).await;
            }
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[cfg(test)]
#[derive(Debug)]
/// Test wall clock whose inherited `sleep_until` uses Tokio time.
///
/// Sleep tests normally pause and advance Tokio alongside this clock.
/// Suspend and wall-clock-change regressions deliberately advance them separately.
pub(crate) struct TestClock {
    now: std::sync::Mutex<DateTime<Utc>>,
}

#[cfg(test)]
impl TestClock {
    pub(crate) fn new(now: DateTime<Utc>) -> Self {
        Self {
            now: std::sync::Mutex::new(now),
        }
    }

    pub(crate) fn advance(&self, duration: std::time::Duration) {
        let duration = chrono::Duration::from_std(duration)
            .expect("test clock duration must fit chrono::Duration");
        let mut now = self.now.lock().expect("test clock lock poisoned");
        *now = now
            .checked_add_signed(duration)
            .expect("test clock advance must remain representable");
    }

    pub(crate) fn now(&self) -> DateTime<Utc> {
        *self.now.lock().expect("test clock lock poisoned")
    }

    pub(crate) fn rewind(&self, duration: std::time::Duration) {
        let duration = chrono::Duration::from_std(duration)
            .expect("test clock duration must fit chrono::Duration");
        let mut now = self.now.lock().expect("test clock lock poisoned");
        *now = now
            .checked_sub_signed(duration)
            .expect("test clock rewind must remain representable");
    }
}

#[cfg(test)]
impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        self.now()
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
