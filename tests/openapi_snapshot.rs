//! OpenAPI baseline drift test.
//!
//! Refresh workflow for intentional HTTP surface changes:
//!
//! ```bash
//! make snapshots-refresh
//! make snapshots-check
//! ```

const SNAPSHOT_PATH: &str = "docs/website/reference/openapi.json";

#[test]
fn avatar_resource_is_binary_conditional_and_explicitly_versioned() {
    let api = holon::openapi::generate_openapi_json();
    let operation = &api["paths"]["/api/agents/{agent_id}/avatar"]["get"];
    assert_eq!(operation["operationId"], "agentAvatar");
    for content_type in ["image/png", "image/svg+xml"] {
        assert_eq!(
            operation["responses"]["200"]["content"][content_type]["schema"]["format"],
            "binary"
        );
    }
    assert!(operation["responses"]["304"].get("content").is_none());
    assert!(operation["responses"]["400"]["content"]["application/json"].is_object());
    assert!(operation["responses"]["503"]["headers"]["Retry-After"].is_object());
    let parameters = operation["parameters"].as_array().unwrap();
    let version = parameters
        .iter()
        .find(|parameter| parameter["name"] == "version")
        .unwrap();
    assert_eq!(version["schema"]["default"], "light-mech-1-vivid-2");
    let expression = parameters
        .iter()
        .find(|parameter| parameter["name"] == "expression")
        .unwrap();
    assert_eq!(expression["schema"]["enum"].as_array().unwrap().len(), 5);
}

#[test]
fn scheduler_repair_inspection_exposes_revision_faults_and_retained_sources() {
    let openapi = holon::openapi::generate_openapi_json();
    let schemas = &openapi["components"]["schemas"];
    let inspection = &schemas["SchedulerRepairInspection"];
    for field in ["source_revision_drifts", "source_revision_repair_blocks"] {
        assert_eq!(inspection["properties"][field]["type"], "array");
        assert_eq!(inspection["properties"][field]["items"]["type"], "object");
    }
    let drift = &inspection["properties"]["source_revision_drifts"]["items"];
    let repair_block = &inspection["properties"]["source_revision_repair_blocks"]["items"];
    assert_eq!(
        drift["required"],
        serde_json::json!([
            "work_item_id",
            "generation",
            "source_revision",
            "durable_revision"
        ])
    );
    assert_eq!(repair_block["properties"]["drift"], *drift);
    for field in [
        "drift_present",
        "retained_source_count",
        "retained_source_disposition",
        "alert_created_event_seq",
    ] {
        assert!(repair_block["properties"][field].is_object());
    }
}

#[test]
fn task_observability_contract_includes_targets_and_terminal_query() {
    let openapi = holon::openapi::generate_openapi_json();
    let schemas = &openapi["components"]["schemas"];
    let tasks = &openapi["paths"]["/api/agents/{agent_id}/tasks"]["get"];
    assert_eq!(
        tasks["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/TaskListResponse"
    );
    let status = tasks["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|parameter| parameter["name"] == "status")
        .unwrap();
    assert_eq!(
        status["schema"]["enum"],
        serde_json::json!(["active", "terminal"])
    );
    assert!(schemas["TaskRecordDto"]["properties"]["target"].is_object());
    assert!(schemas["SlimTaskDto"]["properties"]["target"].is_object());
    assert!(schemas["TaskStatusSnapshot"]["properties"]["target"].is_object());
    assert!(schemas["ControlPromptRequest"]["properties"]["expected_incarnation"].is_object());
}

#[test]
fn timezone_clear_uses_a_dedicated_request_schema() {
    let openapi = holon::openapi::generate_openapi_json();
    for (resource, request) in [
        ("timezone", "ClearAgentTimezoneRequest"),
        ("model", "ClearAgentModelRequest"),
    ] {
        let path = format!("/api/control/agents/{{agent_id}}/{resource}/clear");
        assert_eq!(
            openapi["paths"][&path]["post"]["requestBody"]["content"]["application/json"]["schema"]
                ["$ref"],
            format!("#/components/schemas/{request}")
        );
        assert!(openapi["components"]["schemas"][request].is_object());
    }
}

#[test]
fn workspace_routes_declare_one_required_string_workspace_path_parameter() {
    let openapi = holon::openapi::generate_openapi_json();
    for (path, method, operation_id) in [
        (
            "/api/control/workspaces/{workspace_id}/reconcile",
            "post",
            "reconcileWorkspaceRoots",
        ),
        (
            "/api/workspaces/{workspace_id}/files",
            "get",
            "workspaceFilesRoot",
        ),
        (
            "/api/workspaces/{workspace_id}/files/{path}",
            "get",
            "workspaceFiles",
        ),
    ] {
        let operation = &openapi["paths"][path][method];
        assert_eq!(operation["operationId"], operation_id);
        let mut workspace_ids = operation["parameters"]
            .as_array()
            .expect("operation parameters")
            .iter()
            .filter(|parameter| parameter["name"] == "workspace_id");
        let workspace_id = workspace_ids.next().expect("workspace_id parameter");
        assert!(
            workspace_ids.next().is_none(),
            "duplicated workspace_id parameter for {operation_id}"
        );
        assert_eq!(workspace_id["in"], "path");
        assert_eq!(workspace_id["required"], true);
        assert_eq!(workspace_id["schema"]["type"], "string");
    }
}

#[test]
fn inbox_webhook_list_metadata_exposes_optional_rfc3339_timestamps() {
    let openapi = holon::openapi::generate_openapi_json();
    let item = &openapi["components"]["schemas"]["InboxWebhookListResponse"]["properties"]["items"]
        ["items"];
    let required = item["required"]
        .as_array()
        .expect("InboxWebhookMetadata required list");
    for field in ["created_at", "updated_at"] {
        let property = &item["properties"][field];
        assert_eq!(
            property["format"], "date-time",
            "{field} must declare RFC 3339 date-time format"
        );
        assert!(
            !required.iter().any(|name| name == field),
            "{field} must remain optional for compatibility with older runtimes"
        );
    }
}

#[test]
fn openapi_snapshot_matches_generated_schema() {
    let live = serde_json::to_string_pretty(&holon::openapi::generate_openapi_json())
        .expect("serialize generated OpenAPI");
    let stored = std::fs::read_to_string(SNAPSHOT_PATH)
        .unwrap_or_else(|err| panic!("failed to read {SNAPSHOT_PATH}: {err}"));

    // A trailing newline on the checked-in file is not schema drift.
    if live.replace("\r\n", "\n").trim_end() != stored.replace("\r\n", "\n").trim_end() {
        eprintln!(
            "OpenAPI snapshot drift detected. Refresh intentionally with:\n  make snapshots-refresh\n"
        );
        eprintln!("=== GENERATED OPENAPI ===");
        eprintln!("{live}");
        panic!("generated OpenAPI does not match checked-in snapshot");
    }
}

#[test]
#[ignore]
fn refresh_openapi_snapshot() {
    let live = serde_json::to_string_pretty(&holon::openapi::generate_openapi_json())
        .expect("serialize generated OpenAPI");
    std::fs::write(SNAPSHOT_PATH, format!("{live}\n")).expect("write OpenAPI snapshot");
}
