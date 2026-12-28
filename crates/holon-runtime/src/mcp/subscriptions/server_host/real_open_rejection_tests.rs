//! Real stdio acceptance for an `events/stream` request rejected before the
//! active confirmation (#5940). `uxc-mcp` exposes the server's `error.message`
//! only through `McpError::stream_rejection_message()`; the host must store a
//! sanitized snippet of it and nothing else from the server.

use super::real_multiplex_tests::CONTROLLED_MULTIPLEX_STDIO_MCP_PY;
use super::stream_error_message::DIAGNOSTIC_SEPARATOR;
use super::tests::{
    build_host, fast_tuning, get_binding, insert_persisted_binding, run_bounded_stdio_test,
    wait_until_async, write_config, write_credentials,
};
use super::uxc_adapter;
use holon_inbox::BindingStatus;
use serde_json::{json, Map};
use std::sync::Arc;
use std::time::Duration;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

const CLOSED_AUTH_REJECTION: &str =
    "MCP events/stream rejected (JSON-RPC -32000): code=AUTHENTICATION_FAILED, scope=host";

#[tokio::test]
async fn real_stdio_open_phase_rejection_stores_sanitized_message_snippet_only() {
    run_bounded_stdio_test(
        "real_stdio_open_phase_rejection_stores_sanitized_message_snippet_only",
        async {
            let home = tempdir().unwrap();
            let script_path = home.path().join("controlled-open-reject-mcp.py");
            let registry_path = home.path().join("registry-open-reject.jsonl");
            let behavior_path = home.path().join("behavior-open-reject.json");
            std::fs::write(&script_path, CONTROLLED_MULTIPLEX_STDIO_MCP_PY).unwrap();
            // F is the issue's original scenario: structured host-scope
            // authentication failure whose message carries a synthetic credential.
            // G sends an empty message plus raw `error.data` the host must drop.
            // A host-scope rejection tears down the shared instance connection
            // and peers inherit its loss reason, so G needs its own instance.
            std::fs::write(
                &behavior_path,
                serde_json::to_vec(&json!({
                    "reject_on_open": {
                        "F": {
                            "code": -32000,
                            "message": "upstream auth failed api_key=UNTRUSTED_OPEN_SECRET_771, recheck bot secret",
                            "data": {
                                "schemaVersion": 1,
                                "code": "AUTHENTICATION_FAILED",
                                "scope": "host",
                                "retryable": false
                            }
                        },
                        "G": {
                            "code": -32000,
                            "message": "",
                            "data": {
                                "schemaVersion": 1,
                                "code": "AUTHENTICATION_FAILED",
                                "scope": "host",
                                "retryable": false,
                                "secret": "UNTRUSTED_OPEN_DATA_772"
                            }
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap();
            write_credentials(home.path(), &[("cred-open", "open-secret-value")]);
            let instance = json!({
                "enabled": true,
                "transport": "stdio",
                "program": "python3",
                "args": ["-u", script_path.to_string_lossy()],
                "credential_profile": "cred-open",
                "request_timeout_ms": 5000,
                "env": {
                    "HOSTED_MPX_REGISTRY": registry_path.to_string_lossy(),
                    "HOSTED_MPX_BEHAVIOR": behavior_path.to_string_lossy()
                }
            });
            write_config(
                home.path(),
                json!({
                    "instances": {
                        "open-reject-f": instance,
                        "open-reject-g": instance
                    },
                    "bindings": [{
                        "agent_id": "default",
                        "connector_id": "open-reject-f",
                        "events": [{
                            "event_name": "demo.push",
                            "allowed_delivery": ["push"]
                        }],
                        "tools": []
                    }, {
                        "agent_id": "default",
                        "connector_id": "open-reject-g",
                        "events": [{
                            "event_name": "demo.push",
                            "allowed_delivery": ["push"]
                        }],
                        "tools": []
                    }]
                }),
            );

            let host = build_host(home.path());
            let mut bindings = Vec::new();
            for (slot, connector_id) in [("F", "open-reject-f"), ("G", "open-reject-g")] {
                let mut args = Map::new();
                args.insert("slot".to_owned(), json!(slot));
                bindings.push(
                    insert_persisted_binding(
                        &host,
                        "default",
                        connector_id,
                        "demo.push",
                        "push",
                        args,
                        None,
                    )
                    .await,
                );
            }

            host.inner
                .mcp_host
                .server_host
                .configure_for_test(Arc::new(uxc_adapter::UxcEventServerFactory), fast_tuning(4));

            let mut workers = Vec::new();
            for b in &bindings {
                let host = host.clone();
                let cancel = CancellationToken::new();
                workers.push((
                    cancel.clone(),
                    tokio::spawn(super::super::run_subscription_worker(
                        host,
                        b.clone(),
                        cancel,
                    )),
                ));
            }

            // Both requests are rejected before /active and never retry, so each
            // binding ends Degraded with its rejection recorded.
            wait_until_async(Duration::from_secs(15), || {
                let host = host.clone();
                let ids: Vec<String> = bindings
                    .iter()
                    .map(|b| b.spec.binding_id.clone())
                    .collect();
                async move {
                    for id in &ids {
                        let b = get_binding(&host, "default", id).await;
                        if b.spec.status != BindingStatus::Degraded || b.last_error.is_none() {
                            return false;
                        }
                    }
                    true
                }
            })
            .await;

            for (cancel, worker) in workers {
                cancel.cancel();
                let _ = worker.await;
            }

            let f = get_binding(&host, "default", &bindings[0].spec.binding_id).await;
            let f_err = f.last_error.as_deref().unwrap_or("");
            assert_eq!(
                f_err,
                format!(
                    "{CLOSED_AUTH_REJECTION}{DIAGNOSTIC_SEPARATOR}upstream auth failed api_key=[REDACTED], recheck bot secret"
                ),
                "open-phase rejection must surface its sanitized diagnostic"
            );
            assert!(
                !f_err.contains("UNTRUSTED_OPEN_SECRET_771"),
                "credentials must never be stored: {f_err}"
            );

            let g = get_binding(&host, "default", &bindings[1].spec.binding_id).await;
            let g_err = g.last_error.as_deref().unwrap_or("");
            assert_eq!(
                g_err, "MCP events/stream rejected (JSON-RPC -32000): code=AUTHENTICATION_FAILED",
                "an empty message leaves only the closed summary"
            );
            assert!(
                !g_err.contains("UNTRUSTED_OPEN_DATA_772") && !g_err.contains(DIAGNOSTIC_SEPARATOR),
                "raw `error.data` must never be stored: {g_err}"
            );
        },
    )
    .await;
}
