use std::sync::{Arc, Mutex};

use axum::{
    extract::{Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use serde_json::{json, Value};
use tokio::{net::TcpListener, process::Command, task::JoinHandle};

const MODEL_LIST: &str =
    include_str!("../crates/holon-provider/src/model_discovery/fixtures/llamacpp_models.json");

type Requests = Arc<Mutex<Vec<(Method, String, bool)>>>;

struct Recorder {
    url: String,
    requests: Requests,
    task: JoinHandle<()>,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Recorder {
    async fn start(body: &'static str) -> Self {
        Self::start_at(0, body).await
    }

    async fn start_at(port: u16, body: &'static str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Requests::default();
        let app = Router::new()
            .fallback(
                async move |State(requests): State<Requests>, request: Request| -> Response {
                    let auth = request.headers().contains_key("authorization")
                        || request.headers().contains_key("x-api-key");
                    requests.lock().unwrap().push((
                        request.method().clone(),
                        request.uri().to_string(),
                        auth,
                    ));
                    if request.method() == Method::GET && request.uri() == "/v1/models" {
                        (StatusCode::OK, body).into_response()
                    } else {
                        StatusCode::NOT_FOUND.into_response()
                    }
                },
            )
            .with_state(requests.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            requests,
            task,
        }
    }

    fn take_requests(&self) -> Vec<(Method, String, bool)> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

async fn holon_json(home: &tempfile::TempDir, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_holon"))
        .env_clear()
        .env("HOME", home.path())
        .env("HOLON_HOME", home.path())
        .args(args)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn model<'a>(doctor: &'a Value, id: &str) -> &'a Value {
    let model = format!("llamacpp/{id}");
    doctor["model_availability"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["model"] == model)
        .unwrap_or_else(|| panic!("missing {model}: {doctor}"))
}

#[tokio::test]
#[ignore = "binds the default and override ports; run on an isolated host"]
async fn default_port_and_explicit_base_url_contact_only_the_selected_listener() {
    let home = tempfile::tempdir().unwrap();
    let default = Recorder::start_at(9931, MODEL_LIST).await;
    let custom = Recorder::start_at(8080, MODEL_LIST).await;
    holon_json(&home, &["config", "doctor"]).await;
    assert!(default.take_requests().is_empty());
    assert!(custom.take_requests().is_empty());

    let report = holon_json(&home, &["config", "providers", "doctor", "llamacpp"]).await;
    assert_eq!(report["provider"]["transport"], "anthropic_messages");
    assert_eq!(report["discovery"]["status"], "verified");
    assert_eq!(
        default.take_requests(),
        [(Method::GET, "/v1/models".into(), false)]
    );
    assert!(custom.take_requests().is_empty());

    // A provider with this name may already be configured as a custom OpenAI endpoint.
    std::fs::write(
        home.path().join("config.json"),
        json!({"providers": {"llamacpp": {
            "transport": "openai_chat_completions",
            "base_url": custom.url,
            "auth": {"source": "none", "kind": "none"}
        }}})
        .to_string(),
    )
    .unwrap();
    let report = holon_json(&home, &["config", "providers", "doctor", "llamacpp"]).await;
    assert_eq!(report["provider"]["transport"], "openai_chat_completions");
    assert_eq!(report["discovery"]["status"], "verified");
    assert!(default.take_requests().is_empty());
    assert_eq!(
        custom.take_requests(),
        [(Method::GET, "/v1/models".into(), false)]
    );
}

#[tokio::test]
async fn remote_cleartext_warning_is_reported_even_when_probe_is_disabled() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        json!({"providers": {"llamacpp": {
            "transport": "anthropic_messages",
            "base_url": "http://192.0.2.1:8080",
            "auth": {"source": "none", "kind": "none"},
            "discovery": {"kind": "disabled"}
        }}})
        .to_string(),
    )
    .unwrap();
    let report = holon_json(&home, &["config", "providers", "doctor", "llamacpp"]).await;
    assert_eq!(report["discovery"]["status"], "disabled");
    let warning = report["discovery"]["warning"].as_str().unwrap();
    assert!(warning.contains("cleartext HTTP") && warning.contains("unauthenticated"));
}

#[tokio::test]
async fn named_doctor_uses_only_the_selected_llama_server_and_keeps_budget_independent() {
    let home = tempfile::tempdir().unwrap();
    let a = Recorder::start(MODEL_LIST).await;
    let b = Recorder::start(r#"{"data":[{"id":"full","meta":{"n_params":654}}]}"#).await;
    let config_file = home.path().join("config.json");
    let mut config = json!({
        "providers": {"llamacpp": {
            "transport": "anthropic_messages",
            "base_url": a.url,
            "auth": {"source": "none", "kind": "none"},
            "endpoints": {"other": {"base_url": b.url}},
            "plans": {"other": {"endpoint": "other"}}
        }}
    });
    std::fs::write(&config_file, config.to_string()).unwrap();

    holon_json(&home, &["config", "doctor"]).await;
    assert!(a.take_requests().is_empty());
    assert!(b.take_requests().is_empty());

    let doctor = holon_json(&home, &["config", "providers", "doctor", "llamacpp"]).await;
    assert_eq!(
        a.take_requests(),
        [(Method::GET, "/v1/models".into(), false)]
    );
    assert!(b.take_requests().is_empty());
    assert_eq!(doctor["discovery"]["status"], "verified");
    assert_eq!(doctor["discovery"]["messages"], "not_verified");
    assert_eq!(doctor["discovery"]["tool_calls"], "not_verified");
    assert_eq!(doctor["discovery"]["template_tool_support"], "unknown");
    assert_eq!(doctor["provider"]["transport"], "anthropic_messages");
    assert_eq!(doctor["provider"]["auth"]["kind"], "none");

    let full = model(&doctor, "full");
    let partial = model(&doctor, "partial");
    let empty = model(&doctor, "empty");
    let id_only = model(&doctor, "id-only");
    assert_eq!(full["advertised_metadata"]["n_params"], 4_000_000_001_u64);
    assert_eq!(full["advertised_metadata"]["n_ctx_train"], 131_072);
    assert_eq!(
        partial["advertised_metadata"],
        json!({"n_ctx_train": 32_768})
    );
    assert!(empty.get("advertised_metadata").is_none());
    assert!(id_only.get("advertised_metadata").is_none());
    assert_eq!(id_only["available"], true);
    assert_eq!(full["policy"]["context_window_tokens"], 262_144);
    assert_eq!(full["policy"]["capabilities"]["image_input"], false);
    assert!(
        full["policy"]["prompt_budget_estimated_tokens"]
            .as_u64()
            .unwrap()
            > id_only["policy"]["prompt_budget_estimated_tokens"]
                .as_u64()
                .unwrap()
    );
    for row in [partial, empty, id_only] {
        assert!(row["policy"]["context_window_tokens"].is_null());
        assert_eq!(row["policy"]["capabilities"]["image_input"], false);
        for key in [
            "effective_context_window_percent",
            "prompt_budget_estimated_tokens",
            "compaction_trigger_estimated_tokens",
        ] {
            assert_eq!(row["policy"][key], id_only["policy"][key]);
        }
    }

    let other = holon_json(&home, &["config", "providers", "doctor", "llamacpp-other"]).await;
    assert!(a.take_requests().is_empty());
    assert_eq!(
        b.take_requests(),
        [(Method::GET, "/v1/models".into(), false)]
    );
    assert_eq!(other["discovery"]["endpoint"], "other");
    assert_eq!(
        model(&other, "full")["advertised_metadata"],
        json!({"n_params": 654})
    );

    config["models"] = json!({"catalog": {"llamacpp/full": {
        "context_window_tokens": 8192,
        "capabilities": {"image_input": true}
    }}});
    std::fs::write(config_file, config.to_string()).unwrap();
    let overridden = holon_json(&home, &["config", "providers", "doctor", "llamacpp"]).await;
    let overridden = model(&overridden, "full");
    assert_eq!(overridden["policy"]["context_window_tokens"], 8192);
    assert_eq!(overridden["policy"]["capabilities"]["image_input"], true);
    assert_eq!(
        overridden["advertised_metadata"],
        full["advertised_metadata"]
    );
    assert_eq!(
        a.take_requests(),
        [(Method::GET, "/v1/models".into(), false)]
    );
    assert!(b.take_requests().is_empty());
    assert!(!home.path().join("model-discovery-cache.json").exists());
}

#[tokio::test]
async fn doctor_reports_interface_and_connection_failures_without_fallback() {
    let home = tempfile::tempdir().unwrap();
    let malformed = Recorder::start("not a model list").await;
    let unreachable = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unreachable_url = format!("http://{}", unreachable.local_addr().unwrap());
    drop(unreachable);
    for (url, failure_kind) in [
        (&malformed.url, "interface"),
        (&unreachable_url, "connection"),
    ] {
        std::fs::write(
            home.path().join("config.json"),
            json!({"providers": {"llamacpp": {
                "transport": "anthropic_messages",
                "base_url": url,
                "auth": {"source": "none", "kind": "none"}
            }}})
            .to_string(),
        )
        .unwrap();
        let doctor = holon_json(&home, &["config", "providers", "doctor", "llamacpp"]).await;
        assert_eq!(doctor["discovery"]["status"], "failed");
        assert_eq!(doctor["discovery"]["failure_kind"], failure_kind);
        assert_eq!(doctor["model_availability"], json!([]));
        let error = doctor["discovery"]["error"].as_str().unwrap();
        for detail in [url.as_str(), "--port", "base_url"] {
            assert!(error.contains(detail), "{error}");
        }
    }
    assert_eq!(
        malformed.take_requests(),
        [(Method::GET, "/v1/models".into(), false)]
    );
}

#[tokio::test]
async fn custom_openai_compatible_llama_server_models_list_uses_meta_n_ctx() {
    let home = tempfile::tempdir().unwrap();
    let server = Recorder::start(
        r#"{"object":"list","data":[{"id":"qwen4-35b-a3b","object":"model","meta":{"n_ctx":65536,"n_ctx_train":1048576}}]}"#,
    )
    .await;
    std::fs::write(
        home.path().join("config.json"),
        json!({
            "providers": {
                "llama-local": {
                    "transport": "openai_chat_completions",
                    "base_url": format!("{}/v1", server.url),
                    "auth": {"source": "none", "kind": "none"}
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    holon_json(
        &home,
        &[
            "config",
            "models",
            "refresh",
            "--provider",
            "llama-local",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        server.take_requests(),
        [(Method::GET, "/v1/models".into(), false)]
    );

    let listed = holon_json(
        &home,
        &[
            "config",
            "models",
            "list",
            "--provider",
            "llama-local",
            "--json",
        ],
    )
    .await;
    let entry = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["model_ref"] == "llama-local@default/qwen4-35b-a3b")
        .unwrap_or_else(|| panic!("missing llama-local@default/qwen4-35b-a3b: {listed}"));
    assert_eq!(entry["policy"]["context_window_tokens"], 65_536);
    assert_eq!(
        entry["policy"]["evidence"]["fields"]["context_window_tokens"],
        "remote_discovered"
    );
    assert_eq!(entry["policy"]["prompt_budget_estimated_tokens"], 62_259);
    assert!(
        entry["policy"]["compaction_trigger_estimated_tokens"]
            .as_u64()
            .unwrap()
            < 65_536
    );
}
