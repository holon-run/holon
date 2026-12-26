use super::serve_tcp;
use axum::{extract::ConnectInfo, routing::get, Router};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

async fn get_response(mut stream: impl AsyncRead + AsyncWrite + Unpin) -> String {
    stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn tcp_serves_the_router_with_peer_info_and_shuts_down() {
    timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, shutdown) = oneshot::channel();
        let router = Router::new().route(
            "/health",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        );
        let server = tokio::spawn(serve_tcp(listener, router, async move {
            shutdown.await.unwrap();
        }));

        let response = get_response(TcpStream::connect(address).await.unwrap()).await;
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(response.ends_with("\r\n\r\n127.0.0.1"));
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn unix_serves_the_router_and_exits_when_shutdown_changes() {
    use super::serve_unix;
    use tokio::{
        net::{UnixListener, UnixStream},
        sync::watch,
    };

    timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (stop, shutdown) = watch::channel(false);
        let router = Router::new().route("/health", get(|| async { "ok" }));
        let server = tokio::spawn(serve_unix(listener, router, shutdown));

        let response = get_response(UnixStream::connect(&path).await.unwrap()).await;
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(response.ends_with("\r\n\r\nok"));
        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[cfg(unix)]
fn unread_body_router() -> (Router, Arc<tokio::sync::Notify>) {
    use axum::routing::delete;

    let handled = Arc::new(tokio::sync::Notify::new());
    // The route answers without reading the request body.
    let router = Router::new().route(
        "/resource",
        delete({
            let handled = Arc::clone(&handled);
            move || {
                let handled = Arc::clone(&handled);
                async move {
                    handled.notify_one();
                    "deleted"
                }
            }
        }),
    );
    (router, handled)
}

#[cfg(unix)]
const DELETE_WITH_BODY_HEAD: &[u8] =
    b"DELETE /resource HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\n";

#[cfg(unix)]
/// A body the handler never read must not reset the client when the connection
/// closes, even when the bytes arrive only after the handler already ran.
#[tokio::test]
async fn unix_reads_an_unread_request_body_before_closing() {
    use super::serve_unix;
    use tokio::{
        net::{UnixListener, UnixStream},
        sync::watch,
        time::sleep,
    };

    timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (stop, shutdown) = watch::channel(false);
        let (router, handled) = unread_body_router();
        let server = tokio::spawn(serve_unix(listener, router, shutdown));

        let mut stream = UnixStream::connect(&path).await.unwrap();
        stream.write_all(DELETE_WITH_BODY_HEAD).await.unwrap();
        handled.notified().await;
        // A fast handler can finish before the client's body write lands, so
        // send the body only once the handler has answered.
        sleep(Duration::from_millis(100)).await;
        stream.write_all(b"{}").await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.ends_with("\r\n\r\ndeleted"), "{response}");

        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[cfg(unix)]
/// A client that never sends the announced body must still get its response.
#[tokio::test]
async fn unix_still_responds_when_the_request_body_never_arrives() {
    use super::serve_unix_with_unread_body_timeout;
    use tokio::{
        net::{UnixListener, UnixStream},
        sync::watch,
    };

    timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (stop, shutdown) = watch::channel(false);
        let (router, handled) = unread_body_router();
        let server = tokio::spawn(serve_unix_with_unread_body_timeout(
            listener,
            router,
            shutdown,
            Duration::from_millis(50),
        ));

        let mut stream = UnixStream::connect(&path).await.unwrap();
        stream.write_all(DELETE_WITH_BODY_HEAD).await.unwrap();
        handled.notified().await;
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.ends_with("\r\n\r\ndeleted"), "{response}");

        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[cfg(unix)]
/// Body middleware reads length and end-of-stream hints from the body, so the
/// listener's wrapper must keep reporting what the underlying body said.
#[tokio::test]
async fn unix_keeps_request_body_hints_visible_to_the_handler() {
    use super::serve_unix;
    use axum::{extract::Request, routing::post};
    use hyper::body::Body as _;
    use std::{future::poll_fn, pin::Pin, task::Poll};
    use tokio::{
        net::{UnixListener, UnixStream},
        sync::watch,
    };

    async fn hints(request: Request) -> String {
        let mut body = request.into_body();
        let size_hint_before = body.size_hint().exact();
        let end_before = body.is_end_stream();
        let end_after = poll_fn(|cx| loop {
            let poll = Pin::new(&mut body).poll_frame(cx);
            match poll {
                Poll::Ready(Some(Ok(_))) => continue,
                Poll::Ready(_) => return Poll::Ready(body.is_end_stream()),
                Poll::Pending => return Poll::Pending,
            }
        })
        .await;
        format!("{size_hint_before:?};{end_before};{end_after}")
    }

    timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (stop, shutdown) = watch::channel(false);
        let router = Router::new().route("/resource", post(hints));
        let server = tokio::spawn(serve_unix(listener, router, shutdown));

        let empty = "POST /resource HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let hello = "POST /resource HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
        for (request, hints) in [(empty, "Some(0);true;true"), (hello, "Some(5);false;true")] {
            let mut stream = UnixStream::connect(&path).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            assert!(response.ends_with(&format!("\r\n\r\n{hints}")), "{response}");
        }

        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}
