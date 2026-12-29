use super::*;
use axum::body::{to_bytes, Body};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

use crate::host::StateReadStage;
use crate::runtime::mutation_owner::{MutationOwnerError, RecoveryKey};
use crate::runtime_db::{RuntimeDbProtectionError, RuntimeDbRetryableError};
use std::path::Path;

const SENTINEL: &str = "private-state-sentinel";

#[tokio::test]
async fn state_owned_failure_is_redacted_and_correlated_per_waiter() {
    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    struct Writer(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || Writer(log.clone()))
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let builds = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(ProjectionGate::new(1, Duration::ZERO));
    let handler = {
        let builds = builds.clone();
        move || {
            let builds = builds.clone();
            let gate = gate.clone();
            async move {
                let budget = Duration::from_secs(5);
                let key = ProjectionKey::AgentStateEpoch {
                    agent_id: "private-agent".into(),
                    incarnation: 1,
                    identity_revision: 1,
                };
                let result = gate
                    .run_owned(
                        key,
                        tokio::time::Instant::now() + budget,
                        budget,
                        move |context| async move {
                            context
                                .blocking(move |_| match builds.fetch_add(1, Ordering::SeqCst) {
                                    0 => Ok(Bytes::from_static(b"before")),
                                    1 => Err(build_failure("dto", anyhow::anyhow!(SENTINEL))),
                                    _ => Ok(Bytes::from_static(b"after")),
                                })
                                .await?
                        },
                    )
                    .await;
                match result {
                    Ok(bytes) => bytes.into_response(),
                    Err(error) => projection_gate_error_response(STATE_ROUTE, error),
                }
            }
        }
    };
    let app = holon_server::apply_http_layers(
        axum::Router::new().route(STATE_ROUTE, axum::routing::get(handler)),
        &Default::default(),
    );
    let read = || {
        app.clone().oneshot(
            axum::http::Request::get("/agents/private-agent/state")
                .body(Body::empty())
                .unwrap(),
        )
    };
    let before = read().await.unwrap();
    assert_eq!(to_bytes(before.into_body(), 1024).await.unwrap(), "before");
    // Both futures register on this current-thread runtime before the owned task runs.
    let (first, second) = tokio::join!(read(), read());
    assert_eq!(builds.load(Ordering::SeqCst), 2);
    let mut ids = Vec::new();
    for response in [first.unwrap(), second.unwrap()] {
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!response.headers().contains_key("x-holon-projection-stale"));
        ids.push(
            response.headers()["x-request-id"]
                .to_str()
                .unwrap()
                .to_owned(),
        );
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "runtime_error");
        assert_eq!(body["domain"], "unknown");
        assert_eq!(body["retryable"], false);
        assert!(!body.to_string().contains(SENTINEL), "{body}");
        assert!(body.get("hint").is_none());
    }
    assert_ne!(ids[0], ids[1]);
    let after = read().await.unwrap();
    assert_eq!(after.status(), StatusCode::OK);
    assert!(after
        .extensions()
        .get::<HttpServerErrorMetadata>()
        .is_none());
    assert_eq!(to_bytes(after.into_body(), 1024).await.unwrap(), "after");
    let logs = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    let errors: Vec<_> = logs.lines().filter(|line| line.contains("ERROR")).collect();
    assert_eq!(errors.len(), 2, "{logs}");
    for id in ids {
        assert_eq!(errors.iter().filter(|line| line.contains(&id)).count(), 1);
    }
    for line in errors {
        for expected in [
            "HTTP 5xx response",
            "stage=dto",
            "category=\"unknown\"",
            "reason_code=runtime_error",
            "retryable=false",
            "commit_state=\"not_applicable\"",
        ] {
            assert!(line.contains(expected), "{line}");
        }
    }
    assert!(!logs.contains(SENTINEL));
    assert!(!logs.contains("private-agent"));
}

async fn check_failure(
    failure: ProjectionFailure,
    stage: &str,
    category: &str,
    status: u16,
    code: &str,
    retryable: Option<bool>,
) {
    let diagnostic = failure.state_diagnostic.unwrap_or(StateDiagnostic::GATE);
    assert_eq!((diagnostic.stage, diagnostic.category), (stage, category));
    let response = projection_gate_error_response(STATE_ROUTE, failure.into());
    assert_eq!(response.status().as_u16(), status);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["code"], code, "{body}");
    assert_eq!(body.get("retryable"), retryable.map(Value::Bool).as_ref());
    assert!(!body.to_string().contains(SENTINEL), "{body}");
    assert!(body.get("category").is_none() && body.get("stage").is_none());
}

#[tokio::test]
async fn state_typed_failure_contract() {
    use StateReadStage::*;
    for (source, stage) in [(Loaded, "loaded"), (Cold, "cold"), (Lookup, "lookup")] {
        let failure = |error: anyhow::Error| {
            read_failure(
                "test",
                (source, PublicAgentError::Runtime(error.context(SENTINEL))),
            )
        };
        check_failure(
            failure(
                MutationOwnerError::NeedsReconcile(RecoveryKey {
                    agent_id: "test".into(),
                    identity_incarnation: 1,
                    operation_id: SENTINEL.into(),
                })
                .into(),
            ),
            stage,
            "reconciliation",
            503,
            "agent_reconciliation_pending",
            Some(true),
        )
        .await;
        check_failure(
            failure(RuntimeDbRetryableError::new("read", Path::new(SENTINEL), SENTINEL).into()),
            stage,
            "db_busy",
            503,
            "runtime_db_busy",
            Some(true),
        )
        .await;
        check_failure(
            failure(RuntimeDbProtectionError::new(Path::new(SENTINEL), SENTINEL).into()),
            stage,
            "db_protection",
            503,
            "runtime_db_quarantined",
            Some(false),
        )
        .await;
        check_failure(
            failure(anyhow::anyhow!("runtime_db_busy: {SENTINEL}")),
            stage,
            "unknown",
            500,
            "runtime_error",
            Some(false),
        )
        .await;
    }
    let id = || "test".to_string();
    for (error, category, status, code) in [
        (
            PublicAgentError::Private { agent_id: id() },
            "access",
            403,
            "forbidden",
        ),
        (
            PublicAgentError::NotFound { agent_id: id() },
            "access",
            404,
            "not_found",
        ),
        (
            PublicAgentError::Deleting { agent_id: id() },
            "lifecycle",
            409,
            "agent_deleting",
        ),
        (
            PublicAgentError::Deleted { agent_id: id() },
            "lifecycle",
            410,
            "agent_deleted",
        ),
    ] {
        check_failure(
            read_failure("test", (Cold, error)),
            "cold",
            category,
            status,
            code,
            None,
        )
        .await;
    }
    check_failure(
        read_failure(
            "test",
            (
                Loaded,
                PublicAgentError::Runtime(MutationOwnerError::Busy.into()),
            ),
        ),
        "loaded",
        "internal",
        409,
        "agent_mutation_busy",
        Some(true),
    )
    .await;
    check_failure(
        ProjectionFailure::leader_cancelled(),
        "gate",
        "gate",
        503,
        "projection_leader_cancelled",
        Some(true),
    )
    .await;
    let response = projection_gate_error_response(STATE_ROUTE, ProjectionGateError::Rejected);
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()["retry-after"], "1");
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["code"], "projection_busy");
    assert_eq!(body["retryable"], true);
}

#[tokio::test]
async fn state_serialization_failure_is_internal_without_source_text() {
    struct Broken;
    impl serde::Serialize for Broken {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom(SENTINEL))
        }
    }
    let error = serde_json::to_vec(&Broken).unwrap_err();
    check_failure(
        build_failure("serialize", error.into()),
        "serialize",
        "internal",
        500,
        "runtime_error",
        Some(false),
    )
    .await;
}

#[tokio::test]
async fn state_deleted_and_recreated_identity_does_not_serve_old_bytes() {
    let gate = Arc::new(ProjectionGate::new(1, Duration::from_secs(30)));
    let read = |incarnation, result| {
        let key = ProjectionKey::AgentStateEpoch {
            agent_id: "reused".into(),
            incarnation,
            identity_revision: 1,
        };
        let budget = Duration::from_secs(5);
        gate.run_owned(
            key,
            tokio::time::Instant::now() + budget,
            budget,
            move |_| async move { result },
        )
    };
    assert_eq!(
        read(1, Ok(Bytes::from_static(b"old"))).await.unwrap(),
        "old"
    );
    for (cause, status) in [
        (
            PublicAgentError::Deleting {
                agent_id: "reused".into(),
            },
            StatusCode::CONFLICT,
        ),
        (
            PublicAgentError::Deleted {
                agent_id: "reused".into(),
            },
            StatusCode::GONE,
        ),
    ] {
        let failure = read_failure("reused", (StateReadStage::Cold, cause));
        let error = read(1, Err(failure)).await.unwrap_err();
        let response = projection_gate_error_response(STATE_ROUTE, error);
        assert_eq!(response.status(), status);
        assert!(!response.headers().contains_key("x-holon-projection-stale"));
    }
    // A transient failure on a new incarnation must not find the old stale entry.
    let busy = RuntimeDbRetryableError::new("read", Path::new("db"), SENTINEL);
    let error = read(2, Err(build_failure("workspace", busy.into())))
        .await
        .unwrap_err();
    assert_eq!(
        projection_gate_error_response(STATE_ROUTE, error).status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        read(2, Ok(Bytes::from_static(b"new"))).await.unwrap(),
        "new"
    );
}
