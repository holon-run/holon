use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use tokio::task::{JoinError, JoinHandle};

/// Consumable wrapper that makes a `tokio::task::JoinHandle` awaitable at
/// most once by construction.
///
/// Tokio asserts that a `JoinHandle` is not polled again after it returned
/// `Ready` once ("JoinHandle polled after completion"); a worker-thread
/// panic there tears the whole runtime down (#4697). Shared registries and
/// drainer handoffs previously upheld that rule by call-site discipline
/// (`&mut` await followed by an immediate `take`). `JoinOnce` moves the
/// invariant into the type: polling the wrapper to `Ready` removes the inner
/// handle, so a later contract-violating poll of the same wrapper can never
/// re-poll a completed tokio `JoinHandle`; it degrades to `Pending` with an
/// error log instead of panicking the worker.
///
/// Dropping the wrapper detaches the task, exactly like dropping the raw
/// `JoinHandle` would. Callers that need to abort on drop must call
/// [`JoinOnce::abort`] themselves.
pub(crate) struct JoinOnce<T> {
    handle: Option<JoinHandle<T>>,
}

impl<T> JoinOnce<T> {
    pub(crate) fn new(handle: JoinHandle<T>) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    /// Aborts the wrapped task if it has not completed yet. Aborting an
    /// already-finished task is a no-op, mirroring `JoinHandle::abort`.
    pub(crate) fn abort(&self) {
        if let Some(handle) = &self.handle {
            handle.abort();
        }
    }

    /// `true` while the wrapper still holds a handle whose task reported
    /// completion. A wrapper that already delivered its result reports
    /// `false` so registry cleanup keeps filtering completed entries out.
    pub(crate) fn is_finished(&self) -> bool {
        self.handle
            .as_ref()
            .is_some_and(|handle| handle.is_finished())
    }

    /// Polls with a no-op waker and returns `Some(result)` only once the task
    /// already finished; the inner handle is consumed exactly like an await.
    /// A pending task returns `None` and stays available to later drainers.
    pub(crate) fn poll_finished(&mut self) -> Option<Result<T, JoinError>> {
        let Some(handle) = self.handle.as_mut() else {
            return None;
        };
        let mut context = Context::from_waker(Waker::noop());
        match Pin::new(handle).poll(&mut context) {
            Poll::Ready(result) => {
                self.handle = None;
                Some(result)
            }
            Poll::Pending => None,
        }
    }
}

impl<T> Future for JoinOnce<T> {
    type Output = Result<T, JoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let Some(handle) = this.handle.as_mut() else {
            // The wrapper already completed and delivered its result. The
            // caller violated the Future contract by polling a completed
            // future; the tokio JoinHandle is gone, so this can no longer
            // trigger tokio's "polled after completion" assertion. Park the
            // violator instead of panicking the worker thread.
            tracing::error!(
                target: "holon::runtime",
                "JoinOnce polled after completion; parking the caller instead of re-polling the completed tokio JoinHandle"
            );
            return Poll::Pending;
        };
        match Pin::new(handle).poll(cx) {
            Poll::Ready(result) => {
                this.handle = None;
                Poll::Ready(result)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T> std::fmt::Debug for JoinOnce<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JoinOnce")
            .field("attached", &self.handle.is_some())
            .finish()
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
