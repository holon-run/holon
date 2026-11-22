//! Local protocol experiment. No Holon runtime or execution admission changes.
pub mod event_host;
pub mod events;
mod store;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{ensure, Result};
use chrono::Utc;
use rmcp::{
    model::*,
    schemars::{self, JsonSchema},
    service::{RequestContext, RoleServer},
    ErrorData, ServerHandler,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use store::Store;

pub const POLL_MS: u64 = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    pub repository: String,
    pub run_id: u64,
    pub run_attempt: u32,
    pub head_sha: String,
}

impl Resource {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.repository.split('/').count() == 2
                && self.repository.split('/').all(|part| !part.is_empty())
                && self.run_id > 0
                && self.run_attempt > 0
                && self.head_sha.len() == 40
                && self.head_sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected repository, positive run/attempt and full head SHA"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchArgs {
    pub resource: Resource,
    pub request_key: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiStatus {
    Queued,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub resource: Resource,
    pub status: CiStatus,
    pub conclusion: Option<String>,
}

#[derive(Clone)]
pub struct CiServer {
    store: Arc<Store>,
    fixture: PathBuf,
    crash_after_create: bool,
}

fn rpc_error(error: impl std::fmt::Display) -> ErrorData {
    ErrorData::internal_error(error.to_string(), None)
}

fn parse<T: DeserializeOwned>(request: &CallToolRequestParams) -> Result<T, ErrorData> {
    serde_json::from_value(Value::Object(request.arguments.clone().unwrap_or_default()))
        .map_err(|error| ErrorData::invalid_params(error.to_string(), None))
}

fn schema<T: JsonSchema>() -> JsonObject {
    serde_json::to_value(schemars::schema_for!(T))
        .unwrap()
        .as_object()
        .unwrap()
        .clone()
}

impl CiServer {
    pub fn open(database: &Path, fixture: &Path, crash_after_create: bool) -> Result<Self> {
        let server = Self {
            store: Arc::new(Store::open(database)?),
            fixture: fixture.to_owned(),
            crash_after_create,
        };
        // Reconstitute work only after reading committed fixture-owned state.
        for (id, args, deadline) in server.store.pending()? {
            server.observe(id, args.resource, deadline);
        }
        Ok(server)
    }

    fn snapshot(&self, resource: &Resource) -> Result<Snapshot> {
        let snapshot: Snapshot = serde_json::from_slice(&std::fs::read(&self.fixture)?)?;
        ensure!(
            snapshot.resource == *resource,
            "CI resource/version mismatch"
        );
        ensure!(
            !matches!(snapshot.status, CiStatus::Completed) || snapshot.conclusion.is_some(),
            "completed CI snapshot requires a conclusion"
        );
        Ok(snapshot)
    }

    fn observe(&self, id: String, resource: Resource, deadline: i64) {
        let server = self.clone();
        tokio::spawn(async move {
            let outcome = async {
                loop {
                    if server.store.get(&id)?.status().is_terminal() {
                        return Ok(());
                    }
                    if Utc::now().timestamp_millis() >= deadline {
                        server.store.finish(
                            &id,
                            TaskPayload::Failed {
                                error: serde_json::to_value(rpc_error(
                                    "observation deadline exceeded",
                                ))?
                                .as_object()
                                .unwrap()
                                .clone(),
                            },
                        )?;
                        return Ok(());
                    }
                    match server.snapshot(&resource) {
                        Ok(snapshot) if matches!(snapshot.status, CiStatus::Completed) => {
                            // CI failure is a successfully observed outcome, not
                            // a failed MCP request or proof that all CI passed.
                            let result =
                                CallToolResult::structured(serde_json::to_value(snapshot)?);
                            server.store.finish(
                                &id,
                                TaskPayload::Completed {
                                    result: serde_json::to_value(result)?
                                        .as_object()
                                        .unwrap()
                                        .clone(),
                                },
                            )?;
                            return Ok(());
                        }
                        Ok(_) => {}
                        Err(error) => {
                            server.store.finish(
                                &id,
                                TaskPayload::Failed {
                                    error: serde_json::to_value(rpc_error(error))?
                                        .as_object()
                                        .unwrap()
                                        .clone(),
                                },
                            )?;
                            return Ok(());
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(POLL_MS)).await;
                }
            }
            .await;
            if let Err(error) = outcome as Result<()> {
                // Storage failure is observable; never report an uncommitted
                // success. A restart will retry the persisted working task.
                eprintln!("observer {id}: {error:#}");
            }
        });
    }
}

impl ServerHandler for CiServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .build(),
        )
        .with_instructions("Local fake CI protocol fixture, not a production extension.")
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![
            Tool::new("ci.get", "Read one fixed fake CI run", schema::<Resource>()),
            Tool::new(
                "ci.watch",
                "Observe a fixed fake CI run via MCP Tasks; requires Tasks support",
                schema::<WatchArgs>(),
            ),
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        match request.name.as_ref() {
            "ci.get" => {
                let resource: Resource = parse(&request)?;
                resource
                    .validate()
                    .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
                let snapshot = self.snapshot(&resource).map_err(rpc_error)?;
                Ok(CallToolResponse::Complete(CallToolResult::structured(
                    serde_json::to_value(snapshot).map_err(rpc_error)?,
                )))
            }
            "ci.watch" => {
                if !context
                    .client_capabilities()
                    .is_some_and(|caps| caps.supports_tasks())
                {
                    return Err(ErrorData::invalid_params(
                        "MCP Tasks capability required",
                        None,
                    ));
                }
                let args: WatchArgs = parse(&request)?;
                args.resource
                    .validate()
                    .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
                if args.request_key.is_empty()
                    || args.request_key.len() > 128
                    || !(1..=60_000).contains(&args.timeout_ms)
                {
                    return Err(ErrorData::invalid_params(
                        "invalid request_key or timeout_ms",
                        None,
                    ));
                }
                let (task, created) = self.store.create(&args).map_err(|error| {
                    if error.is::<store::RequestConflict>() {
                        ErrorData::invalid_params(error.to_string(), None)
                    } else {
                        rpc_error(error)
                    }
                })?;
                if created && self.crash_after_create {
                    // Deliberately kill after durable registration but before
                    // CreateTaskResult reaches the client (fault-injection only).
                    std::process::exit(86);
                }
                if created {
                    self.observe(
                        task.task_id.clone(),
                        args.resource,
                        self.store.deadline(&task.task_id).map_err(rpc_error)?,
                    );
                }
                Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
            }
            _ => Err(ErrorData::invalid_params("unknown tool", None)),
        }
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        self.store
            .get(&request.task_id)
            .map(GetTaskResult::new)
            .map_err(rpc_error)
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.store
            .finish(&request.task_id, TaskPayload::Cancelled)
            .map_err(rpc_error)
    }
}
