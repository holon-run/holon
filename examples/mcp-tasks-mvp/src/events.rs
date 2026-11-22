//! Ordinary MCP tools for a fixture-owned, replay-from-start event log.
//!
//! This experimental profile carries observations, not runtime authority or MCP
//! Tasks. Hosts must negotiate `PROFILE` through describe before using it.
mod store;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rmcp::{
    model::*,
    schemars::{self, JsonSchema},
    service::{RequestContext, RoleServer},
    ErrorData, ServerHandler,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Map, Value};

use store::Store;

pub const PROFILE: &str = "holon.events/0.1";
pub const SOURCE_ID: &str = "fake-ci";
pub const EVENT_TYPE: &str = "ci.completed";
pub const MAX_READ_LIMIT: u32 = 100;

type RpcResult<T> = Result<T, ErrorData>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub event_id: String,
    pub source_id: String,
    pub event_type: String,
    pub subject: String,
    pub occurred_at: String,
    pub data: Map<String, Value>,
}

impl Event {
    fn validate(&self) -> RpcResult<()> {
        if self.source_id != SOURCE_ID {
            return Err(failure("unknown_source", "fixture source must be fake-ci"));
        }
        if self.event_type != EVENT_TYPE {
            return Err(failure("unknown_event_type", "expected ci.completed"));
        }
        if self.event_id.is_empty()
            || self.subject.is_empty()
            || chrono::DateTime::parse_from_rfc3339(&self.occurred_at).is_err()
        {
            return Err(failure(
                "invalid_event",
                "event_id and subject must be nonempty; occurred_at must be RFC3339",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DescribeRequest {}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubjectFilter {
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceDescription {
    pub source_id: String,
    pub event_types: Vec<String>,
    pub filter_schema: Value,
    pub event_schema: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Description {
    pub profile: String,
    pub sources: Vec<SourceDescription>,
    pub replay_from_start: bool,
    pub reads_acknowledge: bool,
    pub max_read_limit: u32,
    pub retention: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnsureRequest {
    pub request_key: String,
    pub source_id: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionRef {
    pub subscription_id: String,
    pub generation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionStatus {
    Active,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Subscription {
    pub subscription_id: String,
    pub generation: String,
    pub source_id: String,
    pub subject: String,
    pub status: SubscriptionStatus,
    pub start_cursor: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    pub subscription_id: String,
    pub generation: String,
    /// Zero, or a cursor already returned for this subscription/generation.
    /// Re-reading older pages never rewinds the persisted read high-water mark.
    pub after: u64,
    #[schemars(range(min = 1, max = 100))]
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CursorEvent {
    pub cursor: u64,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub subscription_id: String,
    pub generation: String,
    pub events: Vec<CursorEvent>,
    pub next_cursor: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AckRequest {
    pub subscription_id: String,
    pub generation: String,
    pub through: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ack {
    pub acked_cursor: u64,
}

fn failure(code: &str, message: impl std::fmt::Display) -> ErrorData {
    ErrorData::invalid_params(format!("{code}: {message}"), Some(json!({ "code": code })))
}

fn storage_error(error: impl std::fmt::Display) -> ErrorData {
    ErrorData::internal_error(
        format!("storage_error: {error}"),
        Some(json!({ "code": "storage_error" })),
    )
}

fn parse<T: DeserializeOwned>(request: &CallToolRequestParams) -> RpcResult<T> {
    serde_json::from_value(Value::Object(request.arguments.clone().unwrap_or_default()))
        .map_err(|error| failure("invalid_arguments", error))
}

fn schema<T: JsonSchema>() -> JsonObject {
    serde_json::to_value(schemars::schema_for!(T))
        .expect("schema serializes")
        .as_object()
        .expect("object schema")
        .clone()
}

fn tool<I: JsonSchema, O: JsonSchema + 'static>(
    name: &'static str,
    description: &'static str,
) -> Tool {
    Tool::new(name, description, schema::<I>()).with_output_schema::<O>()
}

fn complete(value: impl Serialize) -> RpcResult<CallToolResponse> {
    // rmcp supplies both structuredContent and the same JSON in a text block.
    Ok(CallToolResponse::Complete(CallToolResult::structured(
        serde_json::to_value(value).map_err(storage_error)?,
    )))
}

#[derive(Clone)]
pub struct EventsServer {
    store: Arc<Store>,
    fixture: PathBuf,
}

impl EventsServer {
    pub fn open(database: &Path, fixture: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            store: Arc::new(Store::open(database)?),
            fixture: fixture.to_owned(),
        })
    }

    fn describe(&self) -> Description {
        Description {
            profile: PROFILE.into(),
            sources: vec![SourceDescription {
                source_id: SOURCE_ID.into(),
                event_types: vec![EVENT_TYPE.into()],
                filter_schema: Value::Object(schema::<SubjectFilter>()),
                event_schema: Value::Object(schema::<Event>()),
            }],
            replay_from_start: true,
            reads_acknowledge: false,
            max_read_limit: MAX_READ_LIMIT,
            retention: "until_database_removed".into(),
        }
    }
}

impl ServerHandler for EventsServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Experimental fake-ci event log. Call holon.events.describe and accept \
                 holon.events/0.1 before using the remaining tools. Replay starts at zero; \
                 reads do not acknowledge. No MCP Tasks or runtime authority is exposed.",
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> RpcResult<ListToolsResult> {
        Ok(ListToolsResult::with_all_items(vec![
            tool::<DescribeRequest, Description>(
                "holon.events.describe",
                "Negotiate the event profile and discover source/filter/event schemas",
            ),
            tool::<EnsureRequest, Subscription>(
                "holon.events.ensure",
                "Durably ensure an exact-subject subscription, replaying retained events \
                 from zero; a request_key is never reused for different parameters",
            ),
            tool::<SubscriptionRef, Subscription>(
                "holon.events.status",
                "Read a subscription using its exact generation",
            ),
            tool::<SubscriptionRef, Subscription>(
                "holon.events.cancel",
                "Idempotently cancel; stop reads without deleting history or reusing the key",
            ),
            tool::<ReadRequest, Page>(
                "holon.events.read",
                "Read without ack; after must be zero or an already delivered cursor; \
                 limit is 1..100; history remains replayable after ack",
            ),
            tool::<AckRequest, Ack>(
                "holon.events.ack",
                "Monotonically acknowledge through a previously read cursor, without deletion",
            ),
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> RpcResult<CallToolResponse> {
        match request.name.as_ref() {
            "holon.events.describe" => {
                let _: DescribeRequest = parse(&request)?;
                complete(self.describe())
            }
            "holon.events.ensure" => complete(self.store.ensure(parse(&request)?, &self.fixture)?),
            "holon.events.status" => complete(self.store.status(parse(&request)?)?),
            "holon.events.cancel" => complete(self.store.cancel(parse(&request)?)?),
            "holon.events.read" => complete(self.store.read(parse(&request)?, &self.fixture)?),
            "holon.events.ack" => complete(self.store.ack(parse(&request)?)?),
            _ => Err(failure("unknown_tool", request.name)),
        }
    }
}
