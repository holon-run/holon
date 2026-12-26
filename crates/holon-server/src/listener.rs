use std::{future::Future, io, net::SocketAddr};

use axum::Router;
use tokio::net::TcpListener;

#[cfg(unix)]
use {
    axum::body::Body,
    axum::http::StatusCode,
    holon_system::fd_limit,
    hyper::{body::Incoming, service::service_fn, Request},
    hyper_util::{
        rt::{TokioExecutor, TokioIo},
        server::conn::auto::Builder as HyperBuilder,
    },
    std::convert::Infallible,
    tokio::{
        net::UnixListener,
        sync::watch,
        time::{sleep, Duration},
    },
    tower::ServiceExt,
    tracing::{error, warn},
};

#[cfg(unix)]
mod unread_body;

pub async fn serve_tcp(
    listener: TcpListener,
    router: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

#[cfg(unix)]
pub async fn serve_unix(
    listener: UnixListener,
    router: Router,
    shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    serve_unix_with_unread_body_timeout(listener, router, shutdown, unread_body::DRAIN_TIMEOUT)
        .await
}

#[cfg(unix)]
async fn serve_unix_with_unread_body_timeout(
    listener: UnixListener,
    router: Router,
    mut shutdown: watch::Receiver<bool>,
    unread_body_timeout: Duration,
) -> std::io::Result<()> {
    loop {
        let (stream, _) = tokio::select! {
            changed = shutdown.changed() => {
                match changed {
                    Ok(()) if *shutdown.borrow() => return Ok(()),
                    Ok(()) => continue,
                    Err(_) => return Ok(()),
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok(accepted) => accepted,
                    Err(err) if fd_limit::is_fd_exhaustion_error(&err) => {
                        warn!(
                            target: "holon::http",
                            error = %err,
                            backoff_ms = 100,
                            "unix control server accept hit file descriptor limit; backing off"
                        );
                        sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
        };
        let router = router.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request: Request<Incoming>| {
                let router = router.clone();
                let unread_body_timeout = unread_body_timeout;
                async move {
                    let (parts, incoming) = request.into_parts();
                    let (body, unread) = unread_body::wrap(incoming);
                    let may_leave_body_unread = unread_body::announces_body(&parts);
                    let response = router
                        .oneshot(Request::from_parts(parts, Body::new(body)))
                        .await
                        .unwrap_or_else(|err| match err {});
                    // Closing a unix socket over unread request bytes resets
                    // the peer, so read what the handler skipped before hyper
                    // writes the response and closes the connection.
                    if may_leave_body_unread && response.status() != StatusCode::SWITCHING_PROTOCOLS
                    {
                        unread_body::drain(&unread, unread_body_timeout).await;
                    }
                    Ok::<_, Infallible>(response)
                }
            });
            if let Err(err) = HyperBuilder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(TokioIo::new(stream), service)
                .await
            {
                error!(target: "holon::http", error = %err, "unix control server connection failed");
            }
        });
    }
}

#[cfg(test)]
mod tests;
