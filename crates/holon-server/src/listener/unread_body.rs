//! Read request bodies that a handler never consumed before the response
//! returns to hyper.
//!
//! A client may send a body to a route that ignores it. Hyper retries a
//! non-blocking read when the unread body is dropped, so bytes arriving after
//! that read stay in the socket, and closing a unix socket over unread bytes
//! makes the peer fail with `ECONNRESET` even though the handler already
//! produced a response. The wrapper keeps the body alive when the handler
//! drops it, so the listener can read the remainder first.

use std::{
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use axum::http::{header, request::Parts};
use hyper::body::{Body as _, Bytes, Frame, Incoming, SizeHint};
use tokio::time::timeout;

/// Longest wait for unread request bytes before the response is sent anyway.
pub(super) const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Slot holding the body a handler dropped before reading it to the end.
pub(super) type UnreadBody = Arc<Mutex<Option<Incoming>>>;

/// Request body handed to the router; a body dropped before its end is parked
/// in the slot instead of being discarded. Length and end-of-stream hints pass
/// through, so body middleware sees what the underlying body reports.
pub(super) struct RequestBody {
    body: Option<Incoming>,
    unread: UnreadBody,
    finished: bool,
}

pub(super) fn wrap(body: Incoming) -> (RequestBody, UnreadBody) {
    let unread: UnreadBody = Arc::new(Mutex::new(None));
    (
        RequestBody {
            body: Some(body),
            unread: Arc::clone(&unread),
            finished: false,
        },
        unread,
    )
}

/// Whether the request announces bytes the handler could leave unread.
///
/// `Expect: 100-continue` is excluded: the client withholds the body until the
/// server asks for it, so there is nothing to read before responding.
pub(super) fn announces_body(parts: &Parts) -> bool {
    if parts
        .headers
        .get(header::EXPECT)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"100-continue"))
    {
        return false;
    }
    if parts.headers.contains_key(header::TRANSFER_ENCODING) {
        return true;
    }
    parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .is_some_and(|length| length > 0)
}

/// Read and discard whatever the handler left unread. An empty slot means the
/// handler consumed the body or still owns it. The wait is bounded so a client
/// that never finishes the body still receives its response.
pub(super) async fn drain(unread: &UnreadBody, limit: Duration) {
    let Some(mut body) = unread
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
    else {
        return;
    };
    let drained = std::future::poll_fn(|cx| loop {
        match Pin::new(&mut body).poll_frame(cx) {
            Poll::Ready(Some(Ok(_))) => continue,
            Poll::Ready(_) => return Poll::Ready(()),
            Poll::Pending => return Poll::Pending,
        }
    });
    let _ = timeout(limit, drained).await;
}

impl hyper::body::Body for RequestBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        let Some(body) = this.body.as_mut() else {
            return Poll::Ready(None);
        };
        match Pin::new(body).poll_frame(cx) {
            Poll::Ready(None) => {
                this.finished = true;
                Poll::Ready(None)
            }
            poll => poll,
        }
    }

    fn size_hint(&self) -> SizeHint {
        self.body
            .as_ref()
            .map_or_else(SizeHint::default, Incoming::size_hint)
    }

    fn is_end_stream(&self) -> bool {
        self.finished || self.body.as_ref().is_some_and(Incoming::is_end_stream)
    }
}

impl Drop for RequestBody {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if let Some(parked) = self.body.take() {
            *self
                .unread
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(parked);
        }
    }
}
